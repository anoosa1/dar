//! What a program of the user on the PC, such as the app `aagent`, and the runner tell each
//! other: lines of JSON on a private socket. The runner passes on to Dar what is about threads;
//! such a program sees only those of its PC.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    Failure, LiveEvent, Outcome, QueueChange, Reply, Request, RunnerInfo, SendRequest, Settings,
    ThreadStatus, Workspace,
};

/// The socket, in the runner's state folder.
pub const APP_SOCKET: &str = "app/socket";

/// One line from the program. Each has one answer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppCall {
    pub id: u64,
    #[serde(flatten)]
    pub to: AppTo,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "to", content = "request", rename_all = "camelCase")]
pub enum AppTo {
    Dar(AppRequest),
    /// About files and Git here, which Dar has no part in.
    Pc(Request),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "method",
    content = "params",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum AppRequest {
    /// Answered with `AppThreads`.
    Threads {},
    /// From now on the entries of this thread are told too.
    Watch {
        thread_id: Option<String>,
    },
    /// The last ones before a sequence, with the thread's state.
    Entries {
        thread_id: String,
        #[serde(default)]
        before: Option<u32>,
    },
    /// In the project of this folder, which is made if there is none.
    NewThread {
        id: String,
        folder: String,
    },
    Send {
        thread_id: String,
        #[serde(flatten)]
        request: Box<SendRequest>,
    },
    Queue {
        thread_id: String,
        change: QueueChange,
    },
    Configure {
        thread_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        settings: Option<Settings>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace: Option<Workspace>,
    },
    Rename {
        thread_id: String,
        title: String,
    },
    Reply {
        thread_id: String,
        entry_id: String,
        reply: Reply,
    },
    Stop {
        thread_id: String,
    },
}

/// One line from the runner.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum AppEvent {
    /// First, and when something about it changes. After a lost connection to Dar the program
    /// loads everything again.
    Pc {
        /// The runner is connected to Dar.
        online: bool,
        /// The address of that Dar.
        server: String,
        info: Box<RunnerInfo>,
    },
    Answer {
        id: u64,
        #[serde(default)]
        result: Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<Failure>,
    },
    Live {
        event: Box<LiveEvent>,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AppThreads {
    pub projects: Vec<AppProject>,
    /// The newest first.
    pub threads: Vec<AppThread>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AppProject {
    pub id: String,
    pub name: String,
    pub folder: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AppThread {
    pub id: String,
    pub project_id: String,
    pub title: String,
    pub revision: u32,
    pub modified_at: f64,
    pub status: ThreadStatus,
    pub outcome: Option<Outcome>,
    pub side_of: Option<String>,
    pub child_of: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Queued;

    #[test]
    fn calls_keep_their_wire_form() {
        let calls = [
            (
                AppTo::Dar(AppRequest::Threads {}),
                r#"{"id":7,"to":"dar","request":{"method":"threads","params":{}}}"#,
            ),
            (
                AppTo::Pc(Request::Folders { path: "/".into() }),
                r#"{"id":7,"to":"pc","request":{"method":"folders","params":{"path":"/"}}}"#,
            ),
        ];
        for (to, line) in calls {
            let call = AppCall { id: 7, to };
            assert_eq!(serde_json::to_string(&call).unwrap(), line);
            assert_eq!(serde_json::from_str::<AppCall>(line).unwrap(), call);
        }
        let send = AppRequest::Send {
            thread_id: "t".into(),
            request: Box::new(SendRequest {
                message: Queued {
                    id: "m".into(),
                    content: "Hello".into(),
                    settings: Settings::default(),
                    attachments: Vec::new(),
                    origin: None,
                    fresh: false,
                },
                queue: true,
                replaces: None,
            }),
        };
        let value = serde_json::to_value(&send).unwrap();
        assert_eq!(value["params"]["threadId"], "t");
        assert_eq!(value["params"]["content"], "Hello");
        assert_eq!(serde_json::from_value::<AppRequest>(value).unwrap(), send);
    }
}
