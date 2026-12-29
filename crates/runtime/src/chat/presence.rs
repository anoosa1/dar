//! What happens in Chat right now: which pages are open, who is online or typing, and which new
//! messages reach the user as notifications. Kept in memory only. The account is shown online,
//! and as typing, only while a page is in front of the user and they allow it.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Map, Value, json};

use super::live::{LiveHandler, LiveSocket, spawn_live_socket};
use super::runtime::{ChatInner, ChatRuntime};
use super::{json_i64, value_to_string};
use crate::error::Result;
use crate::push::KEEP;
use axum::extract::ws::WebSocket;

/// Closing a page and opening the next one does not count as going away.
const AWAY: Duration = Duration::from_secs(10);
const ASK: Duration = Duration::from_secs(30);

/// A chat a page has open, which it may read.
#[derive(Clone, PartialEq)]
struct Open {
    thread_id: String,
    account_id: String,
    chat: String,
}

struct Page {
    socket: LiveSocket,
    user_id: String,
    session_id: String,
    /// It belongs to an app, and whether that may write.
    app: Option<bool>,
    /// In front of the user, as opposed to in another tab or behind a window.
    active: bool,
    open: Option<Open>,
    /// What the user lets others see.
    shows_online: bool,
    shows_typing: bool,
}

#[derive(Default)]
struct State {
    pages: HashMap<u64, Page>,
    owners: HashMap<String, String>,
    /// Accounts that were last said to be online.
    online: HashSet<String>,
    /// By account, then chat: `state` and `lastSeen`.
    people: HashMap<String, Map<String, Value>>,
    /// Who types, as chat and sender.
    typing: HashSet<(String, String)>,
}

#[derive(Default)]
pub(super) struct Presence {
    state: Mutex<State>,
    /// One user's changes reach the bridge in order.
    settling: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
}

impl Presence {
    pub(super) fn tell(&self, user_id: &str, value: &Value) {
        let state = self.state.lock().expect("presence");
        for page in state.pages.values().filter(|p| p.user_id == user_id) {
            page.socket.send_text(value);
        }
    }

    fn tell_apps(&self, user_id: &str, value: &Value) {
        let state = self.state.lock().expect("presence");
        let apps = state.pages.values().filter(|p| p.app.is_some());
        for app in apps.filter(|p| p.user_id == user_id) {
            app.socket.send_text(value);
        }
    }

    /// Whether a page or an app is in front of the user.
    pub(super) fn is_looking(&self, user_id: &str) -> bool {
        let state = self.state.lock().expect("presence");
        let mut pages = state.pages.values();
        pages.any(|p| p.user_id == user_id && p.active)
    }

    fn looking_at(&self, user_id: &str, thread_id: &str) -> bool {
        let state = self.state.lock().expect("presence");
        state.pages.values().any(|p| {
            let open = p.open.as_ref().is_some_and(|o| o.thread_id == thread_id);
            p.user_id == user_id && p.active && open
        })
    }
}

fn person(state: &str, last_seen: i64) -> Value {
    json!({ "state": state, "lastSeen": last_seen })
}

struct PageHandler {
    inner: Arc<ChatInner>,
}

impl LiveHandler for PageHandler {
    fn on_text(&self, socket_id: u64, value: Map<String, Value>) {
        let inner = self.inner.clone();
        match value.get("type").and_then(Value::as_str) {
            Some("here") => {
                let active = value.get("active") == Some(&Value::Bool(true));
                let thread_id = value_to_string(value.get("threadId"));
                let user_id = {
                    let mut state = inner.presence.state.lock().expect("presence");
                    let Some(page) = state.pages.get_mut(&socket_id) else {
                        return;
                    };
                    page.active = active;
                    if page.open.as_ref().is_some_and(|o| o.thread_id != thread_id) {
                        page.open = None;
                    }
                    page.user_id.clone()
                };
                tokio::spawn(async move {
                    if active {
                        inner.arrived(socket_id, &thread_id).await;
                    } else {
                        tokio::time::sleep(AWAY).await;
                        inner.settle(&user_id).await;
                    }
                });
            }
            Some("typing") => {
                let open = {
                    let state = inner.presence.state.lock().expect("presence");
                    let page = state.pages.get(&socket_id);
                    page.filter(|p| p.shows_typing).and_then(|p| p.open.clone())
                };
                let thread_id = value_to_string(value.get("threadId"));
                let Some(open) = open.filter(|o| o.thread_id == thread_id) else {
                    return;
                };
                let flag = |key: &str| value.get(key) == Some(&Value::Bool(true));
                let params = json!({ "account": open.account_id, "chat": open.chat, "on": flag("on"), "voice": flag("voice") });
                tokio::spawn(async move {
                    let _ = inner.bridge.call("typing", params, ASK).await;
                });
            }
            _ => {}
        }
    }

    fn on_binary(&self, _socket_id: u64, _data: &[u8]) {}

    fn on_close(&self, socket_id: u64) {
        let page = {
            let mut state = self.inner.presence.state.lock().expect("presence");
            state.pages.remove(&socket_id)
        };
        if let Some(page) = page.filter(|p| p.active) {
            let inner = self.inner.clone();
            tokio::spawn(async move {
                tokio::time::sleep(AWAY).await;
                inner.settle(&page.user_id).await;
            });
        }
    }
}

impl ChatRuntime {
    /// Serves the live connection of one page: who is online or typing, both ways.
    pub fn attach_page(&self, user_id: &str, session_id: &str, socket: WebSocket) -> LiveSocket {
        self.attach(user_id, session_id, None, socket)
    }

    pub(super) fn attach(
        &self,
        user_id: &str,
        session_id: &str,
        app: Option<bool>,
        socket: WebSocket,
    ) -> LiveSocket {
        let inner = self.inner().clone();
        let handler = Arc::new(PageHandler {
            inner: inner.clone(),
        });
        let (live, start) = spawn_live_socket(socket, handler);
        let mut state = inner.presence.state.lock().expect("presence");
        state.pages.insert(
            live.id(),
            Page {
                socket: live.clone(),
                user_id: user_id.to_owned(),
                session_id: session_id.to_owned(),
                app,
                active: false,
                open: None,
                shows_online: false,
                shows_typing: false,
            },
        );
        let mut people = Map::new();
        for (account, chats) in &state.people {
            if state.owners.get(account).is_some_and(|o| o == user_id) {
                people.extend(
                    chats
                        .iter()
                        .map(|(chat, p)| (format!("{account}/{chat}"), p.clone())),
                );
            }
        }
        live.send_text(&json!({ "type": "presence", "people": people }));
        for ring in inner.rings.of(user_id) {
            live.send_text(&ring);
        }
        let _ = start.send(());
        live
    }

    /// `GET`, `POST` and `DELETE /push`: whether this browser hears about new messages.
    pub(crate) async fn devices(
        &self,
        method: &axum::http::Method,
        session_id: &str,
        body: Value,
    ) -> Result<Value> {
        let user_id = value_to_string(
            self.call(session_id, "access", json!({}))
                .await?
                .get("userId"),
        );
        let push = &self.inner().push;
        push.answer(method, "chat", &user_id, session_id, body)
    }
}

impl ChatInner {
    /// A page came to the front, with a chat or without one.
    async fn arrived(self: &Arc<Self>, socket_id: u64, thread_id: &str) {
        let (user_id, session_id, known) = {
            let state = self.presence.state.lock().expect("presence");
            let Some(page) = state.pages.get(&socket_id) else {
                return;
            };
            (
                page.user_id.clone(),
                page.session_id.clone(),
                page.open.clone(),
            )
        };
        let Ok(saved) = self.call(&session_id, "access", json!({})).await else {
            return;
        };
        let mut open = known;
        if !thread_id.is_empty() && open.is_none() {
            let target = json!({ "threadId": thread_id });
            if let Ok(target) = self.call(&session_id, "chatTarget", target).await {
                open = Some(Open {
                    thread_id: thread_id.to_owned(),
                    account_id: value_to_string(target.get("accountId")),
                    chat: value_to_string(target.get("chat")),
                });
            }
        }
        {
            let mut state = self.presence.state.lock().expect("presence");
            let Some(page) = state.pages.get_mut(&socket_id) else {
                return;
            };
            // An app that may only read stays unseen.
            let seen = page.app != Some(false);
            page.shows_online = seen && saved["showOnline"] == json!(true);
            page.shows_typing = seen && saved["showTyping"] == json!(true);
            page.open = open.clone();
        }
        self.settle(&user_id).await;
        if let Some(open) = open {
            self.watch(&open).await;
        }
    }

    async fn watch(&self, open: &Open) {
        let params = json!({ "account": open.account_id, "chat": open.chat });
        let _ = self.bridge.call("watch", params, ASK).await;
    }

    /// Makes the user's accounts online or not, as their pages say now.
    async fn settle(self: &Arc<Self>, user_id: &str) {
        let turn = {
            let mut settling = self.presence.settling.lock().expect("settling");
            settling.entry(user_id.to_owned()).or_default().clone()
        };
        let _turn = turn.lock().await;
        let accounts = match self.worker("accounts", json!({})).await {
            Ok(v) => v["accounts"].as_array().cloned().unwrap_or_default(),
            Err(_) => return,
        };
        for account in accounts {
            let id = value_to_string(account.get("id"));
            let owner = value_to_string(account.get("ownerId"));
            let (wanted, said) = {
                let mut state = self.presence.state.lock().expect("presence");
                state.owners.insert(id.clone(), owner.clone());
                let wanted = state
                    .pages
                    .values()
                    .any(|p| p.user_id == user_id && p.active && p.shows_online);
                (wanted, state.online.contains(&id))
            };
            if owner != user_id || account["state"] != json!("connected") || wanted == said {
                continue;
            }
            let params = json!({ "account": id, "on": wanted });
            if self.bridge.call("online", params, ASK).await.is_ok() {
                let mut state = self.presence.state.lock().expect("presence");
                if wanted {
                    state.online.insert(id);
                } else {
                    state.online.remove(&id);
                }
            }
        }
    }

    pub(super) async fn owner_of(&self, account_id: &str) -> Option<String> {
        let known = || {
            let state = self.presence.state.lock().expect("presence");
            state.owners.get(account_id).cloned()
        };
        if let Some(owner) = known() {
            return Some(owner);
        }
        let accounts = self.worker("accounts", json!({})).await.ok()?;
        {
            let mut state = self.presence.state.lock().expect("presence");
            for account in accounts["accounts"].as_array().into_iter().flatten() {
                state.owners.insert(
                    value_to_string(account.get("id")),
                    value_to_string(account.get("ownerId")),
                );
            }
        }
        known()
    }

    /// A new connection to WhatsApp or Discord knows nothing of the last one.
    pub(super) fn presence_connected(self: &Arc<Self>, account_id: &str) {
        let (inner, account_id) = (self.clone(), account_id.to_owned());
        tokio::spawn(async move {
            let Some(owner) = inner.owner_of(&account_id).await else {
                return;
            };
            let open: Vec<Open> = {
                let mut state = inner.presence.state.lock().expect("presence");
                state.online.remove(&account_id);
                let open = state.pages.values().filter(|p| p.active);
                open.filter_map(|p| p.open.clone())
                    .filter(|o| o.account_id == account_id)
                    .collect()
            };
            inner.settle(&owner).await;
            for open in open {
                inner.watch(&open).await;
            }
        });
    }

    /// Nobody can be told to be online while the account has no connection.
    pub(super) fn presence_lost(self: &Arc<Self>, account_id: &str) {
        self.rings_lost(account_id);
        let (owner, people) = {
            let mut state = self.presence.state.lock().expect("presence");
            state.online.remove(account_id);
            let people = state.people.remove(account_id).unwrap_or_default();
            (state.owners.get(account_id).cloned(), people)
        };
        let Some(owner) = owner.filter(|_| !people.is_empty()) else {
            return;
        };
        let gone: Map<String, Value> = people
            .into_iter()
            .map(|(chat, _)| (format!("{account_id}/{chat}"), person("", 0)))
            .collect();
        self.presence
            .tell(&owner, &json!({ "type": "presence", "people": gone }));
    }

    pub(super) fn presence_event(
        self: &Arc<Self>,
        account_id: &str,
        event: &str,
        data: Map<String, Value>,
    ) {
        let (inner, account_id, event) = (self.clone(), account_id.to_owned(), event.to_owned());
        tokio::spawn(async move {
            let Some(owner) = inner.owner_of(&account_id).await else {
                return;
            };
            let text = |key: &str| -> String {
                let text = value_to_string(data.get(key));
                text.chars().take(120).collect()
            };
            let flag = |key: &str| data.get(key) == Some(&Value::Bool(true));
            let message = match event.as_str() {
                "typing" => {
                    let who = (format!("{account_id}/{}", text("chat")), text("sender"));
                    let mut state = inner.presence.state.lock().expect("presence");
                    if !flag("on") {
                        state.typing.remove(&who);
                    } else if state.typing.len() < 5000 {
                        state.typing.insert(who);
                    }
                    json!({ "type": "typing", "threadId": format!("{account_id}/{}", text("chat")),
                    "sender": text("sender"), "name": text("name"), "on": flag("on"), "voice": flag("voice") })
                }
                "picture" => {
                    inner.pictures.changed(&account_id, &text("id"));
                    json!({ "type": "picture", "accountId": account_id, "id": text("id") })
                }
                _ => {
                    let mut told = Map::new();
                    let mut state = inner.presence.state.lock().expect("presence");
                    let known = state.people.entry(account_id.clone()).or_default();
                    for one in data
                        .get("people")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                    {
                        let chat = value_to_string(one.get("chat"));
                        let now = match one["state"].as_str() {
                            Some(s @ ("online" | "idle" | "dnd")) => s,
                            _ => "offline",
                        };
                        let now = person(now, json_i64(one.get("lastSeen")));
                        if chat.len() <= 120 && known.len() < 5000 {
                            known.insert(chat.clone(), now.clone());
                            told.insert(format!("{account_id}/{chat}"), now);
                        }
                    }
                    json!({ "type": "presence", "people": told })
                }
            };
            inner.presence.tell(&owner, &message);
        });
    }

    /// What someone was typing has arrived.
    pub(super) fn said(self: &Arc<Self>, account_id: &str, messages: Option<&Value>) {
        for message in messages.and_then(Value::as_array).into_iter().flatten() {
            let (chat, sender) = (&message["chat"], &message["sender"]);
            let (Some(chat), Some(sender)) = (chat.as_str(), sender.as_str()) else {
                continue;
            };
            let who = (format!("{account_id}/{chat}"), sender.to_owned());
            let typed = {
                let mut state = self.presence.state.lock().expect("presence");
                state.typing.remove(&who)
            };
            if typed {
                let data = json!({ "chat": chat, "sender": sender, "on": false });
                let data = data.as_object().cloned().unwrap_or_default();
                self.presence_event(account_id, "typing", data);
            }
        }
    }

    /// Sends new messages to the user's devices, except of a chat they are looking at.
    pub(super) fn notify(self: &Arc<Self>, stored: &Value) {
        let owner = value_to_string(stored.get("ownerId"));
        for news in stored["notify"].as_array().into_iter().flatten() {
            let thread_id = value_to_string(news.get("threadId"));
            if self.presence.looking_at(&owner, &thread_id) {
                continue;
            }
            self.presence.tell_apps(
                &owner,
                &json!({ "type": "news", "threadId": thread_id, "messageId": news["messageId"], "title": news["title"], "body": news["body"] }),
            );
            let said = |key: &str| news[key].as_str().unwrap_or_default();
            self.push_to(&owner, &thread_id, said("title"), said("body"), KEEP);
        }
    }

    /// Sends the user's browsers a notification about a chat, which is worth something for a while.
    pub(super) fn push_to(
        self: &Arc<Self>,
        owner: &str,
        thread_id: &str,
        title: &str,
        body: &str,
        keep: Duration,
    ) {
        let account = thread_id.split('/').next().unwrap_or_default();
        let place = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("account", account)
            .append_pair("chat", thread_id)
            .finish();
        let message = json!({ "title": title, "body": body, "thread": thread_id, "url": format!("/chat?{place}") });
        let inner = self.clone();
        let allowed = move |session: String| {
            let inner = inner.clone();
            async move { inner.call(&session, "access", json!({})).await }
        };
        self.push
            .send("chat", owner, thread_id, message, keep, allowed);
    }
}
