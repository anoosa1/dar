//! What a runner reports about one thread, on its way to the database and to pages.
//!
//! Pages see growing text at once. The database gets a new or finished entry at once too, but a
//! growing one only now and then. The runner keeps everything until it is stored.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dar_agent_protocol::{Entry, LiveEvent, RunnerState, ThreadChange, ToRunner, Update};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;

use super::{Change, Hub, typed};
use crate::error::AppError;

const STORE_EVERY: Duration = Duration::from_millis(1500);
const RETRY: Duration = Duration::from_secs(2);
const IDLE: Duration = Duration::from_secs(60);
/// The database accepts 2 MiB, and quoting can double a document.
const BATCH_BYTES: usize = 900 * 1024;

pub(super) enum Work {
    Update(Update),
    Accepted(String),
    /// Store everything now; answers whether that worked.
    Flush(oneshot::Sender<bool>),
}

pub(super) struct Feed {
    runner_id: String,
    work: mpsc::UnboundedSender<Work>,
    /// Entries as pages have them, while they are newer than the stored ones.
    shown: Arc<Mutex<HashMap<String, Entry>>>,
}

impl Hub {
    pub(super) fn feed(&self, runner_id: &str, owner_id: &str, thread_id: &str, work: Work) {
        // Sending under the lock: a feed only ends while its queue is empty.
        let mut feeds = self.0.feeds.lock().expect("feeds");
        let feed = feeds.entry(thread_id.to_owned()).or_insert_with(|| {
            let (send, receive) = mpsc::unbounded_channel();
            let shown = Arc::new(Mutex::new(HashMap::new()));
            tokio::spawn(
                Worker {
                    hub: self.clone(),
                    runner_id: runner_id.to_owned(),
                    owner_id: owner_id.to_owned(),
                    thread_id: thread_id.to_owned(),
                    shown: shown.clone(),
                    accepted: Vec::new(),
                    entries: HashMap::new(),
                    state: None,
                }
                .run(receive),
            );
            Feed {
                runner_id: runner_id.to_owned(),
                work: send,
                shown,
            }
        });
        let _ = feed.work.send(work);
    }

    pub(super) fn feeds_of(&self, runner_id: &str) -> Vec<String> {
        let feeds = self.0.feeds.lock().expect("feeds");
        feeds
            .iter()
            .filter(|(_, f)| f.runner_id == runner_id)
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// Stores what a thread's runner has reported so far.
    pub(in crate::agent) async fn flush(&self, thread_id: &str) -> bool {
        let done = {
            let feeds = self.0.feeds.lock().expect("feeds");
            let Some(feed) = feeds.get(thread_id) else {
                return true;
            };
            let (send, done) = oneshot::channel();
            let _ = feed.work.send(Work::Flush(send));
            done
        };
        done.await.unwrap_or(false)
    }

    /// Puts newer versions in place of stored entries.
    pub(super) fn overlay(&self, thread_id: &str, entries: &mut [Value]) {
        let feeds = self.0.feeds.lock().expect("feeds");
        let Some(feed) = feeds.get(thread_id) else {
            return;
        };
        let shown = feed.shown.lock().expect("shown");
        for value in entries {
            if let Some(entry) = value["id"].as_str().and_then(|id| shown.get(id)) {
                *value = json!(entry);
            }
        }
    }
}

struct Worker {
    hub: Hub,
    runner_id: String,
    owner_id: String,
    thread_id: String,
    shown: Arc<Mutex<HashMap<String, Entry>>>,
    accepted: Vec<String>,
    entries: HashMap<String, (u64, Entry)>,
    state: Option<(u64, RunnerState)>,
}

impl Worker {
    async fn run(mut self, mut work: mpsc::UnboundedReceiver<Work>) {
        let mut due: Option<Instant> = None;
        loop {
            let wake = due.unwrap_or_else(|| Instant::now() + IDLE);
            let mut flushes = Vec::new();
            let mut now = false;
            tokio::select! {
                first = work.recv() => {
                    let mut next = first;
                    while let Some(item) = next {
                        match item {
                            Work::Update(update) => now |= self.take(update),
                            Work::Accepted(id) => {
                                self.accepted.push(id);
                                now = true;
                            }
                            Work::Flush(done) => {
                                flushes.push(done);
                                now = true;
                            }
                        }
                        next = work.try_recv().ok();
                    }
                }
                _ = tokio::time::sleep_until(wake) => {
                    if due.is_none() {
                        let mut feeds = self.hub.0.feeds.lock().expect("feeds");
                        if work.is_empty() {
                            feeds.remove(&self.thread_id);
                            return;
                        }
                        continue;
                    }
                    now = true;
                }
            }
            if now {
                let stored = self.store().await;
                due = (!stored).then(|| Instant::now() + RETRY);
                for done in flushes {
                    let _ = done.send(stored);
                }
            } else if !self.entries.is_empty() {
                due.get_or_insert_with(|| Instant::now() + STORE_EVERY);
            }
        }
    }

    /// Notes an update, shows it to pages when they know the entry, and tells whether to store
    /// it at once.
    fn take(&mut self, update: Update) -> bool {
        match update.change {
            ThreadChange::State(state) => {
                if self
                    .state
                    .as_ref()
                    .is_none_or(|(v, _)| *v <= update.version)
                {
                    self.state = Some((update.version, state));
                }
                true
            }
            ThreadChange::Entry(mut entry) => {
                if self
                    .entries
                    .get(&entry.id)
                    .is_some_and(|(v, _)| *v > update.version)
                {
                    return false;
                }
                let mut shown = self.shown.lock().expect("shown");
                let known = shown.get_mut(&entry.id);
                let now = known.is_none() || !entry.status.open();
                if let Some(old) = known {
                    entry.sequence = old.sequence;
                    let event = match old.appended(&entry) {
                        Some(text) => LiveEvent::Append {
                            thread_id: self.thread_id.clone(),
                            entry_id: entry.id.clone(),
                            from: old.text_len(),
                            text: text.to_owned(),
                            modified_at: entry.modified_at,
                        },
                        None => LiveEvent::Entry {
                            thread_id: self.thread_id.clone(),
                            entry: Box::new(entry.clone()),
                        },
                    };
                    if old.body != entry.body || old.status != entry.status {
                        self.hub.tell(&self.owner_id, Some(&self.thread_id), &event);
                    }
                    *old = entry.clone();
                }
                self.entries
                    .insert(entry.id.clone(), (update.version, entry));
                now
            }
        }
    }

    fn acknowledge(&self, versions: BTreeMap<String, u64>) {
        if !versions.is_empty()
            && let Some(runner) = self.hub.runner(&self.runner_id)
        {
            runner.send(ToRunner::Stored { versions });
        }
    }

    /// Stores everything noted. False when the database could not take it now.
    async fn store(&mut self) -> bool {
        while let Some(id) = self.accepted.first().cloned() {
            let document =
                json!({ "runnerId": self.runner_id, "threadId": self.thread_id, "messageId": id });
            let _turn = self.hub.lock(&self.thread_id).await;
            match self.hub.runner_call("accepted", document).await {
                Ok(value) => self.announce(value, &HashSet::new()),
                Err(e) if passing(&e) => return false,
                Err(e) => self.refused(&e),
            }
            self.accepted.remove(0);
        }
        let mut waiting: Vec<(u64, String)> = self
            .entries
            .values()
            .map(|(v, e)| (*v, e.id.clone()))
            .collect();
        waiting.sort();
        let mut waiting = waiting.into_iter().map(|(_, id)| id).peekable();
        while waiting.peek().is_some() || self.state.is_some() {
            let mut batch: Vec<&(u64, Entry)> = Vec::new();
            let mut bytes = 0;
            while let Some(id) = waiting.peek() {
                let item = &self.entries[id];
                let size = serde_json::to_string(&item.1).map_or(0, |s| s.len());
                if !batch.is_empty() && bytes + size > BATCH_BYTES {
                    break;
                }
                bytes += size;
                batch.push(item);
                waiting.next();
            }
            // The state goes last: it may start the next message.
            let state = self.state.clone().filter(|_| waiting.peek().is_none());
            let batch: Vec<(u64, Entry)> = batch.into_iter().cloned().collect();
            if !self.report(&batch, state.as_ref()).await {
                return false;
            }
            for (_, entry) in &batch {
                self.entries.remove(&entry.id);
            }
            if state.is_some() {
                self.state = None;
            }
        }
        true
    }

    async fn report(&self, batch: &[(u64, Entry)], state: Option<&(u64, RunnerState)>) -> bool {
        match self.send(batch, state).await {
            Ok(()) => true,
            Err(e) if passing(&e) => false,
            Err(e) if e.code == "notFound" || batch.len() + usize::from(state.is_some()) <= 1 => {
                self.refused(&e);
                self.acknowledge(versions(&self.thread_id, batch, state));
                true
            }
            // One of them is at fault: the others must not be lost with it.
            Err(_) => {
                for one in batch {
                    if !Box::pin(self.report(std::slice::from_ref(one), None)).await {
                        return false;
                    }
                }
                state.is_none() || Box::pin(self.report(&[], state)).await
            }
        }
    }

    async fn send(
        &self,
        batch: &[(u64, Entry)],
        state: Option<&(u64, RunnerState)>,
    ) -> Result<(), AppError> {
        let entries: Vec<&Entry> = batch.iter().map(|(_, e)| e).collect();
        let document = json!({
            "runnerId": self.runner_id, "threadId": self.thread_id,
            "entries": entries, "state": state.map(|(_, s)| s),
        });
        let _turn = self.hub.lock(&self.thread_id).await;
        let value = self.hub.runner_call("report", document).await?;
        let known: HashSet<String> = {
            let mut shown = self.shown.lock().expect("shown");
            let known = shown.keys().cloned().collect();
            for entry in value["entries"].as_array().into_iter().flatten() {
                let Ok(entry) = serde_json::from_value::<Entry>(entry.clone()) else {
                    continue;
                };
                if entry.status.open() {
                    shown.insert(entry.id.clone(), entry);
                } else {
                    shown.remove(&entry.id);
                }
            }
            known
        };
        self.announce(value, &known);
        self.acknowledge(versions(&self.thread_id, batch, state));
        Ok(())
    }

    fn announce(&self, value: Value, known: &HashSet<String>) {
        if let Ok(change) = typed::<Change>(value) {
            self.hub.announce(&change, &|e| !known.contains(&e.id));
        }
    }

    fn refused(&self, error: &AppError) {
        if error.code == "notFound" {
            // The thread was deleted.
            if let Some(runner) = self.hub.runner(&self.runner_id) {
                runner.send(ToRunner::Stop {
                    thread_id: self.thread_id.clone(),
                });
            }
        } else {
            eprintln!(
                "Agent: a report about thread {} was refused: {error}",
                self.thread_id
            );
        }
    }
}

/// The database is away or busy, and the same report can work later.
fn passing(error: &AppError) -> bool {
    error.status >= 500 || error.status == 429
}

fn versions(
    thread_id: &str,
    batch: &[(u64, Entry)],
    state: Option<&(u64, RunnerState)>,
) -> BTreeMap<String, u64> {
    batch
        .iter()
        .map(|(v, e)| (format!("{thread_id}/{}", e.id), *v))
        .chain(state.map(|(v, _)| (thread_id.to_owned(), *v)))
        .collect()
}
