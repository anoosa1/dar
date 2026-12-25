//! What all threads of this PC share.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use dar_agent_protocol::{
    Ask, Attachment, Failure, FromRunner, MAX_ATTACHMENT_BYTES, Permission, is_id,
};
use serde_json::Value;
use tokio::io::AsyncWriteExt;
use tokio::sync::{mpsc, oneshot};

use crate::app::Apps;
use crate::git::Git;
use crate::outbox::Outbox;
use crate::preview::Previews;
use crate::providers::Providers;
use crate::state::{Account, Paths, Policy, Result, failure, private_folder};
use crate::terminal::Terminals;
use crate::thread::Threads;
use crate::tools::{Outputs, Tools};

/// How long Dar may take to answer an agent.
const ANSWER: Duration = Duration::from_secs(30);

pub struct Host {
    pub paths: Paths,
    pub account: Account,
    pub git: Git,
    pub outbox: Outbox,
    pub providers: Providers,
    pub threads: Threads,
    pub terminals: Terminals,
    pub previews: Previews,
    /// Made for the first download: it cannot be made on a system without certificates.
    http: OnceLock<reqwest::Client>,
    /// The present connection, for what is not worth keeping for the next one.
    pub link: Mutex<Option<mpsc::UnboundedSender<FromRunner>>>,
    pub tools: Tools,
    /// Results of turns that were asked for as data.
    pub outputs: Outputs,
    pub apps: Apps,
    /// Threads by the process of their agent.
    pub programs: Mutex<HashMap<u32, String>>,
    /// Held while the list of watched pull requests changes.
    pub watching: Mutex<()>,
    asks: Mutex<HashMap<u64, oneshot::Sender<Result<Value>>>>,
    asked: AtomicU64,
}

impl Host {
    pub fn new(paths: Paths, account: Account, git: Git, providers: Providers) -> Self {
        Self {
            tools: Tools {
                program: std::env::current_exe().unwrap_or_else(|_| "dar-runner".into()),
                socket: paths.state.join("tools").join("socket"),
            },
            outputs: Outputs::default(),
            apps: Apps::default(),
            programs: Mutex::default(),
            watching: Mutex::default(),
            asks: Mutex::default(),
            asked: AtomicU64::new(1),
            paths,
            account,
            git,
            providers,
            outbox: Outbox::new(),
            threads: Threads::default(),
            terminals: Terminals::default(),
            previews: Previews::default(),
            http: OnceLock::new(),
            link: Mutex::new(None),
        }
    }

    /// The owner's limits as they are now; an edit applies without a restart.
    pub fn policy(&self) -> Result<Policy> {
        self.paths.policy().map_err(|e| {
            failure(
                "denied",
                format!("The policy on this PC has a mistake: {e}"),
            )
        })
    }

    pub fn highest(&self) -> Permission {
        self.policy()
            .map_or(Permission::Supervised, |policy| policy.highest)
    }

    pub fn send(&self, message: FromRunner) {
        if let Some(link) = &*self.link.lock().expect("link") {
            let _ = link.send(message);
        }
    }

    /// Asks Dar something for the agent of a thread.
    pub async fn ask(&self, thread_id: &str, ask: Ask) -> Result<Value> {
        let thread_id = thread_id.to_owned();
        self.ask_dar(|id| FromRunner::Ask { id, thread_id, ask })
            .await
    }

    /// Sends what has an answer.
    pub async fn ask_dar(&self, message: impl FnOnce(u64) -> FromRunner) -> Result<Value> {
        let away = || failure("offline", "This PC is not connected to Dar at the moment.");
        let id = self.asked.fetch_add(1, Ordering::Relaxed);
        let (send, answer) = oneshot::channel();
        if self.link.lock().expect("link").is_none() {
            return Err(away());
        }
        self.asks.lock().expect("asks").insert(id, send);
        self.send(message(id));
        let answer = tokio::time::timeout(ANSWER, answer).await;
        self.asks.lock().expect("asks").remove(&id);
        match answer {
            Ok(Ok(answer)) => answer,
            _ => Err(away()),
        }
    }

    pub fn answered(&self, id: u64, result: Value, error: Option<Failure>) {
        if let Some(ask) = self.asks.lock().expect("asks").remove(&id) {
            let _ = ask.send(error.map_or(Ok(result), Err));
        }
    }

    /// The connection ended; its answers will not come.
    pub fn disconnected(&self) {
        *self.link.lock().expect("link") = None;
        self.asks.lock().expect("asks").clear();
        self.apps.tell_pc(self);
    }

    pub fn accepted(&self, thread_id: &str, message_id: &str) {
        self.send(FromRunner::Accepted {
            thread_id: thread_id.to_owned(),
            message_id: message_id.to_owned(),
        });
    }

    /// Sockets through which a sandboxed command could start one outside, or answer for the user.
    pub fn hidden_sockets(&self) -> Vec<PathBuf> {
        let uid = nix::unistd::getuid();
        [
            format!("/run/user/{uid}"),
            format!("/tmp/tmux-{uid}"),
            "/run/dbus".into(),
            "/run/docker.sock".into(),
            "/run/podman".into(),
            "/run/libvirt".into(),
            "/run/containerd".into(),
        ]
        .into_iter()
        .map(PathBuf::from)
        .chain([self.paths.account(), self.paths.state.join("app")])
        .filter(|p| p.exists())
        .collect()
    }

    /// The file of an attachment, downloaded once.
    pub async fn attachment(&self, thread_id: &str, attachment: &Attachment) -> Result<PathBuf> {
        let failed = |what: String| {
            failure(
                "attachmentFailed",
                format!("{} could not be downloaded: {what}", attachment.name),
            )
        };
        if !is_id(thread_id) || !attachment.valid() {
            return Err(failed("its name is not valid".into()));
        }
        let folder = self.paths.attachments(thread_id).join(&attachment.id);
        let path = folder.join(&attachment.name);
        if tokio::fs::metadata(&path)
            .await
            .is_ok_and(|m| m.len() == attachment.size)
        {
            return Ok(path);
        }
        private_folder(&folder).map_err(|e| failed(e.to_string()))?;
        let address = format!(
            "{}/api/v1/agent/runner/attachments/{thread_id}/{}",
            self.account.server, attachment.id
        );
        let http = match self.http.get() {
            Some(http) => http,
            None => {
                let http = reqwest::Client::builder().build();
                let http = http.map_err(|e| failed(e.to_string()))?;
                self.http.get_or_init(|| http)
            }
        };
        let mut answer = http
            .get(address)
            .bearer_auth(&self.account.token)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|e| failed(e.without_url().to_string()))?;
        let mut file = tokio::fs::File::create(&path)
            .await
            .map_err(|e| failed(e.to_string()))?;
        let mut size = 0;
        while let Some(chunk) = answer
            .chunk()
            .await
            .map_err(|e| failed(e.without_url().to_string()))?
        {
            size += chunk.len() as u64;
            if size > MAX_ATTACHMENT_BYTES {
                return Err(failed("it is too large".into()));
            }
            file.write_all(&chunk)
                .await
                .map_err(|e| failed(e.to_string()))?;
        }
        file.flush().await.map_err(|e| failed(e.to_string()))?;
        Ok(path)
    }
}
