//! What an agent asks of Dar through the tools its runner gives it, and prompts that start by
//! themselves.

use serde::{Deserialize, Serialize};

use crate::Settings;

/// Who wrote a message, when it was not the user.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Origin {
    /// The agent of another thread, which hears how the turn ends.
    Agent {
        thread_id: String,
        title: String,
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
            Self::Agent { thread_id, title } => {
                format!(
                    "[From the agent of the thread \u{201c}{title}\u{201d} ({thread_id}). Your \
                     last message of this turn is sent back to it.]"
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

/// A request of the agent that works in a thread. It reaches only threads on the same PC, and
/// never gets more access than the thread itself has.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "method",
    content = "params",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Ask {
    /// Starts an agent in a new thread of the same project.
    Start {
        thread_id: String,
        message_id: String,
        #[serde(default)]
        title: Option<String>,
        content: String,
        /// The asking agent's own when this is empty.
        #[serde(default)]
        model: String,
        #[serde(default)]
        effort: Option<String>,
        #[serde(default)]
        plan: bool,
        /// In its own worktree, not where the asking thread works.
        #[serde(default)]
        worktree: bool,
    },
    Send {
        thread_id: String,
        message_id: String,
        content: String,
    },
    /// Tells the thread itself something its runner noticed.
    News {
        message_id: String,
        content: String,
        origin: Origin,
    },
    Threads {},
    Read {
        thread_id: String,
    },
    /// Ends the turn of a thread that this one started.
    Stop {
        thread_id: String,
    },
    Rename {
        title: String,
    },
    Schedules {},
    /// Without a model it uses the asking agent's own.
    AddSchedule {
        id: String,
        schedule: Schedule,
    },
    RemoveSchedule {
        id: String,
    },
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
