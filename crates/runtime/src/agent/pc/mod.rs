//! Agents on the user's PCs. A `dar-runner` on each PC connects here; pages talk to it only
//! through this hub, which stores what it reports and tells every open page.

mod app;
mod feed;
mod http;
mod link;
mod live;
mod preview;
mod schedule;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dar_agent_protocol::{
    Entry, LiveEvent, Message, Outcome, Pairing, PairingRequest, PairingStatus, Place, Request,
    Runner, ThreadState, ThreadStatus, ToRunner,
};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

use super::CancelToken;
use crate::db::Database;
use crate::error::{AppError, Result};
use crate::push::Push;

pub(crate) use http::{bearer, handle, handle_runner};
pub use link::{MAX_FRAME, runner_socket};
pub use live::live_socket;

const READS: [&str; 6] = [
    "runners",
    "open",
    "entries",
    "waiting",
    "schedules",
    "shown",
];
/// How long a browser session may use PCs after its password was confirmed, from its last use.
const CONFIRMED: Duration = Duration::from_secs(24 * 3600);
const PAIRING: Duration = Duration::from_secs(600);
const PAIRINGS: usize = 200;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(100);
/// A clone downloads a whole repository.
const CLONE_TIMEOUT: Duration = Duration::from_secs(31 * 60);
/// Events a slow page may fall behind before it must load again.
const PAGE_EVENTS: usize = 2048;

/// What the database answers after any change to a thread.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Change {
    thread_id: String,
    owner_id: String,
    runner_id: String,
    project_id: String,
    folder: String,
    revision: u32,
    title: String,
    modified_at: f64,
    state: ThreadState,
    entries: Vec<Entry>,
    deliver: Vec<Message>,
    /// Entries from this number on were removed.
    #[serde(default)]
    removed: Option<u32>,
    /// How the thread was before its runner reported this.
    #[serde(default)]
    before: Option<ThreadStatus>,
    /// Another thread works in the same worktree.
    #[serde(default)]
    shared: bool,
    /// Threads that changed with it, because their agents wait for this one.
    #[serde(default)]
    also: Vec<Change>,
    /// The user's preferences changed with it.
    #[serde(default)]
    organized: bool,
}

impl Change {
    fn place(&self) -> Place {
        Place {
            thread_id: self.thread_id.clone(),
            folder: self.folder.clone(),
            workspace: self.state.workspace.clone(),
        }
    }
}

fn typed<T: DeserializeOwned>(value: Value) -> Result<T> {
    serde_json::from_value(value).map_err(|_| AppError::internal())
}

/// The connection of one runner.
struct Connection {
    serial: u64,
    runner_id: String,
    owner_id: String,
    out: mpsc::UnboundedSender<ToRunner>,
    next: AtomicU64,
    waiting: Mutex<HashMap<u64, oneshot::Sender<Result<Value>>>>,
    /// Pages of programs on the PC, by the runner's number for them.
    apps: Mutex<HashMap<u64, u64>>,
    /// Ends the connection: the PC was removed, or connected again.
    end: CancelToken,
}

/// Who uses a thread.
#[derive(Clone, Copy)]
enum Who<'a> {
    /// A page, by its session.
    Session(&'a str),
    /// A program on the PC of this runner. It reaches only the threads there.
    App(&'a str),
}

impl<'a> From<&'a str> for Who<'a> {
    fn from(session_id: &'a str) -> Self {
        Self::Session(session_id)
    }
}

struct Page {
    owner_id: String,
    session_id: String,
    /// For a program on a PC: its runner, the only one it hears of.
    runner_id: Option<String>,
    watching: Option<String>,
    /// It shows the preview of the thread it watches.
    preview: bool,
    out: mpsc::Sender<Arc<str>>,
}

impl Page {
    fn say(&self, event: &LiveEvent) {
        let text: Arc<str> = serde_json::to_string(event).expect("event").into();
        let _ = self.out.try_send(text);
    }
}

struct Pending {
    request: PairingRequest,
    until: Instant,
    done: Option<PairingStatus>,
}

struct Inner {
    db: Database,
    serial: AtomicU64,
    runners: Mutex<HashMap<String, Arc<Connection>>>,
    pages: Mutex<HashMap<u64, Page>>,
    /// By thread.
    previews: Mutex<HashMap<String, preview::Preview>>,
    feeds: Mutex<HashMap<String, feed::Feed>>,
    /// Keep a thread's changes in the order its pages hear of them.
    locks: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    confirmed: Mutex<HashMap<String, Instant>>,
    pairings: Mutex<HashMap<String, Pending>>,
    push: Push,
    stop: CancelToken,
}

#[derive(Clone)]
pub struct Hub(Arc<Inner>);

impl Hub {
    pub(crate) fn new(db: Database, push: Push) -> Self {
        Self(Arc::new(Inner {
            push,
            db,
            serial: AtomicU64::new(1),
            runners: Mutex::default(),
            pages: Mutex::default(),
            previews: Mutex::default(),
            feeds: Mutex::default(),
            locks: Mutex::default(),
            confirmed: Mutex::default(),
            pairings: Mutex::default(),
            stop: CancelToken::new(),
        }))
    }

    /// Stores what was reported and ends every connection.
    pub async fn close(&self) {
        let feeds: Vec<String> = self
            .0
            .feeds
            .lock()
            .expect("feeds")
            .keys()
            .cloned()
            .collect();
        for thread_id in feeds {
            self.flush(&thread_id).await;
        }
        self.0.stop.cancel();
    }

    /// Tells the user's devices when a thread starts to need them, or is done.
    fn notify(&self, change: &Change) {
        let now = change.state.status;
        if change.before.is_none_or(|b| b == now || !b.active()) {
            return;
        }
        // Its end is told to the agent that started it.
        if now == ThreadStatus::Idle && change.state.child_of.is_some() {
            return;
        }
        let title = match (now, change.state.outcome) {
            (ThreadStatus::Waiting, _) => "Agent needs you",
            (ThreadStatus::Idle, Some(Outcome::Completed)) => "Agent finished",
            (ThreadStatus::Idle, Some(Outcome::Failed)) => "Agent failed",
            (ThreadStatus::Idle, Some(Outcome::Interrupted)) => "Agent was interrupted",
            // The user stopped it.
            _ => return,
        };
        let message = json!({
            "title": title, "body": change.title, "thread": change.thread_id,
            "url": format!("/agent?project={}&thread={}", change.project_id, change.thread_id),
        });
        let hub = self.clone();
        self.0.push.send(
            "agent",
            &change.owner_id,
            &change.thread_id,
            message,
            crate::push::KEEP,
            // Only sessions that still exist, with an app that is still on.
            move |session| {
                let hub = hub.clone();
                async move { hub.page(session.as_str(), "runners", json!({})).await }
            },
        );
    }

    /// Ends every runner's connection (Agent was switched off).
    pub fn disconnect_all(&self) {
        for runner in self.0.runners.lock().expect("runners").values() {
            runner.end.cancel();
        }
    }

    fn serial(&self) -> u64 {
        self.0.serial.fetch_add(1, Ordering::Relaxed)
    }

    async fn page(
        &self,
        who: impl Into<Who<'_>>,
        operation: &str,
        mut document: Value,
    ) -> Result<Value> {
        let session_id = match who.into() {
            Who::Session(id) => id,
            Who::App(runner_id) => {
                document["runnerId"] = json!(runner_id);
                let operation = format!("app/{operation}");
                return self.runner_call(&operation, document).await;
            }
        };
        self.0
            .db
            .operation(
                "service_agent_pc",
                operation,
                &READS,
                json!([session_id, operation, document.to_string()]),
            )
            .await
    }

    async fn runner_call(&self, operation: &str, document: Value) -> Result<Value> {
        self.0
            .db
            .operation(
                "service_agent_runner",
                operation,
                &[
                    "connect",
                    "thread",
                    "due",
                    "app/threads",
                    "app/open",
                    "app/entries",
                    "app/waiting",
                ],
                json!([operation, document.to_string()]),
            )
            .await
    }

    async fn lock(&self, thread_id: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = {
            let mut locks = self.0.locks.lock().expect("locks");
            if locks.len() > 1000 {
                locks.retain(|_, l| Arc::strong_count(l) > 1);
            }
            locks.entry(thread_id.to_owned()).or_default().clone()
        };
        lock.lock_owned().await
    }

    /// Changes a thread for a page, then tells every page and the runner.
    async fn change(
        &self,
        who: impl Into<Who<'_>>,
        thread_id: &str,
        operation: &str,
        mut document: Value,
    ) -> Result<Change> {
        document["threadId"] = json!(thread_id);
        let _turn = self.lock(thread_id).await;
        let change: Change = typed(self.page(who, operation, document).await?)?;
        self.announce(&change, &|_| true);
        Ok(change)
    }

    /// A thread as it is now. `notFound` also for threads that are not on a PC.
    async fn open(&self, who: impl Into<Who<'_>>, thread_id: &str) -> Result<Change> {
        let document = json!({ "threadId": thread_id });
        typed(self.page(who, "open", document).await?)
    }

    /// Entries before a sequence, with the text that is not stored yet.
    async fn entries(
        &self,
        who: impl Into<Who<'_>>,
        thread_id: &str,
        before: Option<u32>,
    ) -> Result<Value> {
        let _turn = self.lock(thread_id).await;
        let document = json!({ "threadId": thread_id, "before": before });
        let mut value = self.page(who, "entries", document).await?;
        if let Some(entries) = value["entries"].as_array_mut() {
            self.overlay(thread_id, entries);
        }
        Ok(value)
    }

    /// Tells pages about a change and gives the runner its messages.
    fn announce(&self, change: &Change, publish: &dyn Fn(&Entry) -> bool) {
        if let Some(from) = change.removed {
            self.tell(
                &change.owner_id,
                Some(&change.thread_id),
                &LiveEvent::Removed {
                    thread_id: change.thread_id.clone(),
                    from,
                },
            );
        }
        for entry in change.entries.iter().filter(|e| publish(e)) {
            self.tell(
                &change.owner_id,
                Some(&change.thread_id),
                &LiveEvent::Entry {
                    thread_id: change.thread_id.clone(),
                    entry: Box::new(entry.clone()),
                },
            );
        }
        self.tell_state(
            &change.owner_id,
            &change.runner_id,
            &LiveEvent::State {
                thread_id: change.thread_id.clone(),
                revision: change.revision,
                title: change.title.clone(),
                modified_at: change.modified_at,
                state: Box::new(change.state.clone()),
            },
        );
        self.notify(change);
        if let Some(runner) = self.runner(&change.runner_id) {
            for message in &change.deliver {
                runner.send(ToRunner::Send {
                    message: Box::new(message.clone()),
                });
            }
        }
        if change.organized {
            self.tell(&change.owner_id, None, &LiveEvent::Organized {});
        }
        for other in &change.also {
            self.announce(other, &|_| true);
        }
    }

    /// Sends an event to the owner's pages, or only to those that show `thread`.
    fn tell(&self, owner_id: &str, thread: Option<&str>, event: &LiveEvent) {
        self.tell_pages(event, |page| {
            page.owner_id == owner_id
                && match thread {
                    Some(_) => page.watching.as_deref() == thread,
                    None => page.runner_id.is_none(),
                }
        });
    }

    /// Sends the state of a thread to every page of its owner.
    fn tell_state(&self, owner_id: &str, runner_id: &str, event: &LiveEvent) {
        self.tell_pages(event, |page| {
            page.owner_id == owner_id && page.runner_id.as_deref().is_none_or(|r| r == runner_id)
        });
    }

    fn tell_pages(&self, event: &LiveEvent, of: impl Fn(&Page) -> bool) {
        let mut text: Option<Arc<str>> = None;
        self.0.pages.lock().expect("pages").retain(|_, page| {
            if !of(page) {
                return true;
            }
            let text = text
                .get_or_insert_with(|| serde_json::to_string(event).expect("event").into())
                .clone();
            page.out.try_send(text).is_ok()
        });
    }

    fn runner(&self, id: &str) -> Option<Arc<Connection>> {
        self.0.runners.lock().expect("runners").get(id).cloned()
    }

    /// The connected runner, which must be this user's.
    fn own_runner(&self, user_id: &str, id: &str) -> Result<Arc<Connection>> {
        self.runner(id)
            .filter(|r| r.owner_id == user_id)
            .ok_or_else(offline)
    }

    /// A runner as pages see it.
    fn seen(&self, value: Value) -> Result<Runner> {
        let mut runner: Runner = typed(value)?;
        runner.online = self.runner(&runner.id).is_some();
        Ok(runner)
    }

    fn confirm(&self, session_id: &str) {
        let now = Instant::now();
        let mut confirmed = self.0.confirmed.lock().expect("confirmed");
        confirmed.retain(|_, at| now.duration_since(*at) < CONFIRMED);
        confirmed.insert(session_id.to_owned(), now);
    }

    fn is_confirmed(&self, session_id: &str) -> bool {
        let now = Instant::now();
        let mut confirmed = self.0.confirmed.lock().expect("confirmed");
        match confirmed.get_mut(session_id) {
            Some(at) if now.duration_since(*at) < CONFIRMED => {
                *at = now;
                true
            }
            _ => false,
        }
    }

    /// Whatever reaches a PC needs the password once per browser session.
    fn check(&self, session_id: &str) -> Result<()> {
        if self.is_confirmed(session_id) {
            Ok(())
        } else {
            Err(AppError::with(
                "passwordRequired",
                403,
                "Enter your password to work on your PCs.",
            ))
        }
    }

    fn start_pairing(&self, request: PairingRequest) -> Result<Pairing> {
        let mut pairings = self.0.pairings.lock().expect("pairings");
        let now = Instant::now();
        // Asking again ends the earlier code of the same PC.
        pairings.retain(|_, p| p.until > now && p.request.digest != request.digest);
        if pairings.len() >= PAIRINGS {
            return Err(AppError::with(
                "rateLimited",
                429,
                "Try again in a few minutes.",
            ));
        }
        let code = loop {
            let code = pairing_code();
            if !pairings.contains_key(&code) {
                break code;
            }
        };
        pairings.insert(
            code.clone(),
            Pending {
                request,
                until: now + PAIRING,
                done: None,
            },
        );
        Ok(Pairing {
            code,
            seconds: PAIRING.as_secs(),
        })
    }

    fn pairing(&self, code: &str) -> Result<PairingRequest> {
        let code = plain_code(code);
        self.0
            .pairings
            .lock()
            .expect("pairings")
            .get(&code)
            .filter(|p| p.until > Instant::now() && p.done.is_none())
            .map(|p| p.request.clone())
            .ok_or_else(|| {
                AppError::with(
                    "notFound",
                    404,
                    "This code is wrong or has ended. Run dar-runner connect again.",
                )
            })
    }

    fn finish_pairing(&self, code: &str, runner_id: &str, account: &str) {
        let code = plain_code(code);
        if let Some(p) = self.0.pairings.lock().expect("pairings").get_mut(&code) {
            p.done = Some(PairingStatus {
                runner_id: Some(runner_id.to_owned()),
                account: Some(account.to_owned()),
            });
        }
    }

    fn pairing_status(&self, digest: &str) -> Result<PairingStatus> {
        let pairings = self.0.pairings.lock().expect("pairings");
        let pending = pairings
            .values()
            .find(|p| p.request.digest == digest && p.until > Instant::now())
            .ok_or_else(AppError::not_found)?;
        Ok(pending.done.clone().unwrap_or(PairingStatus {
            runner_id: None,
            account: None,
        }))
    }
}

impl Connection {
    fn send(&self, message: ToRunner) {
        let _ = self.out.send(message);
    }

    async fn request(&self, request: Request) -> Result<Value> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (send, answer) = oneshot::channel();
        self.waiting.lock().expect("waiting").insert(id, send);
        // Also when the page went away in the middle.
        let _forget = Forget(self, id);
        // The connection may have ended while this was added.
        if self.end.is_cancelled() {
            return Err(offline());
        }
        let limit = match request {
            Request::Clone(_) => CLONE_TIMEOUT,
            _ => REQUEST_TIMEOUT,
        };
        self.send(ToRunner::Request { id, request });
        match tokio::time::timeout(limit, answer).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(offline()),
            Err(_) => Err(AppError::with(
                "runnerTimeout",
                504,
                "The PC took too long to answer.",
            )),
        }
    }
}

struct Forget<'a>(&'a Connection, u64);

impl Drop for Forget<'_> {
    fn drop(&mut self) {
        self.0.waiting.lock().expect("waiting").remove(&self.1);
    }
}

fn offline() -> AppError {
    AppError::with("runnerOffline", 409, "This PC is not connected to Dar.")
}

/// Letters and digits that are not mistaken for each other.
const CODE: &[u8; 31] = b"23456789ABCDEFGHJKMNPQRSTUVWXYZ";

fn pairing_code() -> String {
    let mut code = String::new();
    while code.len() < 8 {
        let [byte] = crate::auth::random_bytes::<1>();
        // Every character equally likely.
        if let Some(c) = CODE.get(usize::from(byte & 31)) {
            code.push(char::from(*c));
        }
    }
    code
}

/// The code without the dash and spaces people type.
fn plain_code(code: &str) -> String {
    code.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_uppercase())
        .take(20)
        .collect()
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// A page that shows the thread `t`; its session is named like its number.
    pub fn page(hub: &Hub, serial: u64, owner_id: &str) -> mpsc::Receiver<Arc<str>> {
        let (out, inbox) = mpsc::channel(8);
        let page = Page {
            owner_id: owner_id.into(),
            session_id: serial.to_string(),
            runner_id: None,
            watching: Some("t".into()),
            preview: false,
            out,
        };
        hub.0.pages.lock().unwrap().insert(serial, page);
        inbox
    }

    pub(in crate::agent::pc) fn connection(
        hub: &Hub,
        runner_id: &str,
        owner_id: &str,
    ) -> (Arc<Connection>, mpsc::UnboundedReceiver<ToRunner>) {
        hub.register(&link::RunnerAccess {
            runner_id: runner_id.into(),
            owner_id: owner_id.into(),
        })
    }

    pub fn hub() -> Hub {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let devices = std::env::temp_dir().join("dar-no-devices.json");
        let push = Push::open(devices, false).unwrap();
        Hub::new(Database::new("http://127.0.0.1:1", "test", ""), push)
    }

    fn request(digest: &str) -> PairingRequest {
        PairingRequest {
            hostname: "desk".into(),
            digest: digest.into(),
            runner_id: None,
        }
    }

    #[test]
    fn a_code_works_once_and_only_until_it_is_replaced() {
        let hub = hub();
        let old = hub.start_pairing(request("a")).unwrap().code;
        let code = hub.start_pairing(request("a")).unwrap().code;
        assert!(hub.pairing(&old).is_err());
        let typed = format!("{}-{}", &code[..4].to_lowercase(), &code[4..]);
        assert_eq!(hub.pairing(&typed).unwrap().hostname, "desk");
        assert_eq!(hub.pairing_status("a").unwrap().runner_id, None);
        hub.finish_pairing(&typed, "id", "anas");
        assert!(hub.pairing(&code).is_err());
        assert_eq!(hub.pairing_status("a").unwrap().runner_id.unwrap(), "id");
        assert!(hub.pairing_status("b").is_err());
    }

    #[test]
    fn a_session_confirms_only_itself() {
        let hub = hub();
        hub.confirm("one");
        assert!(hub.check("one").is_ok());
        assert_eq!(hub.check("two").unwrap_err().code, "passwordRequired");
    }

    #[tokio::test]
    async fn pages_hear_of_their_own_threads() {
        let hub = hub();
        let mut inboxes = Vec::new();
        for (id, owner, watching) in [(1, "a", Some("t")), (2, "a", None), (3, "b", Some("t"))] {
            let (out, inbox) = mpsc::channel(1);
            hub.0.pages.lock().unwrap().insert(
                id,
                Page {
                    owner_id: owner.into(),
                    session_id: String::new(),
                    runner_id: None,
                    watching: watching.map(str::to_owned),
                    preview: false,
                    out,
                },
            );
            inboxes.push(inbox);
        }
        let event = LiveEvent::Watching {
            thread_id: "t".into(),
        };
        hub.tell("a", Some("t"), &event);
        assert!(inboxes[0].try_recv().is_ok());
        assert!(inboxes[1].try_recv().is_err());
        assert!(inboxes[2].try_recv().is_err());
        // A page that does not keep up is let go, and loads everything again.
        hub.tell("a", None, &event);
        hub.tell("a", None, &event);
        assert!(!hub.0.pages.lock().unwrap().contains_key(&1));
        assert!(hub.0.pages.lock().unwrap().contains_key(&3));
    }
}
