//! The connection between Dar and a runner, and the one between Dar and a page.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    AppRequest, Ask, Attachment, Context, Entry, Outcome, Permission, PreviewAct, PreviewEvent,
    Queued, Reply, Settings, ThreadState, ThreadStatus, Workspace,
};

/// What a runner says about itself.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RunnerInfo {
    pub protocol: u32,
    pub version: String,
    pub hostname: String,
    /// Folders its owner allows agents to work in.
    pub folders: Vec<String>,
    /// The most an agent may do here, whatever Dar asks for.
    pub highest: Permission,
    pub terminal: bool,
    /// A browser is there for previews, and its owner allows them.
    pub preview: bool,
    /// It can clone repositories of this Dar.
    pub repositories: bool,
    pub providers: Vec<ProviderInfo>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProviderInfo {
    pub id: String,
    pub name: String,
    pub version: String,
    pub ready: bool,
    /// Why it is not ready.
    pub message: String,
    pub models: Vec<ModelInfo>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ModelInfo {
    pub id: String,
    pub name: String,
    pub is_default: bool,
    pub efforts: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_effort: Option<String>,
}

/// A user message on its way to an agent, with everything the runner needs to act on it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Message {
    pub thread_id: String,
    pub id: String,
    /// The project's folder.
    pub folder: String,
    pub content: String,
    pub settings: Settings,
    /// The runner downloads them from `/api/v1/agent/runner/attachments/{thread}/{id}`.
    #[serde(default)]
    pub attachments: Vec<Attachment>,
    pub workspace: Workspace,
    /// The provider's own conversation to continue.
    #[serde(default)]
    pub session: Option<String>,
    /// What was said in the thread that this session does not know.
    #[serde(default)]
    pub missed: String,
}

/// The runner's side of a thread. Dar merges it into its `ThreadState`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RunnerState {
    pub status: ThreadStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<Outcome>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<Context>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace: Option<Workspace>,
    /// The provider's conversation by provider ID; Dar fills in what it has seen.
    pub sessions: BTreeMap<String, String>,
}

/// One thing Dar must store, and the version it acknowledges.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Update {
    pub thread_id: String,
    pub version: u64,
    pub change: ThreadChange,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "camelCase")]
pub enum ThreadChange {
    Entry(Entry),
    State(RunnerState),
}

impl Update {
    /// What a newer update replaces: the same entry, or the thread's state.
    pub fn key(&self) -> String {
        match &self.change {
            ThreadChange::Entry(entry) => format!("{}/{}", self.thread_id, entry.id),
            ThreadChange::State(_) => self.thread_id.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum FromRunner {
    /// First on every connection.
    Hello {
        info: RunnerInfo,
        /// Threads this runner still works on. Any other open thread of it was interrupted.
        /// The runner then reports the state of each again.
        active: Vec<String>,
    },
    Info {
        info: RunnerInfo,
    },
    /// The message reached the agent, or the entry that explains why it did not is on its way.
    Accepted {
        thread_id: String,
        message_id: String,
    },
    Updates {
        updates: Vec<Update>,
    },
    Response {
        id: u64,
        #[serde(default)]
        result: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<Failure>,
    },
    /// What the agent of a thread wants; answered with `ToRunner::Answer`.
    Ask {
        id: u64,
        thread_id: String,
        ask: Ask,
    },
    /// Only the pages that look at a thread's preview hear it.
    Preview {
        thread_id: String,
        event: PreviewEvent,
    },
    /// A program on the PC wants something; answered with `ToRunner::Answer`. `app` is a number
    /// of its own for each of them.
    App {
        id: u64,
        app: u64,
        request: AppRequest,
    },
    AppLeft {
        app: u64,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ToRunner {
    Send {
        message: Box<Message>,
    },
    Reply {
        thread_id: String,
        entry_id: String,
        reply: Reply,
    },
    Stop {
        thread_id: String,
    },
    /// Versions Dar has stored, by `Update::key`.
    Stored {
        versions: BTreeMap<String, u64>,
    },
    Request {
        id: u64,
        #[serde(flatten)]
        request: Request,
    },
    Answer {
        id: u64,
        #[serde(default)]
        result: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<Failure>,
    },
    Preview {
        thread_id: String,
        act: PreviewAct,
    },
    /// What a program on the PC hears.
    Live {
        app: u64,
        event: Box<LiveEvent>,
    },
    /// It hears nothing more and must begin again.
    LiveEnd {
        app: u64,
    },
}

/// Where a request about a thread's files, Git or terminals applies.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Place {
    pub thread_id: String,
    /// The project's folder; the thread's own worktree wins when it has one.
    pub folder: String,
    #[serde(default)]
    pub workspace: Workspace,
}

/// A question to the runner that has one answer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "method",
    content = "params",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Request {
    /// Folders inside `path`, or the allowed ones when it is empty.
    Folders {
        path: String,
    },
    /// Checks that a folder may be a project; answers its real path, name and Git branches.
    Inspect {
        path: String,
    },
    /// Clones a repository of this Dar, or finds the clone that is already there. Answers its
    /// `path`.
    Clone(CloneRepository),
    /// Looks for the agents again.
    Refresh {},
    /// Usage limits of each provider.
    Limits {},
    /// Slash commands and skills in this folder.
    Commands {
        place: Place,
        provider: String,
    },
    /// Files whose path contains the query.
    Files {
        place: Place,
        query: String,
    },
    File {
        place: Place,
        path: String,
    },
    /// Branch, changed files and what a pull request needs.
    GitStatus {
        place: Place,
    },
    Changes {
        place: Place,
        scope: ChangeScope,
    },
    GitAction {
        place: Place,
        action: GitAction,
    },
    /// Puts the workspace back to how it was before this turn.
    Restore {
        place: Place,
        turn_id: String,
    },
    /// Removes a deleted thread's worktree, checkpoints and terminals.
    Forget {
        place: Place,
    },
    TerminalOpen {
        place: Place,
        tab_id: String,
        rows: u16,
        cols: u16,
        #[serde(default)]
        command: Option<String>,
    },
    /// Output after an offset; waits a while for some.
    TerminalRead {
        thread_id: String,
        tab_id: String,
        after: u64,
    },
    TerminalInput {
        thread_id: String,
        tab_id: String,
        data: String,
    },
    TerminalResize {
        thread_id: String,
        tab_id: String,
        rows: u16,
        cols: u16,
    },
    TerminalClose {
        thread_id: String,
        #[serde(default)]
        tab_id: Option<String>,
    },
    /// Opens a page in the thread's preview. Without one it answers how the preview is, and
    /// null when nothing is open. The rest goes through `ToRunner::Preview`.
    PreviewOpen {
        place: Place,
        #[serde(default)]
        url: Option<String>,
    },
    /// Local web servers started in the thread's folder.
    PreviewServers {
        place: Place,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ChangeScope {
    /// Everything not committed.
    Uncommitted,
    /// Everything since the branch left its base.
    Branch,
    /// What one turn changed.
    Turn { turn_id: String },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum GitAction {
    /// Commits all changes, or only these paths.
    Commit {
        message: String,
        #[serde(default)]
        paths: Vec<String>,
    },
    Push,
    /// Creates a branch here and switches to it.
    Branch {
        name: String,
    },
    Switch {
        name: String,
    },
    /// Commits what is left, pushes, and opens a pull request.
    PullRequest {
        title: String,
        body: String,
        #[serde(default)]
        draft: bool,
    },
    /// Discards changes to these paths.
    Discard {
        paths: Vec<String>,
    },
}

/// A repository in Dar for a PC to work on. Its address is `/dav/git/<folderId>.git`.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloneRepository {
    pub folder_id: String,
    pub name: String,
    pub username: String,
    /// Opens only this repository.
    pub password: String,
    /// Where it goes; the runner chooses when there is none.
    #[serde(default)]
    pub path: Option<String>,
}

impl std::fmt::Debug for CloneRepository {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "CloneRepository({})", self.folder_id)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Failure {
    pub code: String,
    pub message: String,
}

/// A PC as pages see it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Runner {
    pub id: String,
    pub name: String,
    pub online: bool,
    pub created_at: f64,
    pub seen_at: f64,
    pub info: RunnerInfo,
}

/// What a page hears on `/api/v1/agent/live`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum LiveEvent {
    /// The page is now told about this thread's entries.
    Watching {
        thread_id: String,
    },
    /// Of every thread, also those not watched.
    State {
        thread_id: String,
        revision: u32,
        title: String,
        modified_at: f64,
        state: Box<ThreadState>,
    },
    Entry {
        thread_id: String,
        entry: Box<Entry>,
    },
    /// More text for an entry; see `Entry::append`.
    Append {
        thread_id: String,
        entry_id: String,
        from: usize,
        text: String,
        modified_at: f64,
    },
    /// Entries from this number on are gone; an earlier message was replaced.
    Removed {
        thread_id: String,
        from: u32,
    },
    Runner {
        runner: Box<Runner>,
    },
    RunnerRemoved {
        id: String,
    },
    /// An agent pinned, settled, snoozed or archived a thread: that is in the user's preferences.
    Organized {},
    Preview {
        thread_id: String,
        event: PreviewEvent,
    },
}

/// What a page says on the same connection.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum LiveRequest {
    Watch {
        thread_id: Option<String>,
    },
    /// In the preview of the watched thread.
    Preview {
        act: PreviewAct,
    },
}

/// `POST /api/v1/agent/pairing`, from a runner without an account yet.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingRequest {
    pub hostname: String,
    /// SHA-256 of the token the runner made, in hex. The token itself is sent when it connects.
    pub digest: String,
    /// The PC was connected before and keeps its projects.
    #[serde(default)]
    pub runner_id: Option<String>,
}

/// The code the user types on a page, and how long it works.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pairing {
    pub code: String,
    pub seconds: u64,
}

/// `POST /api/v1/agent/pairing/status`: absent when the code ended.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingStatus {
    /// Set once the user confirmed the code.
    pub runner_id: Option<String>,
    pub account: Option<String>,
}

/// A change to a thread's waiting messages.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "action",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum QueueChange {
    Remove {
        id: String,
    },
    /// Send it into the running turn, or start a turn with it.
    SendNow {
        id: String,
    },
    /// Put it before the one with this ID, or last.
    Move {
        id: String,
        before: Option<String>,
    },
    /// Other words; what is attached stays.
    Edit {
        id: String,
        content: String,
    },
    /// Continue after a turn that failed or was stopped.
    Resume,
}

/// `POST /api/v1/agent/threads/{id}/send`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SendRequest {
    #[serde(flatten)]
    pub message: Queued,
    /// While the agent works: wait for the turn to end, instead of joining it.
    #[serde(default)]
    pub queue: bool,
    /// An earlier message that this one replaces. It and everything after it is removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaces: Option<String>,
}
