//! `WS /api/v1/agent/runner`: the connection of a PC's runner.

use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::ws::{CloseFrame, Message as Frame, WebSocket};
use dar_agent_protocol::{FromRunner, LiveEvent, Message, PROTOCOL, RunnerInfo, ToRunner};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::time::Instant;

use super::feed::Work;
use super::{CancelToken, Change, Connection, Hub, typed};
use crate::auth;
use crate::error::{AppError, Result};

const HELLO: Duration = Duration::from_secs(15);
const PING: Duration = Duration::from_secs(20);
const SILENCE: Duration = Duration::from_secs(65);
/// How often the PC's access is checked again.
const CHECK: Duration = Duration::from_secs(60);
pub const MAX_FRAME: usize = 8 * 1024 * 1024;

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunnerAccess {
    pub runner_id: String,
    pub owner_id: String,
}

#[derive(Deserialize)]
struct Welcome {
    runner: Value,
    threads: Vec<Change>,
    deliver: Vec<Message>,
    stop: Vec<String>,
}

impl Hub {
    /// Whose PC a token belongs to.
    pub async fn runner_access(&self, token: &str) -> Result<RunnerAccess> {
        if !auth::is_token(token) {
            return Err(AppError::new("unauthenticated", 401));
        }
        let document = json!({ "digest": auth::digest_token(token) });
        typed(self.runner_call("connect", document).await?)
    }

    /// The account whose thread this is, when the runner works on it.
    pub(super) async fn runner_thread(&self, runner_id: &str, thread_id: &str) -> Result<Change> {
        let document = json!({ "runnerId": runner_id, "threadId": thread_id });
        typed(self.runner_call("thread", document).await?)
    }

    pub(super) fn register(
        &self,
        access: &RunnerAccess,
    ) -> (Arc<Connection>, mpsc::UnboundedReceiver<ToRunner>) {
        let (out, outgoing) = mpsc::unbounded_channel();
        let connection = Arc::new(Connection {
            serial: self.serial(),
            runner_id: access.runner_id.clone(),
            owner_id: access.owner_id.clone(),
            out,
            next: AtomicU64::new(1),
            waiting: Mutex::default(),
            apps: Mutex::default(),
            end: CancelToken::new(),
        });
        let old = self
            .0
            .runners
            .lock()
            .expect("runners")
            .insert(access.runner_id.clone(), connection.clone());
        if let Some(old) = old {
            old.end.cancel();
        }
        (connection, outgoing)
    }

    /// Forgets a connection that ended; false when a newer one took its place.
    fn unregister(&self, connection: &Connection) -> bool {
        connection.end.cancel();
        connection.waiting.lock().expect("waiting").clear();
        self.apps_left(connection);
        let mut runners = self.0.runners.lock().expect("runners");
        let current = runners
            .get(&connection.runner_id)
            .is_some_and(|c| c.serial == connection.serial);
        if current {
            runners.remove(&connection.runner_id);
        }
        current
    }

    async fn update_runner(&self, connection: &Connection, info: Option<RunnerInfo>) {
        let document = json!({ "runnerId": connection.runner_id, "info": info });
        // Not found: the PC was removed.
        if let Ok(value) = self.runner_call("info", document).await {
            self.tell_runner(&connection.owner_id, value);
        }
    }

    pub(super) fn tell_runner(&self, owner_id: &str, value: Value) {
        if let Ok(runner) = self.seen(value) {
            let runner = Box::new(runner);
            self.tell(owner_id, None, &LiveEvent::Runner { runner });
        }
    }

    async fn welcome(
        &self,
        connection: &Connection,
        info: RunnerInfo,
        active: Vec<String>,
    ) -> Result<()> {
        // What the last connection reported comes before what this one says.
        for thread_id in self.feeds_of(&connection.runner_id) {
            if !self.flush(&thread_id).await {
                return Err(AppError::new("databaseUnavailable", 503));
            }
        }
        let document = json!({ "runnerId": connection.runner_id, "info": info, "active": active });
        let welcome: Welcome = typed(self.runner_call("hello", document).await?)?;
        self.tell_runner(&connection.owner_id, welcome.runner);
        for change in &welcome.threads {
            self.announce(change, &|_| true);
        }
        for thread_id in welcome.stop {
            connection.send(ToRunner::Stop { thread_id });
        }
        for message in welcome.deliver {
            connection.send(ToRunner::Send {
                message: Box::new(message),
            });
        }
        Ok(())
    }

    /// Handles one message; false ends the connection.
    async fn hear(&self, connection: &Arc<Connection>, text: &str) -> bool {
        let Ok(message) = serde_json::from_str::<FromRunner>(text) else {
            return false;
        };
        let feed = |thread_id: &str, work: Work| {
            self.feed(&connection.runner_id, &connection.owner_id, thread_id, work);
        };
        match message {
            FromRunner::Hello { .. } => return false,
            FromRunner::Info { info } => self.update_runner(connection, Some(info)).await,
            FromRunner::Accepted {
                thread_id,
                message_id,
            } => feed(&thread_id, Work::Accepted(message_id)),
            FromRunner::Updates { updates } => {
                for update in updates {
                    let thread_id = update.thread_id.clone();
                    feed(&thread_id, Work::Update(update));
                }
            }
            FromRunner::Ask { id, thread_id, ask } => self.asked(connection, id, thread_id, ask),
            FromRunner::App { id, app, request } => self.app_asked(connection, id, app, request),
            FromRunner::AppLeft { app } => self.app_left(connection, app),
            FromRunner::Preview { thread_id, event } => {
                self.previewed(connection, thread_id, event);
            }
            FromRunner::Response { id, result, error } => {
                let waiting = connection.waiting.lock().expect("waiting").remove(&id);
                if let Some(answer) = waiting {
                    let _ = answer.send(match error {
                        None => Ok(result),
                        Some(e) => Err(failure(&e.code, &e.message)),
                    });
                }
            }
        }
        true
    }
}

fn failure(code: &str, message: &str) -> AppError {
    let status = match code {
        "invalidInput" => 400,
        "denied" => 403,
        "notFound" => 404,
        _ => 409,
    };
    let message: String = message.chars().take(4000).collect();
    AppError::with(code, status, &message)
}

async fn close(socket: &mut WebSocket, code: u16, reason: &'static str) {
    let frame = CloseFrame {
        code,
        reason: reason.into(),
    };
    let _ = socket.send(Frame::Close(Some(frame))).await;
}

pub async fn runner_socket(hub: Hub, access: RunnerAccess, token: String, mut socket: WebSocket) {
    let hello = tokio::time::timeout(HELLO, async {
        while let Some(Ok(frame)) = socket.recv().await {
            if let Frame::Text(text) = frame {
                return serde_json::from_str::<FromRunner>(&text).ok();
            }
        }
        None
    });
    let Ok(Some(FromRunner::Hello { info, active })) = hello.await else {
        return;
    };
    if info.protocol != PROTOCOL {
        close(&mut socket, 4001, "protocol").await;
        return;
    }
    let (connection, mut outgoing) = hub.register(&access);
    if hub.welcome(&connection, info, active).await.is_ok() {
        serve(&hub, &connection, &token, &mut outgoing, &mut socket).await;
    }
    let last = hub.unregister(&connection);
    if last {
        hub.update_runner(&connection, None).await;
    }
    let _ = socket.send(Frame::Close(None)).await;
}

async fn serve(
    hub: &Hub,
    connection: &Arc<Connection>,
    token: &str,
    outgoing: &mut mpsc::UnboundedReceiver<ToRunner>,
    socket: &mut WebSocket,
) {
    let end = connection.end.clone();
    let stop = hub.0.stop.clone();
    let mut ping = tokio::time::interval(PING);
    let mut check = tokio::time::interval_at(Instant::now() + CHECK, CHECK);
    let mut heard = Instant::now();
    loop {
        tokio::select! {
            message = outgoing.recv() => {
                let Some(message) = message else { return };
                let text = serde_json::to_string(&message).expect("message");
                if socket.send(Frame::Text(text.into())).await.is_err() {
                    return;
                }
            }
            frame = socket.recv() => {
                heard = Instant::now();
                match frame {
                    Some(Ok(Frame::Text(text))) => {
                        if !hub.hear(connection, &text).await {
                            return;
                        }
                    }
                    Some(Ok(Frame::Close(_)) | Err(_)) | None => return,
                    Some(Ok(_)) => {}
                }
            }
            _ = ping.tick() => {
                if heard.elapsed() > SILENCE
                    || socket.send(Frame::Ping(Default::default())).await.is_err()
                {
                    return;
                }
            }
            _ = check.tick() => {
                // Removed, paired again, or the account was switched off.
                if let Err(e) = hub.runner_access(token).await
                    && e.status < 500
                {
                    close(socket, 4002, "removed").await;
                    return;
                }
            }
            _ = end.cancelled() => {
                close(socket, 4000, "ended").await;
                return;
            }
            _ = stop.cancelled() => return,
        }
    }
}
