//! What the page knows about the user's PCs and the open thread, kept current by one WebSocket
//! (`/api/v1/agent/live`), and every request about them.

use std::cell::Cell;
use std::rc::Rc;

use dar_agent_protocol::{
    Attachment, Body, Entry, LiveEvent, LiveRequest, LocalServer, PC_SOURCE, PreviewAct,
    PreviewEvent, PreviewState, QueueChange, Queued, Reply, Request, Runner, Schedule,
    ScheduleItem, SendRequest, ThreadState, Workspace,
};
use futures::StreamExt;
use futures::channel::{mpsc, oneshot};
use leptos::prelude::*;
use leptos::task::spawn_local;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::Closure;
use wasm_bindgen_futures::JsFuture;

use super::project::PcFolder;
use super::repository::PcRepository;
use crate::agent::surfaces::{WorkspaceFileContent, encode_uri};
use crate::api::{self, BrowserSession, Req};

const BASE: &str = "/api/v1/agent";

#[derive(Clone, Debug, PartialEq)]
pub struct Failure {
    /// `runnerOffline`, `runnerTimeout`, `cancelled` (the password sheet was closed), …
    pub code: String,
    pub message: String,
}

pub type Result<T> = std::result::Result<T, Failure>;

/// One entry of the conversation. Only its own signal changes while text arrives.
#[derive(Clone)]
pub struct Row {
    pub id: String,
    /// What it is and the subagent it belongs to never change.
    pub kind: Kind,
    pub parent: Option<String>,
    pub entry: ArcRwSignal<Entry>,
}

impl PartialEq for Row {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    User,
    Text,
    Reasoning,
    Command,
    Edit,
    Tool,
    Todos,
    Agent,
    Plan,
    Question,
    Approval,
    Turn,
    Notice,
    Page,
}

impl Kind {
    fn of(body: &Body) -> Self {
        match body {
            Body::User { .. } => Self::User,
            Body::Text { .. } => Self::Text,
            Body::Reasoning { .. } => Self::Reasoning,
            Body::Command { .. } => Self::Command,
            Body::Edit { .. } => Self::Edit,
            Body::Tool { .. } => Self::Tool,
            Body::Todos { .. } => Self::Todos,
            Body::Agent { .. } => Self::Agent,
            Body::Plan { .. } => Self::Plan,
            Body::Question { .. } => Self::Question,
            Body::Approval { .. } => Self::Approval,
            Body::Turn { .. } => Self::Turn,
            Body::Notice { .. } => Self::Notice,
            Body::Page { .. } => Self::Page,
        }
    }
}

/// What any thread on a PC, open or not, just became.
#[derive(Clone, Debug, PartialEq)]
pub struct Heard {
    pub thread_id: String,
    pub revision: u32,
    pub title: String,
    pub modified_at: f64,
    pub state: ThreadState,
}

/// Who asks to connect a PC, before the user agrees.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingInfo {
    pub hostname: String,
    pub name: String,
    /// The PC was connected before.
    pub known: bool,
}

#[derive(Deserialize)]
struct RunnerList {
    items: Vec<Runner>,
    confirmed: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Loaded {
    entries: Vec<Entry>,
    next_before: Option<u32>,
    state: ThreadState,
}

/// The answer to a change of a thread.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Changed {
    thread_id: String,
    revision: u32,
    title: String,
    modified_at: f64,
    state: ThreadState,
    entries: Vec<Entry>,
    /// Entries from this number on are gone.
    #[serde(default)]
    removed: Option<u32>,
}

#[derive(Clone, Copy)]
pub struct Pcs {
    csrf: StoredValue<String>,
    /// `None` until the first answer.
    pub runners: RwSignal<Option<Vec<Runner>>>,
    /// Whether changes reach this page at once.
    pub live: RwSignal<bool>,
    /// The password sheet is open. Requests that need it wait for `confirm` or `dismiss`.
    pub asking: RwSignal<bool>,
    /// The password was given in this session. What the page only asks for by itself waits
    /// for that, so just reading a thread never opens the sheet.
    pub confirmed: RwSignal<bool>,
    /// The open thread and what is known about it.
    pub thread: RwSignal<Option<String>>,
    pub state: RwSignal<ThreadState>,
    pub rows: RwSignal<Vec<Row>>,
    pub loading: RwSignal<bool>,
    /// There are older entries; `earlier` loads them.
    pub next_before: RwSignal<Option<u32>>,
    /// Why the thread could not be loaded.
    pub error: RwSignal<String>,
    waiting: StoredValue<Vec<oneshot::Sender<bool>>>,
    socket: StoredValue<Option<web_sys::WebSocket>, LocalStorage>,
    /// Events that arrive while the thread loads; they apply after it.
    held: StoredValue<Option<Vec<LiveEvent>>>,
    /// Only the last load counts.
    serial: StoredValue<u32>,
    heard: StoredValue<Option<Callback<Heard>>>,
    preview: StoredValue<Option<Callback<PreviewEvent>>>,
    organized: StoredValue<Option<Callback<()>>>,
}

enum Signal {
    Open,
    Text(String),
    Closed,
}

impl Pcs {
    /// Connects, until the component that called this goes away.
    pub fn new(session: &BrowserSession) -> Self {
        Self::unconnected(&session.csrf_token).connected()
    }

    /// A second open thread on the same page. It shares the PCs and the password sheet.
    pub fn beside(main: Self, session: &BrowserSession) -> Self {
        Self {
            runners: main.runners,
            asking: main.asking,
            confirmed: main.confirmed,
            waiting: main.waiting,
            ..Self::unconnected(&session.csrf_token)
        }
        .connected()
    }

    fn connected(self) -> Self {
        let pcs = self;
        let stop = Rc::new(Cell::new(false));
        spawn_local(pcs.run(stop.clone()));
        let stop = send_wrapper::SendWrapper::new(stop);
        on_cleanup(move || {
            stop.set(true);
            pcs.socket.try_with_value(|socket| {
                if let Some(socket) = socket {
                    let _ = socket.close();
                }
            });
        });
        pcs
    }

    fn unconnected(csrf: &str) -> Self {
        Self {
            csrf: StoredValue::new(csrf.to_owned()),
            runners: RwSignal::new(None),
            live: RwSignal::new(false),
            asking: RwSignal::new(false),
            confirmed: RwSignal::new(false),
            thread: RwSignal::new(None),
            state: RwSignal::new(ThreadState::default()),
            rows: RwSignal::new(Vec::new()),
            loading: RwSignal::new(false),
            next_before: RwSignal::new(None),
            error: RwSignal::new(String::new()),
            waiting: StoredValue::new(Vec::new()),
            socket: StoredValue::new_local(None),
            held: StoredValue::new(None),
            serial: StoredValue::new(0),
            heard: StoredValue::new(None),
            preview: StoredValue::new(None),
            organized: StoredValue::new(None),
        }
    }

    /// Calls back for every thread that changes, for the thread list and notifications.
    pub fn on_heard(self, callback: Callback<Heard>) {
        self.heard.set_value(Some(callback));
    }

    /// Calls back when an agent changed projects, or which threads are pinned or settled.
    pub fn on_organized(self, callback: Callback<()>) {
        self.organized.set_value(Some(callback));
    }

    /// Calls back for what happens in the open thread's preview.
    pub fn on_preview(self, callback: Callback<PreviewEvent>) {
        self.preview.set_value(Some(callback));
    }

    /// Whether this page is making the thread right now.
    pub fn starting(self, id: &str) -> bool {
        self.thread.with_untracked(|t| t.as_deref() == Some(id))
    }

    pub fn runner(self, id: &str) -> Option<Runner> {
        self.runners
            .with(|list| list.iter().flatten().find(|r| r.id == id).cloned())
    }

    // The connection.

    async fn run(self, stop: Rc<Cell<bool>>) {
        let mut failures = 0u32;
        while !stop.get() {
            let (send, mut signals) = mpsc::unbounded();
            let Some((socket, callbacks)) = connect(&send) else {
                return;
            };
            self.socket.try_set_value(Some(socket.clone()));
            while let Some(signal) = signals.next().await {
                if stop.get() {
                    break;
                }
                match signal {
                    Signal::Open => {
                        failures = 0;
                        self.live.set(true);
                        spawn_local(async move {
                            let _ = self.refresh().await;
                        });
                        self.say_watch();
                    }
                    Signal::Text(text) => {
                        if let Ok(event) = serde_json::from_str(&text) {
                            self.event(event);
                        }
                    }
                    Signal::Closed => break,
                }
            }
            socket.set_onopen(None);
            socket.set_onmessage(None);
            socket.set_onclose(None);
            let _ = socket.close();
            drop(callbacks);
            if stop.get() {
                return;
            }
            self.live.set(false);
            failures += 1;
            crate::sleep(500 << failures.min(5)).await;
        }
    }

    fn say_watch(self) {
        let request = LiveRequest::Watch {
            thread_id: self.thread.get_untracked(),
        };
        self.say(&request);
    }

    /// Does something in the open thread's preview. `on_preview` hears what comes of it.
    pub fn act(self, act: PreviewAct) {
        self.say(&LiveRequest::Preview { act });
    }

    fn say(self, request: &LiveRequest) {
        let text = serde_json::to_string(request).expect("request");
        self.socket.try_with_value(|socket| {
            if let Some(socket) = socket
                && socket.ready_state() == web_sys::WebSocket::OPEN
            {
                let _ = socket.send_with_str(&text);
            }
        });
    }

    /// Shows a thread, or none.
    pub fn watch(self, thread_id: Option<String>) {
        if self.thread.get_untracked() == thread_id {
            return;
        }
        self.serial.update_value(|n| *n += 1);
        self.held.set_value(None);
        self.loading.set(thread_id.is_some());
        self.rows.set(Vec::new());
        self.next_before.set(None);
        self.state.set(ThreadState::default());
        self.error.set(String::new());
        self.thread.set(thread_id.clone());
        self.say_watch();
        if let Some(id) = thread_id {
            self.load(id);
        }
    }

    fn load(self, thread_id: String) {
        self.serial.update_value(|n| *n += 1);
        let serial = self.serial.get_value();
        self.held.set_value(Some(Vec::new()));
        spawn_local(async move {
            loop {
                let route = format!("{BASE}/threads/{thread_id}/entries");
                let answer = self.request::<Loaded>("GET", &route, None).await;
                if self.serial.try_get_value() != Some(serial) {
                    return;
                }
                match answer {
                    Ok(loaded) => {
                        self.loaded(loaded);
                        return;
                    }
                    Err(e) => {
                        self.error.set(e.message);
                        crate::sleep(3000).await;
                    }
                }
            }
        });
    }

    fn loaded(self, loaded: Loaded) {
        self.error.set(String::new());
        self.loading.set(false);
        self.rows.update(|rows| {
            let first = loaded.entries.first().map_or(0, |e| e.sequence);
            let older = rows
                .first()
                .is_some_and(|r| r.entry.with_untracked(|e| e.sequence < first));
            if older {
                rows.retain(|r| r.entry.with_untracked(|e| e.sequence < first));
            } else {
                rows.clear();
                self.next_before.set(loaded.next_before);
            }
            for entry in loaded.entries {
                put(rows, entry);
            }
        });
        self.state.set(loaded.state);
        for event in self
            .held
            .try_update_value(Option::take)
            .flatten()
            .into_iter()
            .flatten()
        {
            self.event(event);
        }
    }

    /// Loads older entries.
    pub async fn earlier(self) -> Result<()> {
        let (Some(id), Some(before)) = (
            self.thread.get_untracked(),
            self.next_before.get_untracked(),
        ) else {
            return Ok(());
        };
        let route = format!("{BASE}/threads/{id}/entries?before={before}");
        let loaded: Loaded = self.request("GET", &route, None).await?;
        if self.next_before.get_untracked() == Some(before)
            && self.thread.get_untracked() == Some(id)
        {
            self.next_before.set(loaded.next_before);
            self.rows.update(|rows| {
                for entry in loaded.entries {
                    put(rows, entry);
                }
            });
        }
        Ok(())
    }

    fn event(self, event: LiveEvent) {
        let open = |id: &str| self.thread.with_untracked(|t| t.as_deref() == Some(id));
        let this = match &event {
            LiveEvent::State { thread_id, .. }
            | LiveEvent::Entry { thread_id, .. }
            | LiveEvent::Append { thread_id, .. }
            | LiveEvent::Removed { thread_id, .. } => open(thread_id),
            _ => false,
        };
        if this
            && self
                .held
                .try_update_value(|held| match held {
                    Some(held) => {
                        held.push(event.clone());
                        true
                    }
                    None => false,
                })
                .unwrap_or(false)
        {
            return;
        }
        match event {
            // What happened between two connections, or before the page was watching.
            LiveEvent::Watching { thread_id } => {
                if open(&thread_id) {
                    self.load(thread_id);
                }
            }
            LiveEvent::State {
                thread_id,
                revision,
                title,
                modified_at,
                state,
            } => {
                if this {
                    self.state.set((*state).clone());
                }
                self.tell(Heard {
                    thread_id,
                    revision,
                    title,
                    modified_at,
                    state: *state,
                });
            }
            LiveEvent::Entry { entry, .. } if this => self.show(*entry),
            LiveEvent::Append {
                thread_id,
                entry_id,
                from,
                text,
                modified_at,
            } if this => {
                let row = self
                    .rows
                    .with_untracked(|rows| rows.iter().rev().find(|r| r.id == entry_id).cloned());
                let fits = row.is_some_and(|row| {
                    row.entry
                        .try_update(|entry| entry.append(from, &text, modified_at))
                        .unwrap_or(false)
                });
                if !fits {
                    self.load(thread_id);
                }
            }
            LiveEvent::Runner { runner } => self.show_runner(*runner),
            LiveEvent::RunnerRemoved { id } => self.runners.update(|list| {
                if let Some(list) = list {
                    list.retain(|r| r.id != id);
                }
            }),
            LiveEvent::Removed { from, .. } if this => self.cut(from),
            LiveEvent::Preview { thread_id, event } => {
                let callback = self.preview.try_get_value().flatten();
                if let Some(callback) = callback.filter(|_| open(&thread_id)) {
                    callback.try_run(event);
                }
            }
            LiveEvent::Organized {} => {
                if let Some(callback) = self.organized.try_get_value().flatten() {
                    callback.try_run(());
                }
            }
            LiveEvent::Entry { .. } | LiveEvent::Append { .. } | LiveEvent::Removed { .. } => {}
        }
    }

    fn tell(self, heard: Heard) {
        if let Some(callback) = self.heard.try_get_value().flatten() {
            callback.run(heard);
        }
    }

    fn show(self, entry: Entry) {
        let known = self
            .rows
            .with_untracked(|rows| rows.iter().rev().find(|r| r.id == entry.id).cloned());
        match known {
            Some(row) => row.entry.set(entry),
            None => self.rows.update(|rows| put(rows, entry)),
        }
    }

    /// Forgets entries from a number on.
    fn cut(self, from: u32) {
        self.rows
            .update(|rows| rows.retain(|r| r.entry.with_untracked(|e| e.sequence < from)));
    }

    fn show_runner(self, runner: Runner) {
        self.runners.update(|list| {
            let list = list.get_or_insert_default();
            match list.iter_mut().find(|r| r.id == runner.id) {
                Some(old) => *old = runner,
                None => list.push(runner),
            }
        });
    }

    // Requests. Those that reach a PC open the password sheet once per session and wait for it.

    async fn request<T: DeserializeOwned>(
        self,
        method: &str,
        route: &str,
        body: Option<Value>,
    ) -> Result<T> {
        loop {
            let csrf = self.csrf.try_get_value().unwrap_or_default();
            let request = Req {
                method,
                body: body.as_ref().map(Value::to_string),
                csrf: Some(&csrf),
                ..Req::default()
            };
            match ask(route, request).await {
                Err(e) if e.code == "passwordRequired" => {
                    let (send, confirmed) = oneshot::channel();
                    self.waiting.update_value(|w| w.push(send));
                    self.asking.set(true);
                    if confirmed.await != Ok(true) {
                        return Err(Failure {
                            code: "cancelled".into(),
                            message: "Your password is needed to work on your PCs.".into(),
                        });
                    }
                }
                Err(e) => return Err(e),
                Ok(value) => {
                    return serde_json::from_value(value).map_err(|_| Failure {
                        code: "unexpected".into(),
                        message: "Dar and this page have different versions. Reload the page."
                            .into(),
                    });
                }
            }
        }
    }

    /// The password sheet: requests that waited go on.
    pub async fn confirm(self, password: &str) -> Result<()> {
        let body = json!({ "password": password }).to_string();
        let csrf = self.csrf.get_value();
        let request = Req {
            method: "POST",
            body: Some(body),
            csrf: Some(&csrf),
            ..Req::default()
        };
        ask(&format!("{BASE}/confirm"), request).await?;
        self.answer(true);
        Ok(())
    }

    /// The password sheet was closed: requests that waited fail with `cancelled`.
    pub fn dismiss(self) {
        self.answer(false);
    }

    fn answer(self, confirmed: bool) {
        self.asking.set(false);
        if confirmed {
            self.confirmed.set(true);
        }
        for waiting in self
            .waiting
            .try_update_value(std::mem::take)
            .unwrap_or_default()
        {
            let _ = waiting.send(confirmed);
        }
    }

    pub async fn refresh(self) -> Result<()> {
        let list: RunnerList = self
            .request("GET", &format!("{BASE}/runners"), None)
            .await?;
        self.runners.set(Some(list.items));
        self.confirmed.set(list.confirmed);
        Ok(())
    }

    /// What a code from `dar-runner connect` stands for. The dash and the case do not matter.
    pub async fn pairing(self, code: &str) -> Result<PairingInfo> {
        self.request("GET", &format!("{BASE}/pair/{}", plain(code)), None)
            .await
    }

    pub async fn pair(self, code: &str, name: &str) -> Result<Runner> {
        let route = format!("{BASE}/pair/{}", plain(code));
        let runner: Runner = self
            .request("POST", &route, Some(json!({ "name": name })))
            .await?;
        self.show_runner(runner.clone());
        Ok(runner)
    }

    pub async fn rename_runner(self, id: &str, name: &str) -> Result<()> {
        let route = format!("{BASE}/runners/{id}");
        let runner = self
            .request("PATCH", &route, Some(json!({ "name": name })))
            .await?;
        self.show_runner(runner);
        Ok(())
    }

    /// Forgets a PC. Its threads stay readable.
    pub async fn remove_runner(self, id: &str) -> Result<()> {
        let route = format!("{BASE}/runners/{id}");
        let _: Value = self.request("DELETE", &route, None).await?;
        self.runners.update(|list| {
            if let Some(list) = list {
                list.retain(|r| r.id != id);
            }
        });
        Ok(())
    }

    /// Makes an empty thread. The same ID makes the same thread.
    pub async fn create_thread<T: DeserializeOwned>(self, id: &str, project_id: &str) -> Result<T> {
        let body = json!({ "id": id, "projectId": project_id });
        self.request("POST", &format!("{BASE}/threads"), Some(body))
            .await
    }

    pub async fn create_project<T: DeserializeOwned>(
        self,
        id: &str,
        name: &str,
        runner_id: &str,
        folder: &str,
    ) -> Result<T> {
        let body = json!({
            "id": id,
            "name": name,
            "sourceType": PC_SOURCE,
            "sourceRef": format!("{runner_id}:{folder}"),
        });
        self.request("POST", &format!("{BASE}/projects"), Some(body))
            .await
    }

    /// Repositories the user can open in Dar.
    pub async fn repositories<T: DeserializeOwned>(self) -> Result<T> {
        self.request("GET", "/api/v1/git/repositories", None).await
    }

    /// Clones a repository in Dar to a PC; answers the folder it is in.
    pub async fn clone_repository(self, wanted: PcRepository) -> Result<PcFolder> {
        #[derive(Deserialize)]
        struct Cloned {
            path: String,
        }
        let route = format!("{BASE}/runners/{}/repository", wanted.runner);
        let body = json!({ "folderId": wanted.id, "path": wanted.folder });
        let cloned: Cloned = self.request("POST", &route, Some(body)).await?;
        Ok(PcFolder {
            runner: wanted.runner,
            path: cloned.path,
        })
    }

    /// `Folders`, `Inspect`, `Refresh` or `Limits` of a PC.
    pub async fn ask_runner<T: DeserializeOwned>(self, id: &str, request: Request) -> Result<T> {
        let route = format!("{BASE}/runners/{id}/request");
        self.request("POST", &route, Some(json!(request))).await
    }

    /// `commands`, `gitStatus`, `changes`, `gitAction` or `restore` in the open thread's folder.
    pub async fn ask_thread<T: DeserializeOwned>(self, method: &str, params: Value) -> Result<T> {
        let body = json!({ "method": method, "params": params });
        self.request("POST", &self.route("/request")?, Some(body))
            .await
    }

    /// A file of the open thread's workspace, or one that its agent captured.
    pub async fn file(self, path: &str) -> Result<WorkspaceFileContent> {
        let route = self.route(&format!("/file?path={}", encode_uri(path)))?;
        self.request("GET", &route, None).await
    }

    /// Where the page of an entry is.
    pub fn shown(self, entry_id: &str) -> String {
        self.route(&format!("/shown/{entry_id}"))
            .unwrap_or_default()
    }

    /// Opens a page in the thread's preview. Without one it answers how the preview is; none
    /// when nothing is open.
    pub async fn open_preview(self, url: Option<&str>) -> Result<Option<PreviewState>> {
        self.ask_thread("previewOpen", json!({ "url": url })).await
    }

    /// Web servers that run in the thread's folder.
    pub async fn preview_servers(self) -> Result<Vec<LocalServer>> {
        #[derive(Deserialize)]
        struct List {
            items: Vec<LocalServer>,
        }
        let list: List = self.ask_thread("previewServers", json!({})).await?;
        Ok(list.items)
    }

    fn route(self, rest: &str) -> Result<String> {
        match self.thread.try_get_untracked().flatten() {
            Some(id) => Ok(format!("{BASE}/threads/{id}{rest}")),
            None => Err(Failure {
                code: "notFound".into(),
                message: "No thread is open.".into(),
            }),
        }
    }

    async fn change(self, method: &str, rest: &str, body: Value) -> Result<()> {
        let route = self.route(rest)?;
        let changed: Changed = self.request(method, &route, Some(body)).await?;
        if self
            .thread
            .with_untracked(|t| t.as_ref() == Some(&changed.thread_id))
        {
            if let Some(from) = changed.removed {
                self.cut(from);
            }
            for entry in changed.entries {
                self.show(entry);
            }
            self.state.set(changed.state.clone());
        }
        self.tell(Heard {
            thread_id: changed.thread_id,
            revision: changed.revision,
            title: changed.title,
            modified_at: changed.modified_at,
            state: changed.state,
        });
        Ok(())
    }

    /// Starts a turn. While the agent works it joins the turn, or with `queue` waits for the
    /// next one. The same message with the same ID is only sent once, so it can be repeated.
    pub async fn send(self, message: Queued, queue: bool) -> Result<()> {
        let request = SendRequest {
            message,
            queue,
            replaces: None,
        };
        self.change("POST", "/send", json!(request)).await
    }

    /// Sends a message in place of an earlier one. That one and everything after it is removed.
    pub async fn replace(self, old: &str, message: Queued) -> Result<()> {
        let request = SendRequest {
            message,
            queue: false,
            replaces: Some(old.to_owned()),
        };
        self.change("POST", "/send", json!(request)).await
    }

    /// Copies the open thread up to an entry into a new one.
    pub async fn fork<T: DeserializeOwned>(self, sequence: u32) -> Result<T> {
        let body = json!({ "id": crate::random_uuid(), "sequence": sequence });
        self.request("POST", &self.route("/fork")?, Some(body))
            .await
    }

    /// Makes a thread that knows what was said in another one so far.
    pub async fn side_chat<T: DeserializeOwned>(self, from: &str, id: &str) -> Result<T> {
        let body = json!({ "id": id, "side": true });
        self.request("POST", &format!("{BASE}/threads/{from}/fork"), Some(body))
            .await
    }

    /// Prompts that start by themselves.
    pub async fn schedules(self) -> Result<Vec<ScheduleItem>> {
        #[derive(Deserialize)]
        struct List {
            items: Vec<ScheduleItem>,
        }
        let list: List = self
            .request("GET", &format!("{BASE}/schedules"), None)
            .await?;
        Ok(list.items)
    }

    /// Adds or changes one.
    pub async fn put_schedule(self, id: &str, project_id: &str, schedule: &Schedule) -> Result<()> {
        let mut body = json!(schedule);
        body["projectId"] = json!(project_id);
        let route = format!("{BASE}/schedules/{id}");
        let _: Value = self.request("PUT", &route, Some(body)).await?;
        Ok(())
    }

    pub async fn remove_schedule(self, id: &str) -> Result<()> {
        let route = format!("{BASE}/schedules/{id}");
        let _: Value = self.request("DELETE", &route, None).await?;
        Ok(())
    }

    /// Starts one now; answers its thread.
    pub async fn start_schedule(self, id: &str) -> Result<String> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Started {
            thread_id: String,
        }
        let route = format!("{BASE}/schedules/{id}/start");
        let started: Started = self.request("POST", &route, Some(json!({}))).await?;
        Ok(started.thread_id)
    }

    /// Which browsers hear about agents while no page is open.
    pub async fn push<T: DeserializeOwned>(self, method: &str, body: Option<Value>) -> Result<T> {
        self.request(method, &format!("{BASE}/push"), body).await
    }

    /// Every entry of any thread, oldest first.
    pub async fn history(self, thread_id: &str) -> Result<Vec<Entry>> {
        let route = format!("{BASE}/threads/{thread_id}/entries");
        let mut pages: Vec<Vec<Entry>> = Vec::new();
        let mut before = None;
        loop {
            let route = match before {
                Some(n) => format!("{route}?before={n}"),
                None => route.clone(),
            };
            let page: Loaded = self.request("GET", &route, None).await?;
            pages.push(page.entries);
            before = page.next_before;
            if before.is_none() {
                return Ok(pages.into_iter().rev().flatten().collect());
            }
        }
    }

    pub async fn change_queue(self, change: QueueChange) -> Result<()> {
        self.change("POST", "/queue", json!(change)).await
    }

    /// Where the thread works. Only before its first message.
    pub async fn place(self, workspace: Workspace) -> Result<()> {
        self.change("PATCH", "/state", json!({ "workspace": workspace }))
            .await
    }

    pub async fn stop(self) -> Result<()> {
        self.change("POST", "/stop", json!({})).await
    }

    /// Answers a waiting approval or question.
    pub async fn reply(self, entry_id: &str, reply: Reply) -> Result<()> {
        let route = self.route(&format!("/entries/{entry_id}/reply"))?;
        let _: Value = self.request("POST", &route, Some(json!(reply))).await?;
        Ok(())
    }

    /// Stores a file for a message of the open thread.
    pub async fn upload(self, file: web_sys::File) -> Result<Attachment> {
        let name = js_sys::encode_uri_component(&file.name());
        let id = crate::random_uuid();
        let route = self.route(&format!("/attachments/{id}?name={name}"))?;
        let kind = Some(file.type_()).filter(|t| !t.is_empty());
        let kind = kind.unwrap_or_else(|| "application/octet-stream".into());
        let csrf = self.csrf.get_value();
        let request = Req {
            method: "PUT",
            headers: &[("content-type", &kind)],
            raw: Some(file.into()),
            csrf: Some(&csrf),
            ..Req::default()
        };
        serde_json::from_value(ask(&route, request).await?).map_err(|e| Failure {
            code: "unexpected".into(),
            message: e.to_string(),
        })
    }
}

fn plain(code: &str) -> String {
    code.chars()
        .filter(char::is_ascii_alphanumeric)
        .collect::<String>()
        .to_uppercase()
}

/// Puts a new entry where its number belongs, or replaces the one with its ID.
fn put(rows: &mut Vec<Row>, entry: Entry) {
    if let Some(row) = rows.iter().find(|r| r.id == entry.id) {
        row.entry.set(entry);
        return;
    }
    let at = rows
        .iter()
        .rposition(|r| r.entry.with_untracked(|e| e.sequence <= entry.sequence))
        .map_or(0, |i| i + 1);
    let row = Row {
        id: entry.id.clone(),
        kind: Kind::of(&entry.body),
        parent: entry.parent.clone(),
        entry: ArcRwSignal::new(entry),
    };
    rows.insert(at, row);
}

async fn ask(route: &str, request: Req<'_>) -> Result<Value> {
    let unexpected = |message: &str| Failure {
        code: "unexpected".into(),
        message: message.into(),
    };
    let response = api::fetch(route, request).await.map_err(|e| Failure {
        code: "offline".into(),
        message: e.message,
    })?;
    let unreadable =
        || unexpected("The instance returned an unexpected response. Try again shortly.");
    let text = match response.text() {
        Ok(promise) => JsFuture::from(promise)
            .await
            .ok()
            .and_then(|v| v.as_string()),
        Err(_) => None,
    };
    let value: Value = text
        .and_then(|t| serde_json::from_str(&t).ok())
        .ok_or_else(unreadable)?;
    if response.ok() {
        return Ok(value);
    }
    let error = &value["error"];
    let code = error["code"].as_str().unwrap_or("unexpected").to_owned();
    let message = match (error["message"].as_str(), code.as_str()) {
        // Errors without a sentence of their own carry only their code.
        (Some(message), code) if message != code => message.to_owned(),
        (_, "notFound") => "This is not there any more.".into(),
        (_, "conflict") => "This was changed in the meantime. Try again.".into(),
        (_, "quotaExceeded") => "There is no more room for this.".into(),
        (_, "tooManyAttempts" | "rateLimited") => "Too many attempts. Wait a while.".into(),
        _ => "The request could not be completed.".into(),
    };
    Err(Failure { code, message })
}

type Callbacks = (
    Closure<dyn FnMut()>,
    Closure<dyn FnMut(web_sys::MessageEvent)>,
    Closure<dyn FnMut()>,
);

fn connect(send: &mpsc::UnboundedSender<Signal>) -> Option<(web_sys::WebSocket, Callbacks)> {
    let origin = web_sys::window()?.location().origin().ok()?;
    let address = format!("{}{BASE}/live", origin.replacen("http", "ws", 1));
    let socket = web_sys::WebSocket::new(&address).ok()?;
    let (opened, said, closed) = (send.clone(), send.clone(), send.clone());
    let callbacks: Callbacks = (
        Closure::new(move || {
            let _ = opened.unbounded_send(Signal::Open);
        }),
        Closure::new(move |event: web_sys::MessageEvent| {
            if let Some(text) = event.data().as_string() {
                let _ = said.unbounded_send(Signal::Text(text));
            }
        }),
        Closure::new(move || {
            let _ = closed.unbounded_send(Signal::Closed);
        }),
    );
    socket.set_onopen(Some(callbacks.0.as_ref().unchecked_ref()));
    socket.set_onmessage(Some(callbacks.1.as_ref().unchecked_ref()));
    socket.set_onclose(Some(callbacks.2.as_ref().unchecked_ref()));
    Some((socket, callbacks))
}

#[cfg(test)]
mod tests {
    use super::*;
    use dar_agent_protocol::EntryStatus;

    fn entry(id: &str, sequence: u32, text: &str) -> Entry {
        Entry {
            id: id.into(),
            turn_id: "t".into(),
            parent: None,
            sequence,
            status: EntryStatus::Running,
            body: Body::Text { text: text.into() },
            created_at: 0.0,
            modified_at: 0.0,
        }
    }

    fn said(id: &str, text: &str) -> LiveEvent {
        LiveEvent::Entry {
            thread_id: "a".into(),
            entry: Box::new(entry(id, 2, text)),
        }
    }

    fn append(from: usize, text: &str) -> LiveEvent {
        LiveEvent::Append {
            thread_id: "a".into(),
            entry_id: "two".into(),
            from,
            text: text.into(),
            modified_at: 1.0,
        }
    }

    fn texts(pcs: Pcs) -> Vec<String> {
        let text = |r: &Row| match r.entry.get_untracked().body {
            Body::Text { text } => text,
            _ => unreachable!(),
        };
        pcs.rows
            .with_untracked(|rows| rows.iter().map(text).collect())
    }

    #[test]
    fn events_wait_for_the_thread_and_text_only_grows() {
        let owner = Owner::new();
        owner.set();
        let pcs = Pcs::unconnected("");
        pcs.thread.set(Some("a".into()));
        pcs.held.set_value(Some(Vec::new()));
        pcs.event(said("two", "He"));
        pcs.event(append(2, "llo"));
        assert!(texts(pcs).is_empty());
        pcs.loaded(Loaded {
            entries: vec![entry("one", 1, "Hi"), entry("two", 2, "Hel")],
            next_before: None,
            state: ThreadState::default(),
        });
        assert_eq!(texts(pcs), ["Hi", "Hello"]);
        // The same words again, and more of them.
        pcs.event(append(2, "llo"));
        pcs.event(append(5, " you"));
        assert_eq!(texts(pcs), ["Hi", "Hello you"]);
        // Another thread's text is not shown.
        pcs.event(LiveEvent::Entry {
            thread_id: "b".into(),
            entry: Box::new(entry("x", 1, "no")),
        });
        assert_eq!(texts(pcs).len(), 2);
    }

    #[test]
    fn older_entries_stay_when_the_thread_is_loaded_again() {
        let owner = Owner::new();
        owner.set();
        let pcs = Pcs::unconnected("");
        for (id, sequence) in [("c", 3), ("a", 1), ("b", 2)] {
            pcs.rows.update(|rows| put(rows, entry(id, sequence, id)));
        }
        pcs.loaded(Loaded {
            entries: vec![entry("b", 2, "B"), entry("d", 4, "d")],
            next_before: Some(2),
            state: ThreadState::default(),
        });
        assert_eq!(texts(pcs), ["a", "B", "d"]);
        assert_eq!(pcs.next_before.get_untracked(), None);
    }

    #[test]
    fn a_typed_code_is_plain() {
        assert_eq!(plain("abcd-2345 "), "ABCD2345");
    }
}
