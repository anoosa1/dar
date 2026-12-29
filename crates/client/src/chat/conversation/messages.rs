//! Message bubbles, flat Discord rows, inline attachments, hover quick actions, and reactions.

use leptos::prelude::*;

use super::super::{
    CHAT_QUICK_REACTIONS, ChatAvatar, ChatFile, ChatMedia, ChatMessage, ChatPrefs, Face,
    LightboxItem, Ticks, account_of, clock, custom_emoji, emoji_label, fit, iso, kind_icon,
    kind_label, media_url, now, phone_of, platform_name,
};
use super::cards::{CardView, Of, PeopleView, PlaceView, PollView, only_names_picture};
use super::format::{CustomEmoji, Style, render_message_text};
use super::voice_note::VoiceNotePlayer;
use crate::api::format_bytes;
use crate::dates::{local_date_time, local_time};
use crate::files::types::FileTile;
use crate::icons::Icon;
use crate::pim::avatar_hue;
use crate::ui::{ActionMenu, MenuAction};

/// WhatsApp lets senders edit a message for a short while after sending it.
const EDIT_WINDOW: f64 = 15.0 * 60_000.0;

/// How long WhatsApp keeps a pin.
const PIN_CHOICES: [(&str, u32); 3] = [
    ("For 24 hours", 86_400),
    ("For 7 days", 604_800),
    ("For 30 days", 2_592_000),
];

/// What someone does with a message.
#[derive(Clone, Debug)]
pub(super) enum Act {
    Reply,
    Copy,
    /// An emoji, and whether it is taken away again.
    React(String, bool),
    /// Choose any emoji to react with.
    ReactMore,
    /// Shows who a person on Discord is.
    Profile(String),
    /// Begins a thread below the message.
    Thread,
    Forward,
    Star(bool),
    /// For how many seconds; none takes the pin away.
    Pin(Option<u32>),
    Vote(Vec<String>),
    /// Opens a chat with a number from a contact.
    Message(String),
    Edit,
    Revoke,
    DeleteForMe,
    Retry,
    Discard,
}

#[component]
pub(super) fn Bubble(
    thread_id: String,
    message: ChatMessage,
    tail: bool,
    show_name: bool,
    can_change: bool,
    /// Messages here can have a thread.
    threads: bool,
    platform: String,
    prefs: Signal<ChatPrefs>,
    found_id: RwSignal<String>,
    flash_id: RwSignal<String>,
    on_save: Callback<ChatFile>,
    on_act: Callback<Act>,
    on_jump_quote: Callback<String>,
    on_open_lightbox: Callback<LightboxItem>,
) -> impl IntoView {
    let m = message;
    let label = if m.kind != "text" {
        kind_label(&m.kind)
    } else {
        ""
    };
    let icon = kind_icon(&m.kind);
    let discord = platform == "discord";
    let files: Vec<(String, ChatFile)> = m
        .files
        .iter()
        .enumerate()
        .filter(|(_, media)| media.state != "expired")
        .map(|(i, _)| {
            let url = media_url(&thread_id, &m.message_id, i);
            (format!("{url}&download=1"), m.file(i, &platform))
        })
        .collect();
    let mine = m
        .reactions
        .iter()
        .find(|r| r.mine)
        .map(|r| r.emoji.clone())
        .unwrap_or_default();
    let live = m.status != "pending" && m.status != "failed";
    // WhatsApp keeps one reaction per person; Discord allows several, each toggled on its own.
    let reactions = StoredValue::new(m.reactions.clone());
    let mine_sv = StoredValue::new(mine.clone());
    let act = move |what: Act| {
        on_act.try_run(what);
    };
    let details = m.details.clone();
    let (starred, pinned) = (m.starred, m.pinned);
    let passable = live
        && m.kind != "unsupported"
        && (!m.text.is_empty() || !m.files.is_empty() || !details.cards.is_empty());
    let editable = m.from_me
        && details.forwarded == 0
        && matches!(m.kind.as_str(), "text" | "image" | "video" | "document");
    let actions = {
        let (files, mine, deleted, text, from_me, at) =
            (files, mine, m.deleted, m.text.clone(), m.from_me, m.at);
        move || -> Vec<MenuAction> {
            if deleted {
                return vec![
                    MenuAction::new("Delete from Dar\u{2026}", "trash")
                        .danger()
                        .run(move || act(Act::DeleteForMe)),
                ];
            }
            let mut actions = Vec::new();
            if can_change && live {
                let mut react_items: Vec<MenuAction> = if discord {
                    CHAT_QUICK_REACTIONS
                        .iter()
                        .map(|emoji| {
                            let emoji = (*emoji).to_owned();
                            let on = reactions
                                .with_value(|r| r.iter().any(|r| r.emoji == emoji && r.mine));
                            MenuAction::plain(emoji.clone())
                                .current(on)
                                .run(move || act(Act::React(emoji.clone(), on)))
                        })
                        .collect()
                } else {
                    let mut items: Vec<MenuAction> = CHAT_QUICK_REACTIONS
                        .iter()
                        .map(|emoji| {
                            let emoji = (*emoji).to_owned();
                            let is_mine = emoji == mine;
                            MenuAction::plain(emoji.clone())
                                .current(is_mine)
                                .run(move || {
                                    let emoji = if is_mine {
                                        String::new()
                                    } else {
                                        emoji.clone()
                                    };
                                    act(Act::React(emoji, false));
                                })
                        })
                        .collect();
                    if !mine.is_empty() {
                        items.push(
                            MenuAction::new("Remove reaction", "close")
                                .separator()
                                .run(move || act(Act::React(String::new(), false))),
                        );
                    }
                    items
                };
                react_items.push(
                    MenuAction::new("More\u{2026}", "smile")
                        .separator()
                        .run(move || act(Act::ReactMore)),
                );
                actions.push(MenuAction::new("React", "star").items(react_items));
                actions.push(MenuAction::new("Reply", "reply").run(move || act(Act::Reply)));
                if threads {
                    actions.push(
                        MenuAction::new("New thread\u{2026}", "chat").run(move || act(Act::Thread)),
                    );
                }
            }
            if passable {
                actions.push(
                    MenuAction::new("Forward\u{2026}", "forward").run(move || act(Act::Forward)),
                );
            }
            if !text.is_empty() {
                actions.push(MenuAction::new("Copy text", "copy").run(move || act(Act::Copy)));
            }
            if can_change && live && editable && (discord || now() - at < EDIT_WINDOW) {
                actions.push(MenuAction::new("Edit", "pencil").run(move || act(Act::Edit)));
            }
            if can_change && live {
                actions.push(
                    MenuAction::new(if starred { "Unstar" } else { "Star" }, "star")
                        .run(move || act(Act::Star(!starred))),
                );
                actions.push(if pinned {
                    MenuAction::new("Unpin", "pin").run(move || act(Act::Pin(None)))
                } else if discord {
                    MenuAction::new("Pin", "pin").run(move || act(Act::Pin(Some(604_800))))
                } else {
                    MenuAction::new("Pin", "pin").items(
                        PIN_CHOICES
                            .into_iter()
                            .map(|(label, seconds)| {
                                MenuAction::plain(label).run(move || act(Act::Pin(Some(seconds))))
                            })
                            .collect(),
                    )
                });
            }
            let download =
                |label: &str, url: &str| MenuAction::new(label, "download").href(url).download();
            let save = |label: &str, file: &ChatFile| {
                let file = file.clone();
                MenuAction::new(label, "folder").run(move || {
                    on_save.try_run(file.clone());
                })
            };
            if let [(url, file)] = files.as_slice() {
                actions.push(download("Download", url).separator());
                actions.push(save("Save to Files\u{2026}", file));
            } else if !files.is_empty() {
                let each = files.iter();
                actions.push(
                    MenuAction::new("Download", "download")
                        .items(
                            each.clone()
                                .map(|(url, f)| download(&f.name, url))
                                .collect(),
                        )
                        .separator(),
                );
                actions.push(
                    MenuAction::new("Save to Files\u{2026}", "folder")
                        .items(each.map(|(_, f)| save(&f.name, f)).collect()),
                );
            }
            let revoke = can_change && live && from_me;
            if revoke {
                actions.push(
                    MenuAction::new("Delete for everyone\u{2026}", "trash")
                        .danger()
                        .separator()
                        .run(move || act(Act::Revoke)),
                );
            }
            let mut delete = MenuAction::new("Delete from Dar\u{2026}", "trash").danger();
            if !revoke {
                delete = delete.separator();
            }
            actions.push(delete.run(move || act(Act::DeleteForMe)));
            actions
        }
    };
    let photo = !m.deleted && m.files.first().is_some_and(is_shown_photo);
    let who = if m.from_me && discord {
        "You".to_owned()
    } else if !m.sender_name.is_empty() {
        m.sender_name.clone()
    } else {
        Some(phone_of(&m.sender))
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| "Unknown".into())
    };
    let time_text = local_time(m.at, &[("hour", "numeric"), ("minute", "2-digit")]);
    let time_title = local_date_time(m.at, &[("dateStyle", "medium"), ("timeStyle", "short")]);
    let at_iso = iso(m.at);
    let msg_id_for_class = m.message_id.clone();
    let failed = m.status == "failed";
    let from_me = m.from_me;
    let class = move || {
        let found = found_id.with(|f| !f.is_empty() && f == &msg_id_for_class);
        let flashed = flash_id.with(|f| !f.is_empty() && f == &msg_id_for_class);
        format!(
            "chat-message {}{}{}{}{}{}",
            if from_me { "is-out" } else { "is-in" },
            if tail { " is-tail" } else { "" },
            if show_name { " is-first" } else { "" },
            if failed { " is-failed" } else { "" },
            if found { " is-found" } else { "" },
            if flashed { " is-flash" } else { "" },
        )
    };
    let reactions_view = (!m.reactions.is_empty()).then(|| {
        view! {
            <div class="chat-reactions">
                {m.reactions.iter().map(|r| {
                    let who = if discord {
                        if r.mine {
                            if r.count > 1 {
                                format!("You and {} other{}", r.count - 1, if r.count > 2 { "s" } else { "" })
                            } else {
                                "You".into()
                            }
                        } else {
                            String::new()
                        }
                    } else {
                        let names = if r.mine {
                            std::iter::once("You".to_owned())
                                .chain(r.names.iter().cloned())
                                .collect::<Vec<_>>()
                                .join(", ")
                        } else {
                            r.names.join(", ")
                        };
                        let others = r.count as usize > r.names.len() + usize::from(r.mine);
                        format!("{names}{}", if others { " and others" } else { "" })
                    };
                    let shown = emoji_label(&r.emoji);
                    let custom = custom_emoji(&r.emoji);
                    let (name, reacted) = (shown.clone(), move || match &custom {
                        Some(emoji) => view! { <CustomEmoji emoji=emoji.clone()/> }.into_any(),
                        None => shown.clone().into_any(),
                    });
                    let count = r.count;
                    let class = if r.mine { "is-mine" } else { "" };
                    if can_change && live {
                        let (emoji, is_mine) = (r.emoji.clone(), r.mine);
                        let aria = format!(
                            "{name} {count}{}. {}",
                            if who.is_empty() { String::new() } else { format!(", {who}") },
                            if is_mine {
                                "Remove your reaction".to_owned()
                            } else {
                                format!("React with {name}")
                            }
                        );
                        view! {
                            <button
                                type="button"
                                class=class
                                aria-pressed=is_mine.to_string()
                                title=who
                                aria-label=aria
                                on:click=move |_| {
                                    if discord {
                                        act(Act::React(emoji.clone(), is_mine));
                                    } else {
                                        act(Act::React(if is_mine { String::new() } else { emoji.clone() }, false));
                                    }
                                }
                            >
                                {reacted()}{(count > 1).then(|| view! { <small>{count}</small> })}
                            </button>
                        }.into_any()
                    } else {
                        view! {
                            <span class=class title=who>
                                {reacted()}{(count > 1).then(|| view! { <small>{count}</small> })}
                            </span>
                        }.into_any()
                    }
                }).collect_view()}
            </div>
        }
    });
    let text_for_body = m.text.clone();
    let body = if m.deleted {
        view! {
            <span class="chat-text is-deleted"><Icon name="close"/>"This message was deleted"</span>
        }
        .into_any()
    } else {
        let media = if !m.files.is_empty() {
            // Several photos make a grid; everything else is one below the other.
            let photos = m.files.iter().filter(|f| is_shown_photo(f)).count();
            let show = |tile: bool| {
                m.files
                    .iter()
                    .enumerate()
                    .filter(|(_, f)| (photos > 1 && is_shown_photo(f)) == tile)
                    .map(|(i, media)| {
                        view! {
                            <MediaView
                                url=media_url(&thread_id, &m.message_id, i)
                                media=media.clone()
                                file=m.file(i, &platform)
                                tile=tile
                                caption=m.text.clone()
                                platform=platform.clone()
                                sender=who.clone()
                                time_title=time_title.clone()
                                on_open_lightbox=on_open_lightbox
                            />
                        }
                    })
                    .collect_view()
            };
            let grid =
                (photos > 1).then(|| view! { <div class="chat-photo-grid">{show(true)}</div> });
            let rest = show(false);
            Some(view! { {grid}{rest} }.into_any())
        } else if details.poll.is_some() || details.place.is_some() || !details.people.is_empty() {
            None
        } else if !label.is_empty() {
            let text = if m.kind == "document" && !m.file_name.is_empty() {
                m.file_name.clone()
            } else {
                label.to_owned()
            };
            Some(
                view! { <span class="chat-media"><Icon name=icon.unwrap_or("file")/>{text}</span> }
                    .into_any(),
            )
        } else {
            None
        };
        let of = Of {
            thread_id: thread_id.clone(),
            message_id: m.message_id.clone(),
            sender: who.clone(),
            time: time_title.clone(),
        };
        // A place and contacts say themselves what their text says.
        let told = details.place.is_some()
            || !details.people.is_empty()
            || only_names_picture(&text_for_body, &details.cards);
        let refs = details.refs.clone();
        let place = details.place.clone().map(|place| {
            view! { <PlaceView of=of.clone() name=text_for_body.clone() place=place/> }
        });
        let people = (!details.people.is_empty()).then(|| {
            let on_message =
                (can_change && !discord).then(|| Callback::new(move |n| act(Act::Message(n))));
            view! { <PeopleView people=details.people.clone() on_message=on_message/> }
        });
        let text_view = (!told && !text_for_body.is_empty()).then(move || {
            view! {
                <span class="chat-text">
                    {move || render_message_text(
                        &text_for_body,
                        &Style::new(prefs.get().format_markdown, discord, &refs),
                    )}
                </span>
            }
        });
        let poll = details.poll.clone().map(|poll| {
            view! {
                <PollView
                    poll=poll
                    discord=discord
                    can_vote=can_change && live
                    on_vote=Callback::new(move |ids| act(Act::Vote(ids)))
                />
            }
        });
        let cards = details
            .cards
            .iter()
            .enumerate()
            .map(|(i, card)| {
                view! { <CardView of=of.clone() index=i card=card.clone() on_open_lightbox=on_open_lightbox/> }
            })
            .collect_view();
        view! { {media}{place}{people}{text_view}{poll}{cards} }.into_any()
    };

    let quick_react = move |emoji: &'static str| {
        if discord {
            let already = reactions.with_value(|r| r.iter().any(|r| r.emoji == emoji && r.mine));
            act(Act::React(emoji.to_owned(), already));
        } else if mine_sv.with_value(|m| m == emoji) {
            act(Act::React(String::new(), false));
        } else {
            act(Act::React(emoji.to_owned(), false));
        }
    };
    let quick_actions = (!m.deleted && can_change && live).then(|| {
        view! {
            <div class="chat-quick-actions">
                <button
                    type="button"
                    class="chat-quick-btn"
                    aria-label="Quick react thumbs up"
                    title="React \u{1f44d}"
                    on:click=move |_| quick_react("\u{1f44d}")
                >
                    "\u{1f44d}"
                </button>
                <button
                    type="button"
                    class="chat-quick-btn"
                    aria-label="Quick react heart"
                    title="React \u{2764}\u{fe0f}"
                    on:click=move |_| quick_react("\u{2764}\u{fe0f}")
                >
                    "\u{2764}\u{fe0f}"
                </button>
                <button
                    type="button"
                    class="chat-quick-btn"
                    aria-label="Quick reply"
                    title="Reply"
                    on:click=move |_| act(Act::Reply)
                >
                    <Icon name="reply"/>
                </button>
            </div>
        }
    });

    view! {
        <div data-message=m.message_id.clone() class=class>
            {show_name.then(|| view! {
                <span class="chat-message-avatar"><ChatAvatar name=who.clone() group=false size=if discord { "is-small" } else { "is-tiny" } face=Face::person(account_of(&m.id), &m.sender)/></span>
            })}
            <div class="chat-line">
                <div class=if photo { "chat-bubble has-photo" } else { "chat-bubble" }>
                    {show_name.then(|| view! {
                        <span class=format!("chat-sender {}", avatar_hue(&m.sender))>
                            {if discord {
                                let (person, name) = (m.sender.clone(), who.clone());
                                view! { <button type="button" class="chat-sender-name" title="Profile" on:click=move |_| act(Act::Profile(person.clone()))>{name}</button> }.into_any()
                            } else {
                                who.clone().into_any()
                            }}
                            {discord.then(|| view! {
                                <time class="chat-sender-time" datetime=at_iso.clone()>{time_text.clone()}</time>
                            })}
                        </span>
                    })}
                    {(details.forwarded > 0 && !m.deleted).then(|| view! {
                        <small class="chat-forwarded">
                            <Icon name="forward"/>
                            {if details.forwarded > 4 { "Forwarded many times" } else { "Forwarded" }}
                        </small>
                    })}
                    {(!m.quoted_id.is_empty()).then(|| {
                        let qid = m.quoted_id.clone();
                        view! {
                            <button type="button" class="chat-quote" on:click=move |_| { on_jump_quote.try_run(qid.clone()); }>
                                <b>{if m.quoted_sender.is_empty() { "Message".to_owned() } else { m.quoted_sender.clone() }}</b>
                                <span>{if m.quoted_text.is_empty() { "Message".to_owned() } else { m.quoted_text.clone() }}</span>
                            </button>
                        }
                    })}
                    {body}
                    {(discord && m.edited && !m.deleted).then(|| view! {
                        <small class="chat-edited">"(edited)"</small>
                    })}
                    <span class="chat-meta">
                        {(pinned && !m.deleted).then(|| view! { <span class="chat-mark" title="Pinned"><Icon name="pin"/><span class="sr-only">"Pinned"</span></span> })}
                        {(starred && !m.deleted).then(|| view! { <span class="chat-mark" title="Starred"><Icon name="star"/><span class="sr-only">"Starred"</span></span> })}
                        {(m.edited && !m.deleted && !discord).then_some("edited \u{b7} ")}
                        <time datetime=at_iso.clone() title=time_title>{time_text.clone()}</time>
                        {m.from_me.then(|| view! { <Ticks status=m.status.clone()/> })}
                    </span>
                </div>
                {quick_actions}
                <ActionMenu label="Message actions" class="chat-message-menu" actions=Callback::new(move |_| actions())>
                    <Icon name="more"/>
                </ActionMenu>
            </div>
            {reactions_view}
            {(m.status == "failed").then(|| view! {
                <span class="chat-failed">
                    <Icon name="alert"/>"Not sent \u{b7} "
                    {(!details.error.is_empty()).then(|| format!("{} \u{b7} ", details.error))}
                    <button type="button" class="text-button" on:click=move |_| act(Act::Retry)>"Retry"</button>
                    " \u{b7} "
                    <button type="button" class="text-button" on:click=move |_| act(Act::Discard)>"Delete"</button>
                </span>
            })}
        </div>
    }
}

fn is_shown_photo(media: &ChatMedia) -> bool {
    matches!(media.kind.as_str(), "image" | "sticker")
        && !matches!(media.state.as_str(), "expired" | "retrying")
}

/// An attachment in a bubble. Opening it downloads it from the bridge first if Dar does not have it yet.
#[component]
pub(super) fn MediaView(
    url: String,
    media: ChatMedia,
    file: ChatFile,
    /// One of several photos: a square in the grid.
    tile: bool,
    caption: String,
    platform: String,
    sender: String,
    time_title: String,
    on_open_lightbox: Callback<LightboxItem>,
) -> impl IntoView {
    let attempt = RwSignal::new(0u32);
    let failed = RwSignal::new(false);
    let play = RwSignal::new(false);
    let base_url = url;
    let url = Memo::new(move |_| {
        let a = attempt.get();
        if a > 0 {
            format!("{base_url}&attempt={a}")
        } else {
            base_url.clone()
        }
    });
    let label = kind_label(&media.kind);
    let name = file.name.clone();
    if media.state == "expired" {
        return view! {
            <span class="chat-media is-missing">
                <Icon name="alert"/>{format!("{label} is no longer on {}", platform_name(&platform))}
            </span>
        }
        .into_any();
    }
    if media.state == "retrying" {
        return view! {
            <span class="chat-media is-missing">
                <span class="chat-spinner" aria-hidden="true"></span>
                {format!("{label}: waiting for your phone to send it again")}
            </span>
        }
        .into_any();
    }
    let kind = media.kind.clone();
    let text = caption;
    let file = StoredValue::new(file);
    (move || {
        if failed.get() {
            return view! {
                <span class="chat-media is-missing">
                    <Icon name="alert"/>{format!("{label} could not be loaded")}
                    <button type="button" class="text-button" on:click=move |_| { failed.set(false); attempt.update(|n| *n += 1); }>"Retry"</button>
                </span>
            }
            .into_any();
        }
        match kind.as_str() {
            "image" | "sticker" => {
                let sticker = kind == "sticker";
                let (w, h) = fit(
                    media.width,
                    media.height,
                    if sticker { 160.0 } else { 280.0 },
                    if sticker { 160.0 } else { 320.0 },
                );
                let current_url = url.get();
                let open_url = current_url.clone();
                let open_name = name.clone();
                let open_sender = sender.clone();
                let open_time = time_title.clone();
                let open_caption = text.clone();
                view! {
                    <button
                        type="button"
                        class=if tile { "chat-photo is-tile" } else if sticker { "chat-photo is-sticker" } else { "chat-photo" }
                        aria-label=format!("Open {}", label.to_lowercase())
                        on:click=move |_| {
                            on_open_lightbox.try_run(LightboxItem {
                                url: open_url.clone(),
                                download_url: format!("{open_url}&download=1"),
                                file_name: open_name.clone(),
                                sender: open_sender.clone(),
                                time: open_time.clone(),
                                caption: open_caption.clone(),
                                file: Some(file.get_value()),
                            });
                        }
                    >
                        <img
                            src=current_url
                            alt=if text.is_empty() { label.to_owned() } else { text.clone() }
                            width=w
                            height=h
                            loading="lazy"
                            decoding="async"
                            on:error=move |_| failed.set(true)
                        />
                    </button>
                }
                .into_any()
            }
            "video" => {
                if play.get() {
                    return view! {
                        <video
                            class="chat-video"
                            src=url.get()
                            controls
                            autoplay
                            playsinline
                            preload="metadata"
                            on:error=move |_| failed.set(true)
                        ></video>
                    }
                    .into_any();
                }
                let detail = [
                    if media.seconds > 0 {
                        clock(media.seconds)
                    } else {
                        String::new()
                    },
                    if media.size > 0.0 {
                        format_bytes(media.size)
                    } else {
                        String::new()
                    },
                ]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" \u{b7} ");
                view! {
                    <button type="button" class="chat-file" on:click=move |_| play.set(true)>
                        <span class="chat-file-icon"><Icon name="media"/></span>
                        <span class="chat-file-name"><b>"Play video"</b><small>{detail}</small></span>
                    </button>
                }
                .into_any()
            }
            "audio" | "voice" => view! {
                <VoiceNotePlayer
                    url=url.get()
                    seconds=media.seconds
                    label=label
                    on_error=Callback::new(move |_| failed.set(true))
                />
            }
            .into_any(),
            _ => view! {
                <a class="chat-file" href=format!("{}&download=1", url.get()) download=name.clone()>
                    <FileTile kind="file" name=name.clone() media_type=media.mime.clone()/>
                    <span class="chat-file-name"><b>{name.clone()}</b><small>{format_bytes(media.size)}</small></span>
                    <Icon name="download"/>
                </a>
            }
            .into_any(),
        }
    })
    .into_any()
}
