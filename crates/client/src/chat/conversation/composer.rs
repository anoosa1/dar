//! Message composer with per-thread draft preservation, emoji picker, reply/edit bar, and shortcuts.

use std::collections::BTreeMap;
use std::time::Duration;

use leptos::html;
use leptos::prelude::*;
use leptos::task::spawn_local;
use serde_json::json;
use wasm_bindgen::JsCast;

use super::super::{
    BASE, CHAT_LIMITS_DISCORD_TEXT, CHAT_LIMITS_TEXT, ChatCard, ChatDraft, ChatMessage, ChatPrefs,
    ChatRef, Presence, clock, picture_url, search_params,
};
use super::dialogs::{ContactDialog, LocationDialog, PollDialog, Send};
use super::files_from_list;
use super::format::first_link;
use super::mentions::{MentionList, Mentions};
use super::outbox::{FromFilesDialog, Outbox, OutboxStrip};
use super::picker::{Picked, Picker};
use super::recorder::{Recorder, Recording};
use crate::api;
use crate::icons::Icon;
use crate::markdown::{byte_index, utf16_len};
use crate::ui::{ActionMenu, MenuAction, document, listen};

/// What goes with the text: what it names, and the preview of its link.
#[derive(Clone, Copy)]
pub(super) struct Carried {
    pub refs: RwSignal<Vec<ChatRef>>,
    pub card: RwSignal<Option<ChatCard>>,
}

impl Carried {
    pub fn new() -> Self {
        Self {
            refs: RwSignal::new(Vec::new()),
            card: RwSignal::new(None),
        }
    }

    /// Those that the text still names.
    pub fn refs_in(self, text: &str) -> Vec<ChatRef> {
        self.refs.with_untracked(|l| {
            l.iter()
                .filter(|r| text.contains(&r.token()))
                .cloned()
                .collect()
        })
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Extra {
    Poll,
    Location,
    Contact,
}

/// Conversation composer with per-thread drafts, files, voice notes, emoji popover, reply/edit bar,
/// and keyboard shortcuts.
#[component]
pub(super) fn Composer(
    thread_id: String,
    account_id: String,
    text: RwSignal<String>,
    carried: Carried,
    reply: RwSignal<Option<ChatMessage>>,
    editing: RwSignal<Option<ChatMessage>>,
    sending: RwSignal<bool>,
    #[prop(into)] name: Signal<String>,
    #[prop(into)] shown: Signal<String>,
    #[prop(into)] discord: Signal<bool>,
    #[prop(into)] channel: Signal<bool>,
    /// More than one other person reads along, so naming someone makes sense.
    #[prop(into)]
    group: Signal<bool>,
    #[prop(into)] can_send: Signal<bool>,
    #[prop(into)] prefs: Signal<ChatPrefs>,
    drafts: RwSignal<BTreeMap<String, ChatDraft>>,
    input: NodeRef<html::Textarea>,
    outbox: Outbox,
    recorder: Recorder,
    on_send: Callback<()>,
    on_send_voice: Callback<()>,
    /// Sends something other than the text.
    on_send_extra: Send,
    on_notice: Callback<String>,
) -> impl IntoView {
    let media_input = NodeRef::<html::Input>::new();
    let file_input = NodeRef::<html::Input>::new();
    let from_files = RwSignal::new(false);
    let extra: RwSignal<Option<Extra>> = RwSignal::new(None);
    let recording = Memo::new(move |_| recorder.state.get() != Recording::Off);
    let is_editing = Memo::new(move |_| editing.with(Option::is_some));
    // With nothing to send, the send button is a microphone.
    let can_speak = Memo::new(move |_| {
        !is_editing.get() && outbox.is_empty() && text.with(|t| t.trim().is_empty())
    });
    let choose = |field: NodeRef<html::Input>| {
        if let Some(el) = field.get_untracked() {
            el.click();
        }
    };
    let attach = move |_: ()| {
        let mut items = vec![
            MenuAction::new("Photos and videos", "image").run(move || choose(media_input)),
            MenuAction::new("File", "file").run(move || choose(file_input)),
            MenuAction::new("From Dar's Files\u{2026}", "folder").run(move || from_files.set(true)),
        ];
        if !discord.get_untracked() {
            items[1].hint = Some("Sent as it is, photos too");
        }
        items.push(
            MenuAction::new("Poll", "checklist")
                .separator()
                .run(move || extra.set(Some(Extra::Poll))),
        );
        if !discord.get_untracked() {
            items.push(
                MenuAction::new("Location", "location")
                    .run(move || extra.set(Some(Extra::Location))),
            );
            items.push(
                MenuAction::new("Contact", "user").run(move || extra.set(Some(Extra::Contact))),
            );
        }
        items
    };
    let chosen = move |field: NodeRef<html::Input>, wish: &'static str| {
        if let Some(el) = field.get_untracked() {
            outbox.add(files_from_list(el.files()), wish);
            el.set_value("");
        }
        if let Some(el) = input.get_untracked() {
            let _ = el.focus();
        }
    };
    let thread_sv = StoredValue::new(thread_id);
    let speak = move |_| {
        recorder.start(Callback::new(move |_| {
            on_notice.try_run("The browser did not allow the microphone.".to_owned());
        }));
    };
    let presence = expect_context::<Presence>();
    Effect::new(move |before: Option<bool>| {
        let on = recorder.state.get() == Recording::On;
        if on {
            let tell = move || presence.records(&thread_sv.get_value());
            tell();
            if let Ok(timer) = set_interval_with_handle(tell, Duration::from_secs(4)) {
                on_cleanup(move || timer.clear());
            }
        } else if before == Some(true) {
            presence.rests();
        }
        on
    });
    let emoji_open = RwSignal::new(false);
    let compose_ref = NodeRef::<html::Form>::new();
    let account_id = StoredValue::new(account_id);
    let mentions = Mentions::new(thread_sv);
    let restore_draft = move || {
        let draft = thread_sv
            .with_value(|id| drafts.with_untracked(|d| d.get(id).cloned().unwrap_or_default()));
        carried.refs.set(draft.refs);
        text.set(draft.text);
    };
    let keep_draft = move || {
        if editing.with_untracked(Option::is_some) {
            return;
        }
        let draft = ChatDraft {
            text: text.get_untracked(),
            refs: text.with_untracked(|t| carried.refs_in(t)),
        };
        drafts.update(|d| {
            if draft.text.is_empty() {
                d.remove(&thread_sv.get_value());
            } else {
                d.insert(thread_sv.get_value(), draft);
            }
        });
    };
    if editing.with_untracked(Option::is_none) {
        restore_draft();
    }

    // WhatsApp leaves it to the sender to describe a link; Discord does that itself.
    let link = Memo::new(move |_| {
        if discord.get() || is_editing.get() || !outbox.is_empty() {
            return String::new();
        }
        text.with(|t| first_link(t).unwrap_or_default().to_owned())
    });
    let refused = RwSignal::new(String::new());
    Effect::new(move |_| {
        let url = link.get();
        carried.card.set(None);
        if url.is_empty() || refused.with(|r| *r == url) {
            return;
        }
        set_timeout(
            move || {
                if link.try_get_untracked().as_ref() != Some(&url) {
                    return;
                }
                spawn_local(async move {
                    #[derive(serde::Deserialize)]
                    struct Preview {
                        card: Option<ChatCard>,
                    }
                    let found = api::get::<Preview>(&format!(
                        "{BASE}/preview?{}",
                        search_params(&[("url", &url)])
                    ))
                    .await;
                    if link.try_get_untracked().as_ref() == Some(&url)
                        && refused.with_untracked(|r| *r != url)
                        && let Ok(Preview { card: Some(card) }) = found
                    {
                        carried.card.set(Some(ChatCard { url, ..card }));
                    }
                });
            },
            Duration::from_millis(500),
        );
    });

    Effect::new(move |_| {
        if !emoji_open.get() {
            return;
        }
        listen(&document(), "pointerdown", false, move |ev| {
            let target = ev
                .target()
                .and_then(|t| t.dyn_into::<web_sys::Node>().ok());
            if let Some(root) = compose_ref.get_untracked()
                && !root.contains(target.as_ref())
            {
                emoji_open.set(false);
            }
        });
    });

    let selection = move || {
        let caret =
            |at: Option<u32>| text.with_untracked(|t| at.map_or(t.len(), |at| byte_index(t, at)));
        let el = input.get_untracked();
        let start = caret(el.as_ref().and_then(|e| e.selection_start().ok().flatten()));
        let end = caret(el.as_ref().and_then(|e| e.selection_end().ok().flatten()));
        (start.min(end), start.max(end))
    };
    // Puts something in the text in place of a part of it, with the caret after it.
    let put = move |(start, end): (usize, usize), new: &str| {
        let current = text.get_untracked();
        let (Some(before), Some(after)) = (current.get(..start), current.get(end..)) else {
            return;
        };
        let caret = utf16_len(before) + utf16_len(new);
        text.set(format!("{before}{new}{after}"));
        keep_draft();
        if let Some(el) = input.get_untracked() {
            let _ = el.focus();
            let _ = el.set_selection_range(caret, caret);
        }
    };
    let name_it = move |r: &ChatRef| {
        carried.refs.update(|l| {
            // Two people of one name can't both be meant by it; the later one is.
            l.retain(|o| o.token() != r.token());
            l.push(r.clone());
        });
    };
    let take_mention = move |index: usize| {
        if let Some((span, chosen)) = mentions.take(index) {
            name_it(&chosen);
            put(span, &format!("{} ", chosen.token()));
        }
    };
    let picked = move |what: Picked| {
        emoji_open.set(false);
        let extra = match what {
            Picked::Emoji(emoji) => return put(selection(), emoji),
            Picked::Custom(emoji) => {
                name_it(&emoji);
                return put(selection(), &format!("{} ", emoji.token()));
            }
            Picked::Sticker(sticker) => json!({ "text": "", "sticker": sticker }),
            Picked::Gif(url) => json!({ "text": url }),
        };
        let told = Callback::new(move |result: Result<(), String>| {
            if let Err(why) = result {
                on_notice.try_run(why);
            }
        });
        on_send_extra.try_run((extra, told));
        if let Some(el) = input.get_untracked() {
            let _ = el.focus();
        }
    };
    let has_mentions = Memo::new(move |_| !mentions.items.with(Vec::is_empty));

    let keys = move |event: web_sys::KeyboardEvent| {
        if has_mentions.get_untracked() && !event.is_composing() {
            let handled = match event.key().as_str() {
                "ArrowDown" => {
                    mentions.step(1);
                    true
                }
                "ArrowUp" => {
                    mentions.step(-1);
                    true
                }
                "Enter" | "Tab" if !event.shift_key() => {
                    take_mention(mentions.at.get_untracked());
                    true
                }
                "Escape" => {
                    mentions.close();
                    true
                }
                _ => false,
            };
            if handled {
                event.prevent_default();
                event.stop_propagation();
                return;
            }
        }
        if event.key() == "Enter" && !event.is_composing() {
            let should_send = if prefs.get_untracked().send_on_mod() {
                event.ctrl_key() || event.meta_key()
            } else {
                !event.shift_key()
            };
            if should_send {
                event.prevent_default();
                on_send.try_run(());
                return;
            }
        }
        if event.key() == "Escape" {
            if emoji_open.get_untracked() {
                event.prevent_default();
                event.stop_propagation();
                emoji_open.set(false);
            } else if reply.with_untracked(Option::is_some) || editing.with_untracked(Option::is_some) {
                event.prevent_default();
                reply.set(None);
                if editing.with_untracked(Option::is_some) {
                    editing.set(None);
                    restore_draft();
                }
            }
        }
    };

    view! {
        <form
            node_ref=compose_ref
            class="chat-composer"
            on:submit=move |event: web_sys::SubmitEvent| {
                event.prevent_default();
                on_send.try_run(());
            }
        >
            {move || reply.get().map(|r| {
                let who = if r.from_me {
                    "yourself".to_owned()
                } else if !r.sender_name.is_empty() {
                    r.sender_name.clone()
                } else {
                    name.get_untracked()
                };
                let body = r.summary();
                view! {
                    <div class="chat-reply-bar">
                        <div><b>{format!("Replying to {who}")}</b><span>{body}</span></div>
                        <button type="button" class="icon-button" aria-label="Cancel reply" on:click=move |_| reply.set(None)>
                            <Icon name="close"/>
                        </button>
                    </div>
                }
            })}
            {move || editing.get().map(|e| {
                view! {
                    <div class="chat-reply-bar">
                        <div><b>"Editing message"</b><span>{e.text.clone()}</span></div>
                        <button
                            type="button"
                            class="icon-button"
                            aria-label="Cancel editing"
                            on:click=move |_| {
                                editing.set(None);
                                restore_draft();
                            }
                        >
                            <Icon name="close"/>
                        </button>
                    </div>
                }
            })}
            {move || carried.card.get().map(|card| {
                let url = card.url.clone();
                let shown = if card.title.is_empty() { card.url.clone() } else { card.title.clone() };
                view! {
                    <div class="chat-reply-bar chat-link-bar">
                        {card.picture.then(|| view! { <img src=picture_url(&[("preview", &card.url)]) alt=""/> })}
                        <div><b>{shown}</b><span>{if card.text.is_empty() { card.site.clone() } else { card.text.clone() }}</span></div>
                        <button type="button" class="icon-button" aria-label="Send without the preview" title="Send without the preview" on:click=move |_| refused.set(url.clone())>
                            <Icon name="close"/>
                        </button>
                    </div>
                }
            })}
            <Show when=move || !outbox.is_empty()>
                <OutboxStrip outbox=outbox/>
            </Show>
            <input node_ref=media_input type="file" accept="image/*,video/*" multiple hidden aria-label="Choose photos and videos" on:change=move |_| chosen(media_input, "")/>
            <input node_ref=file_input type="file" multiple hidden aria-label="Choose files" on:change=move |_| chosen(file_input, if discord.get_untracked() { "" } else { "file" })/>
            {move || from_files.get().then(|| view! {
                <FromFilesDialog outbox=outbox on_close=Callback::new(move |_| from_files.set(false))/>
            })}
            <Show when=move || emoji_open.get() && prefs.get().show_emoji && can_send.get()>
                <div class="chat-emoji-pop" role="group" aria-label="Emoji picker">
                    <Picker thread_id=thread_sv.get_value() discord=discord.get_untracked() on_pick=Callback::new(picked)/>
                </div>
            </Show>
            <Show when=move || has_mentions.get()>
                <MentionList mentions=mentions on_take=Callback::new(take_mention)/>
            </Show>
            <Show when=move || recording.get()>
                <div class="chat-compose-box is-recording" role="group" aria-label="Recording a voice message">
                    <button type="button" class="icon-button chat-emoji-trigger" aria-label="Discard recording" title="Discard recording" on:click=move |_| recorder.cancel()>
                        <Icon name="trash"/>
                    </button>
                    <span class="chat-recording" role="status">
                        <i aria-hidden="true"></i>
                        {move || if recorder.state.get() == Recording::Asking {
                            "Waiting for the microphone\u{2026}".to_owned()
                        } else {
                            format!("Recording {}", clock(recorder.seconds.get()))
                        }}
                    </span>
                    <button type="button" class="chat-send" aria-label="Send voice message" disabled=move || recorder.state.get() != Recording::On || sending.get() on:click=move |_| { on_send_voice.try_run(()); }>
                        <Icon name="send"/>
                    </button>
                </div>
            </Show>
            <div class="chat-compose-box" hidden=move || recording.get()>
                {move || (can_send.get() && !is_editing.get()).then(|| view! {
                    <ActionMenu label="Attach" class="chat-attach" align_start=true actions=Callback::new(attach)>
                        <Icon name="plus"/>
                    </ActionMenu>
                })}
                {move || prefs.get().show_emoji.then(|| view! {
                    <button
                        type="button"
                        class="icon-button chat-emoji-trigger"
                        aria-label="Insert emoji"
                        title="Insert emoji"
                        aria-expanded=move || emoji_open.get().to_string()
                        disabled=move || !can_send.get()
                        on:click=move |_| emoji_open.update(|o| *o = !*o)
                    >
                        <Icon name="smile"/>
                    </button>
                })}
                <textarea
                    node_ref=input
                    rows="1"
                    prop:value=move || text.get()
                    maxlength=move || if discord.get() { CHAT_LIMITS_DISCORD_TEXT } else { CHAT_LIMITS_TEXT }
                    disabled=move || !can_send.get()
                    aria-label=move || format!("Message {}", shown.get())
                    placeholder=move || {
                        if !can_send.get() {
                            "Link again to send messages".to_owned()
                        } else if discord.get() {
                            format!(
                                "Message {}",
                                if channel.get() {
                                    shown.get()
                                } else {
                                    format!("@{}", name.get())
                                }
                            )
                        } else {
                            "Message".into()
                        }
                    }
                    on:input=move |event| {
                        let value = event_target_value(&event);
                        text.set(value.clone());
                        keep_draft();
                        if !is_editing.get_untracked() {
                            presence.writes(&thread_sv.get_value(), value.trim().is_empty());
                        }
                        if group.get_untracked() {
                            mentions.typed(&value, selection().1, discord.get_untracked());
                        }
                    }
                    on:blur=move |_| mentions.close()
                    aria-autocomplete="list"
                    aria-controls="chat-mentions"
                    aria-activedescendant=move || has_mentions.get().then(|| format!("chat-mention-{}", mentions.at.get()))
                    on:keydown=keys
                    on:paste=move |event: web_sys::ClipboardEvent| {
                        let pasted = files_from_list(event.clipboard_data().and_then(|d| d.files()));
                        if !pasted.is_empty() && !is_editing.get_untracked() {
                            event.prevent_default();
                            outbox.add(pasted, "");
                        }
                    }
                ></textarea>
                {move || discord.get().then(|| {
                    let count = text.with(|t| t.chars().count());
                    let class = if count >= CHAT_LIMITS_DISCORD_TEXT {
                        "chat-char-count is-over"
                    } else if count >= CHAT_LIMITS_DISCORD_TEXT * 9 / 10 {
                        "chat-char-count is-near"
                    } else {
                        "chat-char-count"
                    };
                    view! {
                        <span class=class>
                            {format!("{count} / {CHAT_LIMITS_DISCORD_TEXT}")}
                        </span>
                    }
                })}
                {move || can_speak.get().then(|| view! {
                    <button type="button" class="chat-send" aria-label="Record voice message" title="Record voice message" disabled=move || !can_send.get() || sending.get() on:click=speak>
                        <Icon name="mic"/>
                    </button>
                })}
                <button
                    type="submit"
                    class="chat-send"
                    hidden=move || can_speak.get()
                    aria-label=move || if editing.with(Option::is_some) { "Save edit" } else { "Send" }
                    disabled=move || {
                        !can_send.get()
                            || sending.get()
                            || if is_editing.get() {
                                text.with(|t| t.trim().is_empty())
                            } else {
                                can_speak.get() || !outbox.is_ready()
                            }
                    }
                >
                    <Icon name=Signal::derive(move || if editing.with(Option::is_some) { "check" } else { "send" })/>
                </button>
            </div>
        </form>
        {move || extra.get().map(|what| {
            let close = Callback::new(move |_| extra.set(None));
            match what {
                Extra::Poll => view! { <PollDialog discord=discord.get_untracked() on_send=on_send_extra on_close=close/> }.into_any(),
                Extra::Location => view! { <LocationDialog on_send=on_send_extra on_close=close/> }.into_any(),
                Extra::Contact => view! { <ContactDialog account_id=account_id.get_value() on_send=on_send_extra on_close=close/> }.into_any(),
            }
        })}
    }
}
