//! What Dar, its pages and `dar-runner` tell each other about agent threads on a PC.
//!
//! A runner sends whole entries and states, each with a version, and repeats them until Dar
//! acknowledges that version. So nothing depends on a message arriving once or in order, and a
//! lost connection needs no special case.

mod app;
mod ask;
mod link;
mod preview;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub use app::*;
pub use ask::*;
pub use link::*;
pub use preview::*;

/// Raised when an older runner or server could misread a message.
pub const PROTOCOL: u32 = 1;

/// A project's `sourceType` when its folder is on a PC.
pub const PC_SOURCE: &str = "pc";

pub const MAX_MESSAGE_BYTES: usize = 256 * 1024;
pub const MAX_ENTRY_BYTES: usize = 384 * 1024;
/// Longest text, command output or diff kept in one entry.
pub const MAX_TEXT_BYTES: usize = 96 * 1024;
pub const MAX_ATTACHMENTS: usize = 8;
pub const MAX_ATTACHMENT_BYTES: u64 = 20 * 1024 * 1024;
pub const MAX_QUEUE: usize = 20;
/// Longest page an agent may show, with its pictures.
pub const MAX_PAGE_BYTES: usize = 300 * 1024;

/// How much an agent may do without asking.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Permission {
    /// Ask before every edit and command.
    Supervised,
    /// Edit files in the workspace; ask before commands.
    Edits,
    /// Edit and run commands inside the workspace; ask for anything outside it and for network.
    #[default]
    Workspace,
    /// Never ask.
    Full,
}

impl Permission {
    pub const ALL: [Self; 4] = [Self::Supervised, Self::Edits, Self::Workspace, Self::Full];

    /// What agents call it.
    pub fn id(self) -> &'static str {
        match self {
            Self::Supervised => "approval-required",
            Self::Edits => "auto-accept-edits",
            Self::Workspace => "auto",
            Self::Full => "full-access",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.id() == id)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Supervised => "Supervised",
            Self::Edits => "Auto-accept edits",
            Self::Workspace => "Auto in workspace",
            Self::Full => "Full access",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Self::Supervised => "Asks before every edit and command",
            Self::Edits => "Edits files in the workspace, asks before commands",
            Self::Workspace => "Works freely in the workspace, asks for anything outside it",
            Self::Full => "Never asks",
        }
    }
}

/// The program that runs a model. Models are `claude/<alias>`, `antigravity/<name>`, or Codex's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Provider {
    Claude,
    Codex,
    Antigravity,
}

impl Provider {
    pub const ALL: [Self; 3] = [Self::Claude, Self::Codex, Self::Antigravity];

    pub fn of(model: &str) -> Self {
        let named = |p: &Self| model.split_once('/').is_some_and(|(id, _)| id == p.id());
        Self::ALL.into_iter().find(named).unwrap_or(Self::Codex)
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.id() == id)
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Antigravity => "antigravity",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Claude => "Claude Code",
            Self::Codex => "Codex",
            Self::Antigravity => "Antigravity",
        }
    }

    /// The command that starts it.
    pub fn command(self) -> &'static str {
        match self {
            Self::Antigravity => "agy",
            _ => self.id(),
        }
    }
}

/// What a turn runs with. A thread keeps the last ones used.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    pub permission: Permission,
    /// Plan only: the agent proposes a plan and changes nothing.
    pub plan: bool,
}

impl Settings {
    pub fn valid(&self) -> bool {
        (1..=120).contains(&self.model.len())
            && self
                .model
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/._:[]-".contains(&b))
            && self.effort.as_ref().is_none_or(|e| {
                (1..=20).contains(&e.len()) && e.bytes().all(|b| b.is_ascii_lowercase())
            })
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Attachment {
    pub id: String,
    pub name: String,
    pub media_type: String,
    pub size: u64,
}

impl Attachment {
    pub fn valid(&self) -> bool {
        is_id(&self.id)
            && (1..=255).contains(&self.name.len())
            && !self
                .name
                .chars()
                .any(|c| c.is_control() || c == '/' || c == '\\')
            && self.name != "."
            && self.name != ".."
            && (1..=150).contains(&self.media_type.len())
            && self.media_type.is_ascii()
            && self.size <= MAX_ATTACHMENT_BYTES
    }

    pub fn is_image(&self) -> bool {
        ["image/png", "image/jpeg", "image/gif", "image/webp"].contains(&self.media_type.as_str())
    }
}

/// A lower-case UUID.
pub fn is_id(s: &str) -> bool {
    s.len() == 36
        && s.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => matches!(b, b'0'..=b'9' | b'a'..=b'f'),
        })
}

/// One item of a conversation: a message, a command, an edit, a question…
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub id: String,
    /// The user message that started the turn. A turn the agent started itself has its own ID.
    pub turn_id: String,
    /// The subagent's entry, for what a subagent did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// Position in the thread, from 1. Dar assigns it; a runner sends 0.
    #[serde(default)]
    pub sequence: u32,
    pub status: EntryStatus,
    pub body: Body,
    pub created_at: f64,
    pub modified_at: f64,
}

impl Entry {
    /// The text that grows while the entry runs.
    fn growing(&self) -> Option<&String> {
        match &self.body {
            Body::Text { text } | Body::Reasoning { text } | Body::Plan { text } => Some(text),
            Body::Command {
                output,
                truncated: false,
                ..
            } => Some(output),
            _ => None,
        }
    }

    fn growing_mut(&mut self) -> Option<&mut String> {
        match &mut self.body {
            Body::Text { text } | Body::Reasoning { text } | Body::Plan { text } => Some(text),
            Body::Command { output, .. } => Some(output),
            _ => None,
        }
    }

    /// What `newer` adds to this entry's text, when nothing else changed.
    pub fn appended<'a>(&self, newer: &'a Entry) -> Option<&'a str> {
        let text = newer.growing()?.strip_prefix(self.growing()?.as_str())?;
        let same = match (&self.body, &newer.body) {
            (Body::Text { .. }, Body::Text { .. })
            | (Body::Reasoning { .. }, Body::Reasoning { .. })
            | (Body::Plan { .. }, Body::Plan { .. }) => true,
            (
                Body::Command {
                    command: a,
                    description: b,
                    exit_code: c,
                    background: d,
                    ..
                },
                Body::Command {
                    command: e,
                    description: f,
                    exit_code: g,
                    background: h,
                    ..
                },
            ) => a == e && b == f && c == g && d == h,
            _ => false,
        };
        (same && !text.is_empty() && self.status == newer.status && self.parent == newer.parent)
            .then_some(text)
    }

    /// Adds text that starts at byte `from`. False when a part before it is missing: the page
    /// must load the thread again. Text the entry already has is left alone.
    pub fn append(&mut self, from: usize, text: &str, modified_at: f64) -> bool {
        let Some(own) = self.growing_mut() else {
            return false;
        };
        if own.len() < from {
            return false;
        }
        let known = own.len() - from;
        if known < text.len() {
            let Some(rest) = text.get(known..) else {
                return false;
            };
            own.push_str(rest);
            self.modified_at = modified_at;
        }
        true
    }

    /// Length of the growing text.
    pub fn text_len(&self) -> usize {
        self.growing().map_or(0, String::len)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum EntryStatus {
    Running,
    /// Needs the user: an approval or a question.
    Waiting,
    Completed,
    Failed,
    Cancelled,
}

impl EntryStatus {
    pub fn open(self) -> bool {
        matches!(self, Self::Running | Self::Waiting)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Body {
    User {
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<Attachment>,
        /// Sent into a turn that was already running.
        #[serde(default)]
        steered: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin: Option<Origin>,
    },
    Text {
        text: String,
    },
    Reasoning {
        text: String,
    },
    Command {
        command: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        description: Option<String>,
        #[serde(default)]
        output: String,
        /// The start of the output was dropped.
        #[serde(default)]
        truncated: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i64>,
        #[serde(default)]
        background: bool,
    },
    Edit {
        files: Vec<FileEdit>,
    },
    Tool {
        name: String,
        /// The MCP server the tool belongs to.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        server: Option<String>,
        /// One line about the call: a path, a query, an address.
        #[serde(default)]
        summary: String,
        #[serde(default)]
        input: String,
        #[serde(default)]
        output: String,
    },
    Todos {
        items: Vec<Todo>,
    },
    /// A subagent. Its own entries name this one as `parent`.
    Agent {
        name: String,
        prompt: String,
        #[serde(default)]
        summary: String,
        #[serde(default)]
        activity: String,
    },
    /// A proposed plan. It is carried out by sending a message without plan mode.
    Plan {
        text: String,
    },
    Question {
        questions: Vec<Question>,
        /// Answers by question ID; secret ones are left out.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        answers: BTreeMap<String, Vec<String>>,
    },
    Approval {
        what: ApprovalKind,
        title: String,
        /// The command, path or address, in full.
        detail: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        /// What "always in this thread" would allow; absent when that is not offered.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        remember: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        decision: Option<Decision>,
    },
    /// Closes a turn.
    Turn {
        model: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effort: Option<String>,
        duration_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        usage: Option<Usage>,
        /// Files the turn changed, and whether the state before it was saved.
        #[serde(default)]
        changed: Changed,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        error: String,
    },
    Notice {
        text: String,
    },
    /// A web page the agent made to show something. It only ever runs in a frame of its own.
    Page {
        title: String,
        html: String,
        /// CSS pixels of the frame until the page says how high it is.
        height: u32,
    },
}

impl Body {
    /// Its name on the wire.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::User { .. } => "user",
            Self::Text { .. } => "text",
            Self::Reasoning { .. } => "reasoning",
            Self::Command { .. } => "command",
            Self::Edit { .. } => "edit",
            Self::Tool { .. } => "tool",
            Self::Todos { .. } => "todos",
            Self::Agent { .. } => "agent",
            Self::Plan { .. } => "plan",
            Self::Question { .. } => "question",
            Self::Approval { .. } => "approval",
            Self::Turn { .. } => "turn",
            Self::Notice { .. } => "notice",
            Self::Page { .. } => "page",
        }
    }

    /// Everything it says, as plain text.
    pub fn words(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        let mut add = |text: &str| {
            if !text.trim().is_empty() {
                parts.push(text.to_owned());
            }
        };
        match self {
            Self::User { text, .. }
            | Self::Text { text }
            | Self::Reasoning { text }
            | Self::Plan { text }
            | Self::Notice { text } => add(text),
            Self::Command {
                command,
                output,
                exit_code,
                ..
            } => {
                add(&format!("$ {command}"));
                add(output);
                if let Some(code) = exit_code.filter(|c| *c != 0) {
                    add(&format!("Exit code {code}"));
                }
            }
            Self::Edit { files } => {
                for file in files {
                    add(&format!(
                        "{} (+{} -{})\n{}",
                        file.path, file.added, file.removed, file.diff
                    ));
                }
            }
            Self::Tool {
                name,
                server,
                summary,
                input,
                output,
            } => {
                let server = server.as_ref().map_or(String::new(), |s| format!("{s}: "));
                add(&format!("{server}{name} {summary}"));
                add(input);
                add(output);
            }
            Self::Todos { items } => {
                for item in items {
                    let mark = match item.state {
                        TodoState::Done => "x",
                        TodoState::Active => "~",
                        TodoState::Pending => " ",
                    };
                    add(&format!("[{mark}] {}", item.text));
                }
            }
            Self::Agent {
                name,
                prompt,
                summary,
                ..
            } => {
                add(name);
                add(prompt);
                add(summary);
            }
            Self::Question { questions, answers } => {
                for question in questions {
                    add(&question.question);
                    if let Some(answer) = answers.get(&question.id).filter(|_| !question.secret) {
                        add(&format!("Answer: {}", answer.join(", ")));
                    }
                }
            }
            Self::Approval { title, detail, .. } => {
                add(title);
                add(detail);
            }
            Self::Turn { error, .. } => add(error),
            Self::Page { title, .. } => add(&format!("Showed the page \u{201c}{title}\u{201d}.")),
        }
        parts.join("\n")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Change {
    Added,
    Modified,
    Deleted,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileEdit {
    /// Relative to the workspace, or absolute when outside it.
    pub path: String,
    pub change: Change,
    /// Unified hunks, without file headers.
    pub diff: String,
    pub added: u32,
    pub removed: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Changed {
    pub files: u32,
    pub added: u32,
    pub removed: u32,
    /// The workspace can be put back to how it was before this turn.
    pub checkpoint: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Todo {
    pub text: String,
    pub state: TodoState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TodoState {
    Pending,
    Active,
    Done,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Question {
    pub id: String,
    #[serde(default)]
    pub header: String,
    pub question: String,
    #[serde(default)]
    pub options: Vec<QuestionOption>,
    /// More than one option may be chosen.
    #[serde(default)]
    pub multiple: bool,
    #[serde(default)]
    pub secret: bool,
    /// A web page where the user finds the answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuestionOption {
    pub label: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ApprovalKind {
    Command,
    Edit,
    Network,
    Tool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Decision {
    Once,
    /// This and requests like it, while the agent keeps running.
    Always,
    Deny,
}

/// The user's reply to an approval or a question.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Reply {
    Decide {
        decision: Decision,
        /// Told to the agent with a refusal.
        #[serde(default)]
        message: String,
    },
    Answer {
        answers: BTreeMap<String, Vec<String>>,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Usage {
    /// Input tokens, cached ones included.
    pub input: u64,
    pub cached: u64,
    pub output: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ThreadStatus {
    #[default]
    Idle,
    /// Waits for the PC to take the message.
    Queued,
    Running,
    /// Running, and needs an answer from the user.
    Waiting,
}

impl ThreadStatus {
    pub fn active(self) -> bool {
        self != Self::Idle
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Waiting => "waiting",
        }
    }
}

/// How the last turn ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Outcome {
    Completed,
    Failed,
    Cancelled,
    /// The PC or its runner stopped in the middle.
    Interrupted,
}

impl Outcome {
    pub fn id(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Interrupted => "interrupted",
        }
    }
}

/// Where a thread works.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Workspace {
    /// Its own Git worktree and branch, not the project folder itself.
    pub worktree: bool,
    /// The branch a new worktree starts from; the project's current one when absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// The folder the agent works in, once the runner has prepared it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
}

/// A conversation the provider itself remembers.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    pub id: String,
    /// The last entry of the thread it knows. Later ones are told to it first.
    #[serde(default)]
    pub sequence: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Context {
    pub used: u64,
    pub window: u64,
}

/// A message that has not reached the agent yet.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Queued {
    pub id: String,
    pub content: String,
    pub settings: Settings,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<Attachment>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<Origin>,
    /// It starts a new conversation, which does not know what was said before.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fresh: bool,
}

/// What Dar keeps about a thread on a PC, and what pages show around the conversation.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadState {
    pub status: ThreadStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<Outcome>,
    pub settings: Settings,
    pub workspace: Workspace,
    pub context: Context,
    /// Already in the conversation; the runner has not confirmed them yet.
    pub sending: Vec<Queued>,
    /// Sent one by one, each after a turn ends well.
    pub queue: Vec<Queued>,
    /// The queue waits for the user, because the last turn did not end well.
    pub held: bool,
    pub sessions: BTreeMap<String, Session>,
    /// The thread this one is a side chat of.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub side_of: Option<SideOf>,
    /// The thread whose agent started this one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub child_of: Option<String>,
    /// The thread whose agent made this one for the user. It does not work for that thread.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub made_by: Option<String>,
    /// Messages of other agents, which hear how the turn with them ends.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub asked: Vec<Asked>,
    /// Pull requests and issues this thread is about.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<Link>,
    /// Other threads whose conversation the agent is told with the next message.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub merged: Vec<SideOf>,
    /// The agent is not told what was said up to this entry.
    #[serde(skip_serializing_if = "is_zero")]
    pub fresh_after: u32,
    /// It is settled once the turn ended well.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub settles: bool,
}

fn is_zero(n: &u32) -> bool {
    *n == 0
}

pub const MAX_LINKS: usize = 100;

/// A pull request or an issue on a Git host.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Link {
    pub kind: LinkKind,
    pub url: String,
    #[serde(default)]
    pub title: String,
    /// `open`, `closed` or `merged`, as it was when someone last looked; empty when unknown.
    #[serde(default)]
    pub state: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LinkKind {
    PullRequest,
    Issue,
}

impl Link {
    pub fn valid(&self) -> bool {
        self.url.starts_with("https://")
            && self.url.len() <= 500
            && !self
                .url
                .contains(|c: char| c.is_control() || c.is_whitespace())
            && self.title.len() <= 500
            && !self.title.chars().any(char::is_control)
            && ["", "open", "closed", "merged"].contains(&self.state.as_str())
    }

    /// "owner/name#7".
    pub fn short(&self) -> String {
        let path = self.url.splitn(4, '/').nth(3).unwrap_or_default();
        let parts: Vec<&str> = path.split('/').collect();
        match parts.as_slice() {
            [owner, name, _, number, ..] => format!("{owner}/{name}#{number}"),
            _ => self.url.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Asked {
    pub message_id: String,
    /// The thread that wrote it.
    pub thread_id: String,
}

/// A side chat knows what was said in another thread up to an entry.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SideOf {
    pub thread_id: String,
    pub sequence: u32,
}

/// Cuts text to a number of bytes at a character boundary, keeping the start.
pub fn head(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Cuts text to a number of bytes at a character boundary, keeping the end.
pub fn tail(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut start = text.len() - max;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_keep_their_wire_form() {
        let entry = Entry {
            id: "a".into(),
            turn_id: "t".into(),
            parent: None,
            sequence: 3,
            status: EntryStatus::Completed,
            body: Body::Command {
                command: "ls".into(),
                description: None,
                output: "x".into(),
                truncated: false,
                exit_code: Some(0),
                background: false,
            },
            created_at: 1.0,
            modified_at: 2.0,
        };
        let value = serde_json::to_value(&entry).unwrap();
        assert_eq!(value["body"]["kind"], "command");
        assert_eq!(value["body"]["exitCode"], 0);
        assert_eq!(value["turnId"], "t");
        assert_eq!(serde_json::from_value::<Entry>(value).unwrap(), entry);
    }

    #[test]
    fn pages_can_read_what_they_hear() {
        let events = [
            LiveEvent::Runner {
                runner: Box::new(Runner {
                    id: "a".into(),
                    name: "Desk".into(),
                    online: true,
                    created_at: 1_798_136_386_111.0,
                    seen_at: 1_798_136_386_111.5,
                    info: RunnerInfo {
                        protocol: PROTOCOL,
                        providers: vec![ProviderInfo {
                            models: vec![ModelInfo::default()],
                            ..ProviderInfo::default()
                        }],
                        ..RunnerInfo::default()
                    },
                }),
            },
            LiveEvent::State {
                thread_id: "a".into(),
                revision: 2,
                title: "T".into(),
                modified_at: 1.0,
                state: Box::default(),
            },
        ];
        for event in events {
            let text = serde_json::to_string(&event).unwrap();
            assert_eq!(serde_json::from_str::<LiveEvent>(&text).unwrap(), event);
        }
    }

    #[test]
    fn growing_text_travels_in_parts() {
        let entry = |text: &str| Entry {
            id: "a".into(),
            turn_id: "t".into(),
            parent: None,
            sequence: 1,
            status: EntryStatus::Running,
            body: Body::Text { text: text.into() },
            created_at: 1.0,
            modified_at: 1.0,
        };
        assert_eq!(entry("ab").appended(&entry("abcd")), Some("cd"));
        assert_eq!(entry("ab").appended(&entry("xbcd")), None);
        let mut page = entry("ab");
        assert!(page.append(2, "cd", 2.0));
        // The page loaded a version that already has the part.
        assert!(page.append(2, "cd", 2.0));
        assert!(page.append(3, "def", 3.0));
        assert_eq!(
            page,
            Entry {
                modified_at: 3.0,
                ..entry("abcdef")
            }
        );
        assert!(!page.append(9, "x", 4.0));
    }

    #[test]
    fn new_threads_work_freely_in_their_workspace_only() {
        assert_eq!(Settings::default().permission, Permission::Workspace);
        assert_eq!(
            serde_json::to_value(Permission::Workspace).unwrap(),
            "workspace"
        );
    }

    #[test]
    fn cuts_at_character_boundaries() {
        assert_eq!(head("aéb", 2), "a");
        assert_eq!(tail("aéb", 2), "b");
        assert_eq!(tail("abc", 5), "abc");
    }

    #[test]
    fn only_lower_case_uuids_are_ids() {
        assert!(is_id("0a1b2c3d-0000-4000-8000-000000000000"));
        assert!(!is_id("0A1b2c3d-0000-4000-8000-000000000000"));
        assert!(!is_id("../../etc/passwd"));
    }
}
