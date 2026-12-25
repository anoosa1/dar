//! What an agent asks of Dar through the tools its runner gives it, and prompts that start by
//! themselves.

use serde::{Deserialize, Serialize};

use crate::{Link, Permission, QueueChange, Settings};

/// Who wrote a message, when it was not the user.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Origin {
    /// The agent of another thread, which hears how the turn ends unless it is `quiet`.
    Agent {
        thread_id: String,
        title: String,
        #[serde(default)]
        quiet: bool,
    },
    /// How a turn ended that this thread's agent asked for.
    Result {
        thread_id: String,
        title: String,
    },
    Schedule {
        id: String,
        title: String,
    },
    /// Something happened to a pull request that this thread watches.
    PullRequest {
        url: String,
    },
}

impl Origin {
    /// Told to the agent before the message.
    pub fn heading(&self) -> String {
        match self {
            Self::Agent {
                thread_id,
                title,
                quiet,
            } => {
                let back = if *quiet {
                    ""
                } else {
                    " Your last message of this turn is sent back to it."
                };
                format!(
                    "[From the agent of the thread \u{201c}{title}\u{201d} ({thread_id}).{back}]"
                )
            }
            Self::Result { thread_id, title } => {
                format!("[The thread \u{201c}{title}\u{201d} ({thread_id}) has ended its turn.]")
            }
            Self::Schedule { title, .. } => {
                format!("[Started by the schedule \u{201c}{title}\u{201d}.]")
            }
            Self::PullRequest { url } => format!("[News about {url}, which you watch.]"),
        }
    }
}

/// Where a new thread works.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Spot {
    /// Where the asking thread works.
    #[default]
    Here,
    /// The project's folder.
    Project,
    /// A new worktree, from this branch or commit. Without one, from the asking thread's branch
    /// for its own agents and from the project's newest commit otherwise.
    Worktree {
        #[serde(default)]
        base: Option<String>,
    },
    /// A worktree of the project that is already there.
    Existing {
        path: String,
        #[serde(default)]
        branch: Option<String>,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct NewThread {
    pub thread_id: String,
    pub message_id: String,
    pub title: Option<String>,
    /// Without words the thread waits for the user.
    pub content: String,
    /// The asking agent's own when this is empty.
    pub model: String,
    pub effort: Option<String>,
    pub permission: Option<Permission>,
    pub plan: Option<bool>,
    pub spot: Spot,
    /// The asking thread's own when there is none.
    pub project_id: Option<String>,
    /// A thread for the user, not one that works for the asking agent.
    pub top: bool,
    /// The asking agent does not hear how the turn ends.
    pub quiet: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum How {
    /// Joins a turn that goes on, or starts one.
    #[default]
    Auto,
    /// Waits for the turn to end.
    Queue,
    Steer,
    /// Ends the turn and starts another.
    Restart,
}

/// Threads an agent asks for; every part narrows them.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Wanted {
    pub project_id: Option<String>,
    pub all_projects: bool,
    pub statuses: Vec<String>,
    pub title_contains: String,
    pub settled: Option<bool>,
    pub snoozed: Option<bool>,
    pub include_subagents: bool,
    pub cursor: u32,
    pub limit: u32,
}

/// A part of a conversation.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Reading {
    pub thread_id: String,
    /// Also commands, edits and tools, not only what was said.
    pub activity: bool,
    pub after: Option<i64>,
    pub before: Option<u32>,
    pub limit: u32,
    pub max_chars: u32,
    /// One entry, from this byte of its text on.
    pub item_id: Option<String>,
    pub text_offset: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Organize {
    Pin,
    Unpin,
    Snooze,
    Unsnooze,
    Settle,
    Unsettle,
    Archive,
    Unarchive,
    MarkUnread,
}

/// A request of the agent that works in a thread. It reaches only threads and projects on the
/// same PC, and never gets more access than the thread itself has.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "method",
    content = "params",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Ask {
    Start(NewThread),
    Send {
        thread_id: String,
        message_id: String,
        content: String,
        #[serde(default)]
        how: How,
        /// A new conversation, which does not know what was said before.
        #[serde(default)]
        fresh: bool,
    },
    /// Tells the thread itself something its runner noticed.
    News {
        message_id: String,
        content: String,
        origin: Origin,
    },
    Threads(Wanted),
    Read(Reading),
    /// How a thread is, and the last thing its agent said.
    Status {
        thread_id: String,
    },
    /// Tells the asking agent how the turn that goes on ends.
    Hear {
        thread_id: String,
    },
    /// Ends the turn of a thread, and of those that work for it.
    Stop {
        thread_id: String,
    },
    Rename {
        /// The asking thread when there is none.
        #[serde(default)]
        thread_id: Option<String>,
        title: String,
    },
    Organize {
        thread_id: String,
        action: Organize,
        #[serde(default)]
        until: Option<f64>,
    },
    /// Without a model it only answers how the thread is set.
    Configure {
        thread_id: String,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        effort: Option<String>,
    },
    Search {
        query: String,
        #[serde(default)]
        project_id: Option<String>,
        #[serde(default)]
        limit: u32,
    },
    /// Without a change it only answers what waits.
    Queue {
        thread_id: String,
        #[serde(default)]
        change: Option<QueueChange>,
    },
    /// Questions that wait for the user. Secret ones and approvals are only for the user.
    Questions {
        thread_id: String,
    },
    /// Copies a conversation into a new thread.
    Fork {
        thread_id: String,
        new_id: String,
        #[serde(default)]
        sequence: Option<u32>,
        #[serde(default)]
        title: Option<String>,
    },
    /// Tells another thread's agent, with its next message, what was said here.
    Merge {
        thread_id: String,
        target_id: String,
        #[serde(default)]
        sequence: Option<u32>,
    },
    Projects {},
    /// Adds a project for a folder, or gives one another name.
    PutProject {
        id: String,
        name: String,
        #[serde(default)]
        folder: Option<String>,
    },
    RemoveProject {
        id: String,
        /// Also when it has threads, which go with it.
        #[serde(default)]
        force: bool,
    },
    /// Of one project, or of all on this PC.
    Schedules {
        #[serde(default)]
        project_id: Option<String>,
    },
    /// Adds or changes one. Without a model it uses the asking agent's own.
    AddSchedule {
        id: String,
        #[serde(default)]
        project_id: Option<String>,
        schedule: Schedule,
    },
    RemoveSchedule {
        id: String,
    },
    RunSchedule {
        id: String,
    },
    /// Links pull requests and issues to a thread, or says how they are now.
    Link {
        thread_id: String,
        links: Vec<Link>,
    },
    Unlink {
        thread_id: String,
        urls: Vec<String>,
    },
}

impl Ask {
    /// Whether the answer says what happened in a thread up to now.
    pub fn looks(&self) -> bool {
        matches!(
            self,
            Self::Read(_)
                | Self::Status { .. }
                | Self::Questions { .. }
                | Self::Fork { .. }
                | Self::Merge { .. }
        )
    }

    /// The thread it is mostly about, when that is not the asking one.
    pub fn about(&self) -> Option<&str> {
        match self {
            Self::Send { thread_id, .. }
            | Self::Status { thread_id }
            | Self::Hear { thread_id }
            | Self::Organize { thread_id, .. }
            | Self::Configure { thread_id, .. }
            | Self::Queue { thread_id, .. }
            | Self::Questions { thread_id }
            | Self::Fork { thread_id, .. }
            | Self::Link { thread_id, .. }
            | Self::Unlink { thread_id, .. } => Some(thread_id),
            Self::Merge { target_id, .. } => Some(target_id),
            Self::Read(reading) => Some(&reading.thread_id),
            Self::Rename { thread_id, .. } => thread_id.as_deref(),
            _ => None,
        }
    }
}

/// When a schedule starts.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum When {
    /// Only when the user starts it.
    #[default]
    Never,
    Once {
        at: f64,
    },
    Every {
        minutes: u32,
    },
    /// At a time of the day, on some days of the week (0 is Monday) or on all when none is given.
    Daily {
        minute: u16,
        #[serde(default)]
        days: Vec<u8>,
    },
}

/// A prompt that starts by itself.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Schedule {
    pub title: String,
    pub prompt: String,
    pub settings: Settings,
    pub when: When,
    /// The time zone of `Daily`, such as `Europe/Berlin`.
    pub zone: String,
    pub enabled: bool,
    /// Every run goes on in this thread; otherwise each starts a new one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    /// New threads get their own worktree.
    pub worktree: bool,
    /// The thread of the last run, and when that was.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_thread: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_at: Option<f64>,
}

pub const MAX_SCHEDULES: usize = 50;
pub const MIN_MINUTES: u32 = 5;

impl Schedule {
    pub fn valid(&self) -> bool {
        let when = match &self.when {
            When::Never => true,
            When::Once { at } => at.is_finite() && *at > 0.0,
            When::Every { minutes } => (MIN_MINUTES..=60 * 24 * 60).contains(minutes),
            When::Daily { minute, days } => {
                *minute < 24 * 60 && days.len() <= 7 && days.iter().all(|d| *d < 7)
            }
        };
        when && (1..=200).contains(&self.title.trim().len())
            && !self.title.chars().any(char::is_control)
            && (1..=20_000).contains(&self.prompt.trim().len())
            && !self.prompt.contains('\0')
            && self.settings.valid()
            && self.zone.len() <= 100
            && self.thread_id.as_deref().is_none_or(crate::is_id)
            && self.last_thread.as_deref().is_none_or(crate::is_id)
    }
}

/// A schedule as pages and agents see it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleItem {
    pub id: String,
    pub project_id: String,
    /// When it starts next.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_at: Option<f64>,
    #[serde(flatten)]
    pub schedule: Schedule,
}
