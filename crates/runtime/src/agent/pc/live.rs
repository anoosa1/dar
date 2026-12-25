//! `WS /api/v1/agent/live`: what happens in the signed-in user's PC threads.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{Message as Frame, WebSocket};
use dar_agent_protocol::{LiveEvent, LiveRequest, is_id};
use tokio::sync::mpsc;
use tokio::time::Instant;

use crate::http::Runtime;

use super::{Hub, PAGE_EVENTS, Page};

const PING: Duration = Duration::from_secs(25);
const SILENCE: Duration = Duration::from_secs(80);

impl Hub {
    pub(super) fn watch(&self, serial: u64, thread: Option<String>) {
        self.leave_preview(serial);
        let mut pages = self.0.pages.lock().expect("pages");
        if let Some(page) = pages.get_mut(&serial) {
            page.watching = thread.clone().filter(|t| is_id(t));
            if let Some(thread_id) = page.watching.clone() {
                page.say(&LiveEvent::Watching { thread_id });
            }
        }
    }
}

pub async fn live_socket(
    hub: Hub,
    (owner_id, session_id): (String, String),
    mut socket: WebSocket,
    runtime: Arc<Runtime>,
    secret: Option<String>,
) {
    let (out, mut events) = mpsc::channel(PAGE_EVENTS);
    let serial = hub.serial();
    hub.0.pages.lock().expect("pages").insert(
        serial,
        Page {
            owner_id,
            session_id,
            runner_id: None,
            watching: None,
            preview: false,
            out,
        },
    );
    let stop = hub.0.stop.clone();
    let mut ping = tokio::time::interval(PING);
    let mut heard = Instant::now();
    loop {
        tokio::select! {
            event = events.recv() => {
                // None: the page fell behind and was let go.
                let Some(event) = event else { break };
                if socket.send(Frame::Text((*event).into())).await.is_err() {
                    break;
                }
            }
            frame = socket.recv() => {
                heard = Instant::now();
                match frame {
                    Some(Ok(Frame::Text(text))) => match serde_json::from_str(&text) {
                        Ok(LiveRequest::Watch { thread_id }) => hub.watch(serial, thread_id),
                        Ok(LiveRequest::Preview { act }) => hub.preview(serial, act),
                        Err(_) => break,
                    },
                    Some(Ok(Frame::Close(_)) | Err(_)) | None => break,
                    Some(Ok(_)) => {}
                }
            }
            _ = ping.tick() => {
                // A page of an ended session hears nothing more.
                if heard.elapsed() > SILENCE
                    || matches!(runtime.authenticate(secret.as_deref()).await, Ok(None))
                    || socket.send(Frame::Ping(Default::default())).await.is_err()
                {
                    break;
                }
            }
            _ = stop.cancelled() => break,
        }
    }
    hub.leave_preview(serial);
    hub.0.pages.lock().expect("pages").remove(&serial);
    let _ = socket.send(Frame::Close(None)).await;
}
