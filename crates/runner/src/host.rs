//! What all threads of this PC share.

use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use dar_agent_protocol::{Attachment, FromRunner, MAX_ATTACHMENT_BYTES, Permission, is_id};
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc;

use crate::git::Git;
use crate::outbox::Outbox;
use crate::providers::Providers;
use crate::state::{Account, Paths, Policy, Result, failure, private_folder};
use crate::terminal::Terminals;
use crate::thread::Threads;

pub struct Host {
    pub paths: Paths,
    pub account: Account,
    pub git: Git,
    pub outbox: Outbox,
    pub providers: Providers,
    pub threads: Threads,
    pub terminals: Terminals,
    /// Made for the first download: it cannot be made on a system without certificates.
    http: OnceLock<reqwest::Client>,
    /// The present connection, for what is not worth keeping for the next one.
    pub link: Mutex<Option<mpsc::UnboundedSender<FromRunner>>>,
}

impl Host {
    pub fn new(paths: Paths, account: Account, git: Git, providers: Providers) -> Self {
        Self {
            paths,
            account,
            git,
            providers,
            outbox: Outbox::new(),
            threads: Threads::default(),
            terminals: Terminals::default(),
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

    pub fn accepted(&self, thread_id: &str, message_id: &str) {
        self.send(FromRunner::Accepted {
            thread_id: thread_id.to_owned(),
            message_id: message_id.to_owned(),
        });
    }

    /// Sockets through which a sandboxed command could start one outside.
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
        .chain([self.paths.account()])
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
