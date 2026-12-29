//! Open conversation sheet: message stream, in-chat find, unread divider, quote jump, and composer.

mod cards;
mod composer;
mod dialogs;
mod find;
mod format;
mod lightbox;
mod mentions;
mod messages;
mod outbox;
mod picker;
mod recorder;
mod voice_note;

pub use lightbox::MediaLightbox;

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use leptos::html;
use leptos::prelude::*;
use leptos::task::spawn_local;
use serde_json::{Value, json};
use wasm_bindgen::JsCast;

use composer::{Carried, Composer};
use dialogs::ForwardDialog;
use find::FindBar;
use messages::{Act, Bubble};
use outbox::{Outbox, done, upload, upload_ids};
use picker::{Picked, Picker};
use recorder::Recorder;

use super::places::{Place, Places};
use super::voice::{CallBar, CallButton};
use super::{
    BASE, ChatAccount, ChatAvatar, ChatDetails, ChatDraft, ChatFile, ChatMessage, ChatMessagePage,
    ChatPrefs, ChatSetting, ChatThread, Confirm, ConfirmAction, Face, LightboxItem, Presence,
    RunFuture, channel_icon, chat_time_key, day_label, message_of, mute_menu_items, muted, narrow,
    phone_of, platform_name, search_params, window_clipboard_write,
};
use crate::api::{self, BrowserSession};
use crate::icons::Icon;
use crate::ui::{ActionMenu, Dialog, MenuAction, document, listen, window};

#[derive(Clone, Default, PartialEq)]
struct Older {
    messages: Vec<ChatMessage>,
    before: Option<String>,
}

/// One message as the list shows it, with what decides its look.
#[derive(Clone, PartialEq, Debug)]
struct Row {
    message: ChatMessage,
    day: Option<String>,
    new_here: bool,
    tail: bool,
    show_name: bool,
    can_change: bool,
}

fn query_message_el(scroller: &web_sys::Element, message_id: &str) -> Option<web_sys::Element> {
    let escaped = js_sys::Reflect::get(&js_sys::global(), &"CSS".into())
        .ok()
        .and_then(|css| {
            js_sys::Reflect::get(&css, &"escape".into())
                .ok()
                .and_then(|f| f.dyn_into::<js_sys::Function>().ok())
                .and_then(|f| f.call1(&css, &message_id.into()).ok())
        })
        .and_then(|v| v.as_string())
        .unwrap_or_else(|| message_id.to_owned());
    scroller
        .query_selector(&format!("[data-message=\"{escaped}\"]"))
        .ok()
        .flatten()
}

fn scroll_to_message(el: &web_sys::Element, smooth: bool) {
    let options = web_sys::ScrollIntoViewOptions::new();
    options.set_block(web_sys::ScrollLogicalPosition::Center);
    if smooth {
        options.set_behavior(web_sys::ScrollBehavior::Smooth);
    }
    el.scroll_into_view_with_scroll_into_view_options(&options);
}

fn has_files(event: &web_sys::DragEvent) -> bool {
    event
        .data_transfer()
        .is_some_and(|d| d.types().includes(&"Files".into(), 0))
}

fn files_from_list(list: Option<web_sys::FileList>) -> Vec<web_sys::File> {
    list.map(|l| (0..l.length()).filter_map(|i| l.get(i)).collect())
        .unwrap_or_default()
}

#[component]
pub fn Conversation(
    thread_id: String,
    focus_message: String,
    #[prop(into)] account: Signal<ChatAccount>,
    session: BrowserSession,
    /// Counts what changed in this chat.
    epoch: RwSignal<u32>,
    info: RwSignal<bool>,
    #[prop(into)] prefs: Signal<ChatPrefs>,
    drafts: RwSignal<BTreeMap<String, ChatDraft>>,
    /// A chat and a message in it to go to, from a list of messages.
    jump: RwSignal<Option<(String, String)>>,
    on_open_chat: Callback<ChatThread>,
    /// Shows the starred messages of the account, or the pinned ones of this chat.
    on_marked: Callback<bool>,
    on_close: Callback<()>,
    on_notice: Callback<String>,
    on_save: Callback<ChatFile>,
    on_info: Callback<()>,
    on_setting: Callback<ChatSetting>,
    on_lightbox: Callback<LightboxItem>,
) -> impl IntoView {
    let thread_id = StoredValue::new(thread_id);
    let presence = expect_context::<Presence>();
    let csrf = StoredValue::new(session.csrf_token.clone());
    let page: RwSignal<Option<ChatMessagePage>> = RwSignal::new(None);
    let error = RwSignal::new(String::new());
    let older = RwSignal::new(Older::default());
    let loading_older = RwSignal::new(false);
    let text = RwSignal::new(String::new());
    let carried = Carried::new();
    let forwarding: RwSignal<Option<ChatMessage>> = RwSignal::new(None);
    let reacting: RwSignal<Option<ChatMessage>> = RwSignal::new(None);
    let reply: RwSignal<Option<ChatMessage>> = RwSignal::new(None);
    let editing: RwSignal<Option<ChatMessage>> = RwSignal::new(None);
    let sending = RwSignal::new(false);
    let outbox = Outbox::new(session.csrf_token.clone(), on_notice);
    let recorder = Recorder::new();
    let asked = RwSignal::new(false);
    let confirm: RwSignal<Option<Confirm>> = RwSignal::new(None);
    let start = RwSignal::new(false);
    let new_cutoff: RwSignal<Option<String>> = RwSignal::new(None);
    let show_latest = RwSignal::new(false);
    let dropping = RwSignal::new(false);
    let find_open = RwSignal::new(false);
    let find_query = RwSignal::new(String::new());
    let find_idx = RwSignal::new(0usize);
    let flashed = RwSignal::new(String::new());
    let found = RwSignal::new(String::new());
    let scroller = NodeRef::<html::Div>::new();
    let input = NodeRef::<html::Textarea>::new();
    let heading = NodeRef::<html::H2>::new();
    let stick = StoredValue::new(true);
    let first = StoredValue::new(true);
    let cutoff_checked = StoredValue::new(false);
    let found_timer: StoredValue<Option<TimeoutHandle>> = StoredValue::new(None);
    let flash_timer: StoredValue<Option<TimeoutHandle>> = StoredValue::new(None);
    let alive = Arc::new(AtomicBool::new(true));
    {
        let alive = alive.clone();
        on_cleanup(move || {
            alive.store(false, Ordering::Relaxed);
            if let Some(Some(handle)) = found_timer.try_get_value() {
                handle.clear();
            }
            if let Some(Some(handle)) = flash_timer.try_get_value() {
                handle.clear();
            }
        });
    }
    let alive = StoredValue::new(alive);
    let is_alive = move || {
        alive
            .try_with_value(|a| a.load(Ordering::Relaxed))
            .unwrap_or(false)
    };

    let post = move |path: &'static str, mut body: Value| {
        let csrf = csrf.get_value();
        body["threadId"] = Value::String(thread_id.get_value());
        async move {
            api::send::<Value>(&format!("{BASE}/{path}"), "POST", Some(body), &csrf)
                .await
                .map(|_| ())
        }
    };
    let load = move || {
        let id = thread_id.get_value();
        let csrf = csrf.get_value();
        async move {
            match api::get::<ChatMessagePage>(&format!(
                "{BASE}/messages?{}",
                search_params(&[("threadId", &id)])
            ))
            .await
            {
                Ok(result) => {
                    if !is_alive() {
                        return;
                    }
                    if first.try_get_value() == Some(true) {
                        first.try_set_value(false);
                        older.try_set(Older {
                            messages: Vec::new(),
                            before: result.before.clone(),
                        });
                    }
                    if cutoff_checked.try_get_value() == Some(false) {
                        cutoff_checked.try_set_value(true);
                        let unread_count = result.thread.unread as usize;
                        if unread_count > 0 && !result.messages.is_empty() {
                            let idx = result.messages.len().saturating_sub(unread_count);
                            if let Some(m) = result.messages.get(idx) {
                                new_cutoff.try_set(Some(m.message_id.clone()));
                            }
                        }
                    }
                    let unread = result.thread.unread > 0;
                    if page.try_with_untracked(|p| p.as_ref() != Some(&result)) == Some(true) {
                        page.try_set(Some(result));
                    }
                    error.try_set(String::new());
                    if unread && presence.active.try_get_untracked() == Some(true) {
                        let _ = api::send::<Value>(
                            &format!("{BASE}/read"),
                            "POST",
                            Some(json!({ "threadId": id })),
                            &csrf,
                        )
                        .await;
                    }
                }
                Err(cause) => {
                    error.try_set(cause.message);
                }
            }
        }
    };

    // Earlier messages from the phone arrive as history; start the pages again so they show.
    Effect::new(move |_| {
        epoch.track();
        if asked.get_untracked() {
            first.set_value(true);
        }
        spawn_local(load());
    });
    // What arrived while nobody was looking is read when they come back.
    Effect::new(move |_| {
        if presence.active.get()
            && page.with_untracked(|p| p.as_ref().is_some_and(|p| p.thread.unread > 0))
        {
            spawn_local(load());
        }
    });
    Effect::new(move |_| {
        if narrow() {
            if let Some(h) = heading.get() {
                let _ = h.focus();
            }
        } else if let Some(i) = input.get() {
            let _ = i.focus();
        }
    });

    listen(&window(), "keydown", false, move |ev| {
        let e: web_sys::KeyboardEvent = ev.unchecked_into();
        if (e.ctrl_key() || e.meta_key())
            && !e.alt_key()
            && !e.shift_key()
            && e.key().eq_ignore_ascii_case("f")
        {
            let modal_open = document()
                .query_selector("dialog[open], [data-editor-pane], .chat-lightbox")
                .ok()
                .flatten()
                .is_some();
            if !modal_open {
                e.prevent_default();
                find_open.try_set(true);
            }
        }
    });

    let keep_offset = move |height: i32| {
        request_animation_frame(move || {
            if let Some(el) = scroller.try_get_untracked().flatten() {
                el.set_scroll_top(el.scroll_top() + el.scroll_height() - height);
            }
        });
    };
    let load_older = move || {
        let Some(before) = older.with_untracked(|o| o.before.clone()) else {
            return;
        };
        if loading_older.get_untracked() {
            return;
        }
        loading_older.set(true);
        let height = scroller.get_untracked().map_or(0, |el| el.scroll_height());
        let id = thread_id.get_value();
        spawn_local(async move {
            match api::get::<ChatMessagePage>(&format!(
                "{BASE}/messages?{}",
                search_params(&[("threadId", &id), ("before", &before)])
            ))
            .await
            {
                Ok(result) => {
                    older.try_update(|o| {
                        let mut messages = result.messages;
                        messages.append(&mut o.messages);
                        *o = Older {
                            messages,
                            before: result.before,
                        };
                    });
                    keep_offset(height);
                }
                Err(cause) => {
                    on_notice.try_run(message_of(&cause));
                }
            }
            loading_older.try_set(false);
        });
    };
    let messages = Memo::new(move |_| {
        let mut seen = HashSet::new();
        let mut out: Vec<ChatMessage> = Vec::new();
        older.with(|o| {
            page.with(|p| {
                for m in o
                    .messages
                    .iter()
                    .chain(p.iter().flat_map(|p| p.messages.iter()))
                {
                    if seen.insert(m.id.clone()) {
                        out.push(m.clone());
                    }
                }
            })
        });
        out
    });

    let flash_message = move |target_id: String, smooth: bool| -> bool {
        let Some(s) = scroller.try_get_untracked().flatten() else {
            return false;
        };
        let Some(el) = query_message_el(&s, &target_id) else {
            return false;
        };
        stick.try_set_value(false);
        let gap = s.scroll_height() - s.scroll_top() - s.client_height();
        show_latest.try_set(gap > 120);
        scroll_to_message(&el, smooth);
        if let Some(Some(handle)) = flash_timer.try_get_value() {
            handle.clear();
        }
        flashed.try_set(target_id.clone());
        let clear_id = target_id;
        if let Ok(handle) = set_timeout_with_handle(
            move || {
                flashed.try_update(|cur| {
                    if *cur == clear_id {
                        cur.clear();
                    }
                });
            },
            Duration::from_millis(1200),
        ) {
            flash_timer.try_set_value(Some(handle));
        }
        true
    };

    // A search result opens the chat at its message: earlier pages load until it is found, then it is shown and outlined.
    let seek = RwSignal::new(focus_message);
    let tries = StoredValue::new(0u32);
    Effect::new(move |_| {
        let target = seek.get();
        messages.track();
        let has_before = older.with(|o| o.before.is_some());
        let busy = loading_older.get();
        if target.is_empty() || page.with(Option::is_none) {
            return;
        }
        request_animation_frame(move || {
            if seek.try_get_untracked().as_deref() != Some(target.as_str()) {
                return;
            }
            if let Some(s) = scroller.try_get_untracked().flatten()
                && let Some(el) = query_message_el(&s, &target)
            {
                stick.try_set_value(false);
                scroll_to_message(&el, false);
                found.try_set(target);
                seek.try_set(String::new());
                if let Some(Some(handle)) = found_timer.try_get_value() {
                    handle.clear();
                }
                if let Ok(handle) = set_timeout_with_handle(
                    move || {
                        found.try_set(String::new());
                    },
                    Duration::from_millis(4000),
                ) {
                    found_timer.try_set_value(Some(handle));
                }
                return;
            }
            let tried = tries.try_get_value().unwrap_or(40);
            if has_before && !busy && tried < 40 {
                tries.try_set_value(tried + 1);
                load_older();
            } else if !has_before {
                seek.try_set(String::new());
            }
        });
    });

    Effect::new(move |_| {
        messages.with(Vec::len);
        page.track();
        if stick.get_value() {
            request_animation_frame(move || {
                if let Some(el) = scroller.try_get_untracked().flatten() {
                    el.set_scroll_top(el.scroll_height());
                    show_latest.try_set(false);
                }
            });
        }
    });

    let find_matches = Memo::new(move |_| {
        let q = find_query.get().trim().to_lowercase();
        if q.is_empty() {
            return Vec::<String>::new();
        }
        messages.with(|list| {
            list.iter()
                .filter(|m| {
                    !m.deleted
                        && (m.text.to_lowercase().contains(&q)
                            || m.files
                                .iter()
                                .any(|f| f.file_name.to_lowercase().contains(&q)))
                })
                .map(|m| m.message_id.clone())
                .collect()
        })
    });
    Effect::new(move |_| {
        find_query.track();
        find_idx.set(0);
    });
    Effect::new(move |_| {
        let open = find_open.get();
        let list = find_matches.get();
        if !open || list.is_empty() {
            return;
        }
        let idx = find_idx.get_untracked().min(list.len() - 1);
        if find_idx.get_untracked() != idx {
            find_idx.set(idx);
        }
        let target = list[idx].clone();
        request_animation_frame(move || {
            let _ = flash_message(target, true);
        });
    });

    let step_find = Callback::new(move |delta: isize| {
        let list = find_matches.get_untracked();
        if list.is_empty() {
            return;
        }
        let len = list.len() as isize;
        let cur = find_idx.get_untracked() as isize;
        let next = (cur + delta).rem_euclid(len) as usize;
        find_idx.set(next);
        let target = list[next].clone();
        let _ = flash_message(target, true);
    });
    let focus_input = move || {
        if let Some(i) = input.get_untracked() {
            let _ = i.focus();
        }
    };
    let close_find = Callback::new(move |_: ()| {
        find_open.set(false);
        flashed.set(String::new());
        focus_input();
    });
    let jump_quote = Callback::new(move |qid: String| {
        if !flash_message(qid.clone(), true) {
            seek.set(qid);
        }
    });
    Effect::new(move |_| {
        let target = jump.with(|j| {
            j.as_ref()
                .filter(|(chat, _)| thread_id.with_value(|id| id == chat))
                .map(|(_, message)| message.clone())
        });
        if let Some(message) = target {
            jump.set(None);
            tries.set_value(0);
            jump_quote.try_run(message);
        }
    });

    let thread = Memo::new(move |_| page.with(|p| p.as_ref().map(|p| p.thread.clone())));
    let name = Memo::new(move |_| {
        thread.with(|t| {
            let t = t.as_ref();
            let n = t.map(|t| t.name.clone()).unwrap_or_default();
            if !n.is_empty() {
                return n;
            }
            if t.is_some_and(|t| t.kind == "status") {
                return "Status".into();
            }
            let p = phone_of(t.map(|t| t.jid.as_str()).unwrap_or_default());
            if p.is_empty() { "Chat".into() } else { p }
        })
    });
    let has_thread = Memo::new(move |_| thread.with(Option::is_some));
    let status =
        Memo::new(move |_| thread.with(|t| t.as_ref().is_some_and(|t| t.kind == "status")));
    // Many people write in a group, and share in the status updates.
    let group = Memo::new(move |_| {
        thread.with(|t| {
            t.as_ref()
                .is_some_and(|t| matches!(t.kind.as_str(), "group" | "status"))
        })
    });
    let threads =
        Memo::new(move |_| thread.with(|t| t.as_ref().is_some_and(|t| t.kind == "channel")));
    let places = expect_context::<Places>();
    let discord = Memo::new(move |_| account.with(|a| a.platform == "discord"));
    let channel =
        Memo::new(move |_| thread.with(|t| t.as_ref().is_some_and(|t| !t.server_id.is_empty())));
    // Discord's direct messages can be called.
    let calls = Memo::new(move |_| {
        discord.get()
            && !channel.get()
            && thread.with(Option::is_some)
            && account.with(|a| a.state == "connected")
    });
    let service = Memo::new(move |_| platform_name(&account.with(|a| a.platform.clone())));
    let shown = Memo::new(move |_| {
        if channel.get() {
            format!("#{}", name.get())
        } else {
            name.get()
        }
    });
    let can_send = Memo::new(move |_| {
        account.with(|a| {
            matches!(
                a.state.as_str(),
                "connected" | "connecting" | "disconnected"
            )
        })
    });
    // Discord: fetch what was said while Dar was away; the change feed shows it.
    if account.with_untracked(|a| a.platform == "discord" && a.state == "connected") {
        spawn_local(async move {
            let _ = post("catchUp", json!({})).await;
        });
    }
    // Discord: earlier messages come straight from Discord, then show above the ones loaded.
    let earlier = move || {
        if loading_older.get_untracked() {
            return;
        }
        loading_older.set(true);
        let height = scroller.get_untracked().map_or(0, |el| el.scroll_height());
        let oldest = messages.with_untracked(|m| m.first().cloned());
        let id = thread_id.get_value();
        let csrf = csrf.get_value();
        spawn_local(async move {
            #[derive(serde::Deserialize)]
            struct History {
                more: bool,
            }
            let result: Result<(), api::RequestError> = async {
                let result = api::send::<History>(
                    &format!("{BASE}/history"),
                    "POST",
                    Some(json!({ "threadId": id })),
                    &csrf,
                )
                .await?;
                if !result.more {
                    start.try_set(true);
                }
                if let Some(oldest) = oldest {
                    let before = format!("{id}/{}/{}", chat_time_key(oldest.at), oldest.message_id);
                    let next = api::get::<ChatMessagePage>(&format!(
                        "{BASE}/messages?{}",
                        search_params(&[("threadId", &id), ("before", &before)])
                    ))
                    .await?;
                    older.try_update(|o| {
                        let mut messages = next.messages;
                        messages.append(&mut o.messages);
                        *o = Older {
                            messages,
                            before: next.before,
                        };
                    });
                    keep_offset(height);
                } else {
                    load().await;
                }
                Ok(())
            }
            .await;
            if let Err(cause) = result {
                on_notice.try_run(message_of(&cause));
            }
            loading_older.try_set(false);
        });
    };
    let send = move || {
        let body = text.get_untracked().trim().to_owned();
        if sending.get_untracked() || !can_send.get_untracked() {
            return;
        }
        if let Some(target) = editing.get_untracked() {
            if body.is_empty() {
                return;
            }
            sending.set(true);
            let refs = carried.refs_in(&body);
            spawn_local(async move {
                match post(
                    "edit",
                    json!({ "messageId": target.message_id, "text": body, "refs": refs }),
                )
                .await
                {
                    Ok(()) => {
                        editing.try_set(None);
                        let id = thread_id.get_value();
                        let draft = drafts
                            .try_with_untracked(|d| d.get(&id).cloned().unwrap_or_default())
                            .unwrap_or_default();
                        carried.refs.try_set(draft.refs);
                        text.try_set(draft.text);
                        load().await;
                    }
                    Err(cause) => {
                        on_notice.try_run(message_of(&cause));
                    }
                }
                sending.try_set(false);
                focus_input();
            });
            return;
        }
        let nothing = body.is_empty() && untrack(move || outbox.is_empty());
        if nothing || !untrack(move || outbox.is_ready()) {
            return;
        }
        // The composer clears at once and drops the thread's draft synchronously; both restore on failure.
        let files = outbox.take();
        let quoted = reply.get_untracked();
        let refs = carried.refs_in(&body);
        let card = carried.card.get_untracked().map(|c| c.url);
        let id = thread_id.get_value();
        sending.set(true);
        stick.set_value(true);
        show_latest.set(false);
        text.set(String::new());
        presence.rests();
        reply.set(None);
        drafts.update(|d| {
            d.remove(&id);
        });
        spawn_local(async move {
            let mut payload = json!({ "text": body, "uploads": upload_ids(&files) });
            if !refs.is_empty() {
                payload["refs"] = json!(refs);
            }
            if let Some(url) = card {
                payload["card"] = Value::String(url);
            }
            if let Some(q) = &quoted {
                payload["quotedId"] = Value::String(q.message_id.clone());
            }
            match post("send", payload).await {
                Ok(()) => {
                    done(&files);
                    if status.get_untracked()
                        && let Some(q) = &quoted
                    {
                        on_notice.try_run(format!("Sent to {} alone", q.sender_name));
                    }
                    load().await;
                }
                Err(cause) => {
                    outbox.put_back(files);
                    text.try_update(|t| {
                        if t.is_empty() {
                            *t = body.clone();
                            carried.refs.try_set(refs.clone());
                        }
                    });
                    drafts.try_update(|d| {
                        d.entry(id)
                            .or_insert_with(|| ChatDraft { text: body, refs });
                    });
                    reply.try_update(|r| {
                        if r.is_none() {
                            *r = quoted.clone();
                        }
                    });
                    on_notice.try_run(message_of(&cause));
                }
            }
            sending.try_set(false);
            focus_input();
        });
    };
    let send_voice = move || {
        let quoted = reply.get_untracked();
        sending.set(true);
        spawn_local(async move {
            let sent: Result<(), String> = async {
                let sound = recorder
                    .stop()
                    .await
                    .ok_or("Nothing was recorded. Try again.")?;
                let csrf = csrf.get_value();
                let id = upload(&csrf, &sound, "voice-message", "voice", |_| {}, |_| {}).await?;
                let mut payload = json!({ "uploads": [id] });
                if let Some(q) = &quoted {
                    payload["quotedId"] = Value::String(q.message_id.clone());
                }
                post("send", payload).await.map_err(|e| message_of(&e))
            }
            .await;
            match sent {
                Ok(()) => {
                    stick.try_set_value(true);
                    reply.try_set(None);
                    load().await;
                }
                Err(message) => {
                    on_notice.try_run(message);
                }
            }
            sending.try_set(false);
            focus_input();
        });
    };
    let send_extra = Callback::new(
        move |(mut payload, told): (Value, Callback<Result<(), String>>)| {
            let quoted = reply.get_untracked();
            if let Some(q) = &quoted {
                payload["quotedId"] = Value::String(q.message_id.clone());
            }
            spawn_local(async move {
                match post("send", payload).await {
                    Ok(()) => {
                        stick.try_set_value(true);
                        reply.try_set(None);
                        told.try_run(Ok(()));
                        load().await;
                    }
                    Err(cause) => {
                        told.try_run(Err(message_of(&cause)));
                    }
                }
            });
        },
    );
    // A contact's number opens as a chat of this account.
    let message_number = move |phone: String| {
        let account_id = account.with_untracked(|a| a.id.clone());
        let csrf = csrf.get_value();
        spawn_local(async move {
            let body = json!({ "accountId": account_id, "phone": phone });
            match api::send::<ChatThread>(&format!("{BASE}/chats"), "POST", Some(body), &csrf).await
            {
                Ok(thread) => {
                    on_open_chat.try_run(thread);
                }
                Err(cause) => {
                    on_notice.try_run(message_of(&cause));
                }
            }
        });
    };
    let act = move |path: &'static str, m: ChatMessage, mut body: Value| {
        body["messageId"] = Value::String(m.message_id);
        async move {
            match post(path, body).await {
                Ok(()) => {
                    load().await;
                    Ok(())
                }
                Err(cause) => Err(message_of(&cause)),
            }
        }
    };
    let act_now = move |path: &'static str, m: ChatMessage, body: Value| {
        spawn_local(async move {
            if let Err(message) = act(path, m, body).await {
                on_notice.try_run(message);
            }
        });
    };
    let ask_phone = move || {
        spawn_local(async move {
            match post("history", json!({})).await {
                Ok(()) => {
                    asked.try_set(true);
                }
                Err(cause) => {
                    on_notice.try_run(message_of(&cause));
                }
            }
        });
    };
    let react = move |m: ChatMessage, emoji: String, remove: bool| {
        let mut body = json!({ "emoji": emoji });
        if remove {
            body["remove"] = Value::Bool(true);
        }
        act_now("react", m, body);
    };
    let on_act = move |m: ChatMessage, what: Act| match what {
        Act::Reply => {
            editing.set(None);
            reply.set(Some(m));
            focus_input();
        }
        Act::Copy => {
            window_clipboard_write(&m.text);
            on_notice.try_run("Copied".into());
        }
        Act::React(emoji, remove) => react(m, emoji, remove),
        Act::ReactMore => reacting.set(Some(m)),
        Act::Profile(person) => {
            let server = thread.with_untracked(|t| t.as_ref().map(|t| t.server_id.clone()));
            let account = account.with_untracked(|a| a.id.clone());
            places
                .open
                .run(Place::Profile(account, person, server.unwrap_or_default()));
        }
        Act::Thread => {
            places
                .open
                .run(Place::NewThread(thread_id.get_value(), m.message_id));
        }
        Act::Forward => forwarding.set(Some(m)),
        Act::Star(on) => act_now("mark", m, json!({ "mark": "star", "on": on })),
        Act::Pin(Some(seconds)) => act_now(
            "mark",
            m,
            json!({ "mark": "pin", "on": true, "seconds": seconds }),
        ),
        Act::Pin(None) => act_now("mark", m, json!({ "mark": "pin", "on": false })),
        Act::Vote(ids) => act_now("vote", m, json!({ "ids": ids })),
        Act::Message(phone) => message_number(phone),
        Act::Edit => {
            reply.set(None);
            carried.refs.set(m.details.refs.clone());
            text.set(m.text.clone());
            editing.set(Some(m));
            focus_input();
        }
        Act::Revoke => {
            let run: Arc<dyn Fn() -> RunFuture + Send + Sync> =
                Arc::new(move || Box::pin(act("revoke", m.clone(), json!({}))));
            confirm.set(Some(Confirm {
                title: "Delete for everyone?".into(),
                text: "This message is removed for everyone in the chat. People may already have seen it.".into(),
                action: "Delete for everyone".into(),
                run,
            }));
        }
        Act::DeleteForMe => {
            let run: Arc<dyn Fn() -> RunFuture + Send + Sync> =
                Arc::new(move || Box::pin(act("deleteForMe", m.clone(), json!({}))));
            let text = if discord.get_untracked() {
                "This removes the message from Dar only. Discord keeps it."
            } else {
                "This removes the message from Dar only. WhatsApp and your phone keep it."
            };
            confirm.set(Some(Confirm {
                title: "Delete from Dar?".into(),
                text: text.into(),
                action: "Delete".into(),
                run,
            }));
        }
        Act::Retry => act_now("retry", m, json!({})),
        Act::Discard => act_now("discard", m, json!({})),
    };
    let typing = Memo::new(move |_| {
        let direct = !group.get() && !channel.get();
        thread_id.with_value(|id| presence.typing(id, direct))
    });
    // The other person of a direct chat: online, or when they last were.
    let known = Memo::new(move |_| {
        if group.get() || channel.get() {
            return None;
        }
        thread_id.with_value(|id| presence.person(id))?.words()
    });
    let quiet = Memo::new(move |_| thread.with(|t| t.as_ref().is_some_and(muted)));
    let chat_actions = move || {
        let Some(t) = thread.get_untracked() else {
            return Vec::new();
        };
        let mut actions = Vec::new();
        if t.kind == "status" {
            return actions;
        }
        if t.kind == "channel" {
            let here = t.clone();
            actions.push(MenuAction::new("Threads", "chat").run(move || {
                places.open.run(Place::Threads(here.clone()));
            }));
        }
        if quiet.get_untracked() {
            actions.push(MenuAction::new("Unmute", "bell").run(move || {
                on_setting.try_run(ChatSetting {
                    muted_until: Some(0),
                    ..Default::default()
                });
            }));
        } else {
            actions.push(MenuAction::new("Mute", "bellOff").items(mute_menu_items(on_setting)));
        }
        if !discord.get_untracked() {
            let pinned = t.pinned;
            let archived = t.archived;
            actions.push(
                MenuAction::new(if pinned { "Unpin" } else { "Pin" }, "pin")
                    .disabled(archived)
                    .run(move || {
                        on_setting.try_run(ChatSetting {
                            pinned: Some(!pinned),
                            ..Default::default()
                        });
                    }),
            );
            actions.push(
                MenuAction::new(if archived { "Unarchive" } else { "Archive" }, "archive").run(
                    move || {
                        on_setting.try_run(ChatSetting {
                            archived: Some(!archived),
                            ..Default::default()
                        });
                    },
                ),
            );
        }
        actions.push(
            MenuAction::new("Pinned messages", "pin")
                .separator()
                .run(move || {
                    on_marked.try_run(true);
                }),
        );
        actions.push(MenuAction::new("Starred messages", "star").run(move || {
            on_marked.try_run(false);
        }));
        actions
    };

    let rows = Memo::new(move |_| {
        let list = messages.get();
        let d = discord.get();
        let g = group.get();
        let cutoff = new_cutoff.get();
        let can_change = can_send.get();
        let mut last_day = String::new();
        let days: Vec<String> = list.iter().map(|m| day_label(m.at)).collect();
        list.iter()
            .enumerate()
            .map(|(i, m)| {
                let day = &days[i];
                let next = list.get(i + 1);
                let tail = next.is_none_or(|n| {
                    n.from_me != m.from_me || n.sender != m.sender || days[i + 1] != *day
                });
                let prev = i.checked_sub(1).map(|p| &list[p]);
                // Discord rows name the sender at the start of each run, as Discord does (a new run after seven minutes).
                let show_name = if d {
                    prev.is_none_or(|p| {
                        p.sender != m.sender
                            || p.from_me != m.from_me
                            || days[i - 1] != *day
                            || m.at - p.at > 7.0 * 60_000.0
                            || !m.quoted_id.is_empty()
                    })
                } else {
                    g && !m.from_me
                        && prev.is_none_or(|p| {
                            p.sender != m.sender || p.from_me || days[i - 1] != *day
                        })
                };
                let heading = (*day != last_day).then(|| {
                    last_day = day.clone();
                    day.clone()
                });
                Row {
                    message: m.clone(),
                    day: heading,
                    new_here: cutoff.as_deref() == Some(m.message_id.as_str()),
                    tail,
                    show_name,
                    can_change,
                }
            })
            .collect::<Vec<_>>()
    });

    let platform = Memo::new(move |_| account.with(|a| a.platform.clone()));
    let account_name = Memo::new(move |_| account.with(|a| a.name.clone()));
    let account_state = Memo::new(move |_| account.with(|a| a.state.clone()));
    let has_older = Memo::new(move |_| older.with(|o| o.before.is_some()));
    let show_ask_phone = Memo::new(move |_| {
        !discord.get()
            && !status.get()
            && page.with(Option::is_some)
            && older.with(|o| o.before.is_none())
            && !messages.with(Vec::is_empty)
            && can_send.get()
    });
    let show_discord_earlier = Memo::new(move |_| {
        discord.get()
            && page.with(Option::is_some)
            && older.with(|o| o.before.is_none())
            && !messages.with(Vec::is_empty)
    });
    let has_error = Memo::new(move |_| !error.with(String::is_empty));
    let show_opening =
        Memo::new(move |_| page.with(Option::is_none) && error.with(String::is_empty));
    let show_empty = Memo::new(move |_| page.with(Option::is_some) && messages.with(Vec::is_empty));
    let conv_class = move || {
        let mut c = String::from("chat-conversation");
        if discord.get() {
            c.push_str(" is-flat");
        } else if group.get() {
            c.push_str(" has-faces");
        }
        if prefs.get().is_compact() {
            c.push_str(" is-compact");
        }
        c
    };

    let takes_files = move || can_send.get_untracked() && editing.with_untracked(Option::is_none);
    view! {
        <section
            class=conv_class
            on:dragover=move |e: web_sys::DragEvent| {
                if takes_files() && has_files(&e) {
                    e.prevent_default();
                    dropping.set(true);
                }
            }
            on:dragleave=move |e: web_sys::DragEvent| {
                // Moving onto something inside the chat is not leaving it.
                let inside = e.related_target().and_then(|t| t.dyn_into::<web_sys::Node>().ok()).is_some_and(|to| {
                    e.current_target().and_then(|t| t.dyn_into::<web_sys::Node>().ok()).is_some_and(|here| here.contains(Some(&to)))
                });
                if !inside {
                    dropping.set(false);
                }
            }
            on:drop=move |e: web_sys::DragEvent| {
                dropping.set(false);
                if takes_files() && has_files(&e) {
                    e.prevent_default();
                    outbox.add(files_from_list(e.data_transfer().and_then(|d| d.files())), "");
                    focus_input();
                }
            }
        >
            {move || dropping.get().then(|| view! {
                <div class="chat-drop" aria-hidden="true"><span><Icon name="paperclip"/>{format!("Send to {}", shown.get())}</span></div>
            })}
            <header class="chat-conversation-head">
                <button type="button" class="icon-button chat-back" aria-label="Back to chats" on:click=move |_| { on_close.try_run(()); }>
                    <Icon name="back"/>
                </button>
                {move || if channel.get() {
                    let icon = thread.with(|t| channel_icon(t.as_ref().map_or("", |t| &t.kind)));
                    view! {
                        <span class="chat-channel-mark" aria-hidden="true">
                            <Icon name=icon/>
                        </span>
                    }.into_any()
                } else {
                    {
                        let (face, chat) = thread.with(|t| match t {
                            Some(t) if t.kind == "group" => (Face::chat(t), String::new()),
                            Some(t) => (Face::chat(t), t.id.clone()),
                            None => Default::default(),
                        });
                        view! { <ChatAvatar name=name.get() group=group.get() size="is-small" face=face chat=chat/> }.into_any()
                    }
                }}
                <div class="chat-who">
                    <h2 node_ref=heading tabindex="-1">{move || shown.get()}</h2>
                    <small>
                        {move || {
                            if let Some(words) = typing.get() {
                                return view! { <span class="chat-who-typing">{words}</span> }.into_any();
                            }
                            let base = if channel.get() {
                                thread.with(|t| t.as_ref().map(|t| t.topic.clone()).filter(|t| !t.is_empty())).unwrap_or_else(|| "Channel".into())
                            } else if let Some(words) = known.get() {
                                words
                            } else if discord.get() {
                                if group.get() { "Group".into() } else { "Direct message".into() }
                            } else if status.get() {
                                "What your contacts share for a day".into()
                            } else if group.get() {
                                "Group".into()
                            } else {
                                phone_of(&thread.with(|t| t.as_ref().map(|t| t.jid.clone()).unwrap_or_default()))
                            };
                            let sep = if base.is_empty() { "" } else { " \u{b7} " };
                            view! {
                                <span>{base}</span>
                                {quiet.get().then(|| view! {
                                    <span class="chat-who-muted">{sep}<Icon name="bellOff"/><span>"Muted"</span></span>
                                })}
                            }.into_any()
                        }}
                    </small>
                </div>
                {move || calls.get().then(|| view! { <CallButton thread=thread on_notice=on_notice/> })}
                <button
                    type="button"
                    class="icon-button"
                    aria-label="Find in chat"
                    title="Find in chat"
                    aria-pressed=move || find_open.get().to_string()
                    on:click=move |_| find_open.update(|o| *o = !*o)
                >
                    <Icon name="search"/>
                </button>
                <button
                    type="button"
                    class="icon-button"
                    aria-label=move || if channel.get() { "Channel info" } else { "Chat info" }
                    aria-pressed=move || info.get().to_string()
                    title=move || if channel.get() { "Channel info" } else { "Chat info" }
                    on:click=move |_| { on_info.try_run(()); }
                >
                    <Icon name="info"/>
                </button>
                {move || (can_send.get() && has_thread.get() && !status.get()).then(|| view! {
                    <ActionMenu label=format!("Actions for {}", shown.get()) actions=Callback::new(move |_| chat_actions())>
                        <Icon name="more"/>
                    </ActionMenu>
                })}
                <button type="button" class="icon-button chat-close" aria-label="Close chat" on:click=move |_| { on_close.try_run(()); }>
                    <Icon name="close"/>
                </button>
            </header>
            {move || calls.get().then(|| view! { <CallBar thread=thread on_notice=on_notice/> })}
            {move || find_open.get().then(|| view! {
                <FindBar
                    query=find_query
                    match_count=Signal::derive(move || find_matches.with(Vec::len))
                    current_idx=find_idx
                    on_step=step_find
                    on_close=close_find
                />
            })}
            {move || (account_state.get() == "disconnected").then(|| view! {
                <div class="chat-banner slim" role="status">
                    <Icon name="alert"/>
                    <span><b>"Reconnecting\u{2026}"</b>{format!("Messages you send wait until {} answers.", service.get())}</span>
                </div>
            })}
            {move || {
                let state = account_state.get();
                (state == "loggedOut" || state == "failed").then(|| {
                    let heading = if state == "loggedOut" {
                        if discord.get() { "Discord signed Dar out".to_owned() } else { "WhatsApp unlinked Dar".to_owned() }
                    } else {
                        format!("{} stopped", service.get())
                    };
                    view! {
                        <div class="chat-banner slim is-error" role="status">
                            <Icon name="alert"/>
                            <span><b>{heading}</b>"Your history stays here, read-only. Link again to send and receive."</span>
                        </div>
                    }
                })
            }}
            <div class="chat-messages-wrap">
            <div
                class="chat-messages"
                node_ref=scroller
                role="log"
                aria-label=move || format!("Messages in {}", shown.get())
                aria-live="polite"
                on:scroll=move |_| {
                    if let Some(el) = scroller.get_untracked() {
                        let gap = el.scroll_height() - el.scroll_top() - el.client_height();
                        stick.set_value(gap < 80);
                        show_latest.set(gap > 120);
                        if el.scroll_top() < 200 {
                            load_older();
                        }
                    }
                }
            >
                {move || has_older.get().then(|| view! {
                    <div class="chat-more">
                        <button class="text-button" disabled=move || loading_older.get() on:click=move |_| load_older()>
                            {move || if loading_older.get() { "Loading\u{2026}" } else { "Load earlier messages" }}
                        </button>
                    </div>
                })}
                {move || show_ask_phone.get().then(|| view! {
                    <div class="chat-more">
                        {move || if asked.get() {
                            view! { <span class="chat-hint">"Asked your phone; earlier messages appear here as they arrive."</span> }.into_any()
                        } else {
                            view! { <button class="text-button" on:click=move |_| ask_phone()>"Get earlier messages from your phone"</button> }.into_any()
                        }}
                    </div>
                })}
                {move || show_discord_earlier.get().then(|| view! {
                    <div class="chat-more">
                        {move || if start.get() {
                            view! { <span class="chat-hint">{format!("This is the start of {}.", shown.get())}</span> }.into_any()
                        } else if can_send.get() && account_state.get() == "connected" {
                            view! {
                                <button class="text-button" disabled=move || loading_older.get() on:click=move |_| earlier()>
                                    {move || if loading_older.get() { "Loading\u{2026}" } else { "Load earlier messages from Discord" }}
                                </button>
                            }.into_any()
                        } else {
                            ().into_any()
                        }}
                    </div>
                })}
                {move || has_error.get().then(|| view! {
                    <div class="chat-empty" role="alert">
                        <h2>"This chat could not be opened"</h2>
                        <p>{error.get()}</p>
                        <button class="secondary-button" on:click=move |_| spawn_local(load())>"Retry"</button>
                    </div>
                })}
                {move || show_opening.get().then(|| view! { <p class="chat-empty" role="status">"Opening chat\u{2026}"</p> })}
                {move || show_empty.get().then(|| view! {
                    <div class="chat-empty">
                        <h2>{if status.get() { "No status updates" } else { "No messages yet" }}</h2>
                        <p>{if status.get() { "What your contacts share stays here for a day. Write something to share it with them.".into() } else if can_send.get() { format!("Say hello. Messages go out from {}.", account_name.get()) } else { "Messages from this chat appear here.".into() }}</p>
                    </div>
                })}
                <For
                    each=move || rows.get()
                    key=|row| {
                        use std::hash::{Hash, Hasher};
                        let mut h = std::collections::hash_map::DefaultHasher::new();
                        let m = &row.message;
                        m.id.hash(&mut h);
                        m.sender.hash(&mut h);
                        m.sender_name.hash(&mut h);
                        m.from_me.hash(&mut h);
                        m.at.to_bits().hash(&mut h);
                        m.kind.hash(&mut h);
                        m.text.hash(&mut h);
                        m.file_name.hash(&mut h);
                        m.quoted_id.hash(&mut h);
                        m.quoted_sender.hash(&mut h);
                        m.quoted_text.hash(&mut h);
                        m.status.hash(&mut h);
                        m.edited.hash(&mut h);
                        m.deleted.hash(&mut h);
                        for media in &m.files {
                            media.kind.hash(&mut h);
                            media.mime.hash(&mut h);
                            media.size.to_bits().hash(&mut h);
                            media.seconds.hash(&mut h);
                            media.width.hash(&mut h);
                            media.height.hash(&mut h);
                            media.state.hash(&mut h);
                            media.file_name.hash(&mut h);
                        }
                        m.reactions.len().hash(&mut h);
                        for r in &m.reactions {
                            r.emoji.hash(&mut h);
                            r.count.hash(&mut h);
                            r.mine.hash(&mut h);
                            r.names.hash(&mut h);
                        }
                        m.starred.hash(&mut h);
                        m.pinned.hash(&mut h);
                        if m.details != ChatDetails::default() {
                            format!("{:?}", m.details).hash(&mut h);
                        }
                        row.day.hash(&mut h);
                        row.new_here.hash(&mut h);
                        row.tail.hash(&mut h);
                        row.show_name.hash(&mut h);
                        row.can_change.hash(&mut h);
                        (m.message_id.clone(), h.finish())
                    }
                    let:row
                >
                    {
                        let m = row.message.clone();
                        let m_save = StoredValue::new(m.clone());
                        view! {
                            {row.day.clone().map(|day| view! { <div class="chat-day"><span>{day}</span></div> })}
                            {row.new_here.then(|| view! { <div class="chat-new-divider"><span>"New messages"</span></div> })}
                            <Bubble
                                thread_id=thread_id.get_value()
                                message=m
                                tail=row.tail
                                show_name=row.show_name
                                can_change=row.can_change
                                threads=threads.get_untracked()
                                platform=platform.get_untracked()
                                prefs=prefs
                                found_id=found
                                flash_id=flashed
                                on_save=on_save
                                on_act=Callback::new(move |what| on_act(m_save.get_value(), what))
                                on_jump_quote=jump_quote
                                on_open_lightbox=on_lightbox
                            />
                        }
                    }
                </For>
            </div>
            {move || show_latest.get().then(|| view! {
                <button
                    type="button"
                    class="chat-jump-latest"
                    aria-label="Jump to latest"
                    on:click=move |_| {
                        stick.set_value(true);
                        show_latest.set(false);
                        if let Some(el) = scroller.get_untracked() {
                            let opts = web_sys::ScrollToOptions::new();
                            opts.set_top(el.scroll_height() as f64);
                            opts.set_behavior(web_sys::ScrollBehavior::Smooth);
                            el.scroll_to_with_scroll_to_options(&opts);
                        }
                    }
                >
                    <Icon name="arrowDown"/>
                    <span>"Latest"</span>
                </button>
            })}
            </div>
            <Composer
                thread_id=thread_id.get_value()
                account_id=account.with_untracked(|a| a.id.clone())
                text=text
                carried=carried
                reply=reply
                editing=editing
                sending=sending
                name=name
                shown=shown
                discord=discord
                channel=channel
                group=Signal::derive(move || group.get() || channel.get())
                can_send=can_send
                prefs=prefs
                drafts=drafts
                input=input
                outbox=outbox
                recorder=recorder
                on_send=Callback::new(move |_| send())
                on_send_voice=Callback::new(move |_| send_voice())
                on_send_extra=send_extra
                on_notice=on_notice
            />
            {move || forwarding.get().map(|m| {
                let message_id = m.message_id.clone();
                view! {
                    <ForwardDialog
                        message=m
                        on_send=Callback::new(move |(mut body, told): (Value, Callback<Result<(), String>>)| {
                            body["messageId"] = Value::String(message_id.clone());
                            spawn_local(async move {
                                let sent = post("forward", body).await.map_err(|e| message_of(&e));
                                if sent.is_ok() {
                                    on_notice.try_run("Forwarded".into());
                                }
                                told.try_run(sent);
                                load().await;
                            });
                        })
                        on_close=Callback::new(move |_| forwarding.set(None))
                    />
                }
            })}
            {move || reacting.get().map(|m| {
                let m = StoredValue::new(m);
                view! {
                    <Dialog title="React" on_close=Callback::new(move |_| reacting.set(None))>
                        <div class="chat-dialog">
                            <Picker
                                thread_id=thread_id.get_value()
                                discord=discord.get_untracked()
                                only_emoji=true
                                on_pick=Callback::new(move |what: Picked| {
                                    let emoji = match what {
                                        Picked::Emoji(emoji) => emoji.to_owned(),
                                        Picked::Custom(r) => format!("{}:{}", r.name, r.id),
                                        _ => return,
                                    };
                                    reacting.set(None);
                                    react(m.get_value(), emoji, false);
                                })
                            />
                        </div>
                    </Dialog>
                }
            })}
            {move || confirm.get().map(|c| view! {
                <ConfirmAction confirm=c on_close=Callback::new(move |_| confirm.set(None))/>
            })}
        </section>
    }
}
