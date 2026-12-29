//! Chat for Dar's app on a PC: the same addresses as the page, signed in with an app password
//! that has the Chat permission. Accounts are linked, and voice is used, only in Dar itself.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::ws::WebSocket;
use axum::http::{HeaderMap, Method, header};
use axum::response::Response;
use base64::Engine;
use serde_json::{Value, json};
use tokio::sync::watch;

use super::live::LiveSocket;
use super::runtime::ChatRuntime;
use super::{CHAT_READ_OPERATIONS, value_to_string};
use crate::auth;
use crate::error::{AppError, Result};
use crate::http::Runtime;

/// Changes that follow each other this closely are told as one.
const TOGETHER: Duration = Duration::from_millis(150);

/// Counts what may have changed Chat's rows, for the apps that want to hear of it.
#[derive(Clone)]
pub(crate) struct Moved(Arc<watch::Sender<u64>>);

impl Default for Moved {
    fn default() -> Self {
        Self(Arc::new(watch::channel(0).0))
    }
}

impl Moved {
    /// A database operation was done. The bridge's keys change all the time, and are no news.
    pub fn after(&self, operation: &str) {
        if !CHAT_READ_OPERATIONS.contains(&operation) && !operation.starts_with("kv") {
            self.0.send_modify(|n| *n += 1);
        }
    }
}

/// Whose app password a request has, and whether it may write.
pub(crate) struct Access {
    pub session_id: String,
    pub user_id: String,
    pub may_write: bool,
}

/// Reads the app password of a request. A browser never sends one, so whatever comes from one is
/// refused.
pub(crate) async fn app_access(
    runtime: &Runtime,
    headers: &HeaderMap,
    write: bool,
) -> Result<Access> {
    if headers.contains_key(header::ORIGIN) || headers.contains_key(header::COOKIE) {
        return Err(AppError::new("forbidden", 403));
    }
    let unknown = || AppError::new("unauthenticated", 401);
    let sent = headers.get(header::AUTHORIZATION);
    let sent = sent.and_then(|v| v.to_str().ok()).unwrap_or_default();
    let encoded = sent
        .strip_prefix("Basic ")
        .filter(|s| s.len() <= 2048)
        .ok_or_else(unknown)?;
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|_| unknown())?;
    let (name, secret) = std::str::from_utf8(&decoded)
        .ok()
        .and_then(|s| s.split_once(':'))
        .filter(|(name, secret)| !name.is_empty() && auth::is_token(secret))
        .ok_or_else(unknown)?;
    let digest = auth::digest_token(secret);
    let sign_in = |write: bool| {
        let args = json!([name, digest, "chat", write]);
        runtime.db.read("service_pim_authenticate", args)
    };
    let (session, may_write) = match sign_in(true).await {
        Ok(session) => (session, true),
        Err(e) if e.code == "forbidden" && !write => (sign_in(false).await?, false),
        Err(e) if e.code == "forbidden" => {
            return Err(AppError::with(
                "forbidden",
                403,
                "This app password may only read chats.",
            ));
        }
        Err(e) => return Err(e),
    };
    let session_id = value_to_string(session.get("sessionId"));
    let who = runtime.chat.call(&session_id, "access", json!({})).await?;
    Ok(Access {
        user_id: value_to_string(who.get("userId")),
        session_id,
        may_write,
    })
}

pub(crate) async fn handle_app(
    runtime: &Runtime,
    method: &Method,
    path: &str,
    query: &HashMap<String, String>,
    headers: &HeaderMap,
    body: Body,
) -> Result<Response> {
    let place = path.strip_prefix("/api/v1/chat").unwrap_or(path);
    if ["/accounts", "/voice", "/push"]
        .iter()
        .any(|p| place.starts_with(p))
    {
        return Err(AppError::not_found());
    }
    let write = !matches!(*method, Method::GET | Method::HEAD);
    let access = app_access(runtime, headers, write).await?;
    let (session, chat) = (&access.session_id, &runtime.chat);
    super::handle_http(runtime, method, path, query, headers, session, chat, body).await
}

impl ChatRuntime {
    /// Serves the live connection of an app: what a page hears, and also when something changed
    /// (`changed`) and new messages worth a notification (`news`).
    pub(crate) fn attach_app(&self, access: &Access, socket: WebSocket) -> LiveSocket {
        let live = self.attach(
            &access.user_id,
            &access.session_id,
            Some(access.may_write),
            socket,
        );
        let mut moved = self.inner().moved.0.subscribe();
        let (inner, app) = (self.inner().clone(), live.clone());
        let session_id = access.session_id.clone();
        tokio::spawn(async move {
            let mut told = Value::Null;
            while app.is_open() {
                let now = inner.call(&session_id, "changes", json!({})).await;
                if let Ok(now) = now
                    && now["revision"] != told
                {
                    told = now["revision"].clone();
                    app.send_text(&json!({ "type": "changed", "revision": told }));
                }
                // The end of the connection is noticed within a minute.
                let next = tokio::time::timeout(Duration::from_secs(60), moved.changed());
                if let Ok(Err(_)) = next.await {
                    return;
                }
                tokio::time::sleep(TOGETHER).await;
                moved.mark_unchanged();
            }
        });
        live
    }
}
