//! Emoji, a Discord server's own emoji, stickers and GIFs to choose from.

use std::time::Duration;

use leptos::prelude::*;
use leptos::task::spawn_local;
use serde::Deserialize;
use serde_json::{Value, json};

use super::super::{
    BASE, CHAT_EMOJI, ChatRef, media_url, message_of, picture_url, platform_name, search_params,
};
use super::format::CustomEmoji;
use crate::api;

#[derive(Clone, Debug)]
pub(super) enum Picked {
    Emoji(&'static str),
    Custom(ChatRef),
    /// What `send` takes as its sticker.
    Sticker(Value),
    /// The address of a GIF, which Discord shows as the GIF itself.
    Gif(String),
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Expression {
    id: String,
    name: String,
    server: String,
    animated: bool,
    /// Of Discord's stickers: 1 PNG, 2 APNG, 3 Lottie, 4 GIF.
    format: u32,
    /// Of WhatsApp's stickers: a message that has it.
    thread_id: String,
    message_id: String,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
struct Expressions {
    emoji: Vec<Expression>,
    stickers: Vec<Expression>,
}

/// In the order they came, grouped by server.
fn by_server(items: Vec<Expression>) -> Vec<(String, Vec<Expression>)> {
    let mut groups: Vec<(String, Vec<Expression>)> = Vec::new();
    for item in items {
        match groups.iter_mut().find(|(name, _)| *name == item.server) {
            Some((_, list)) => list.push(item),
            None => groups.push((item.server.clone(), vec![item])),
        }
    }
    groups
}

#[component]
pub(super) fn Picker(
    thread_id: String,
    discord: bool,
    /// Only emoji, for a reaction.
    #[prop(optional)]
    only_emoji: bool,
    on_pick: Callback<Picked>,
) -> impl IntoView {
    let thread_id = StoredValue::new(thread_id);
    let tab = RwSignal::new("emoji");
    let query = RwSignal::new(String::new());
    let known: RwSignal<Option<Result<Expressions, String>>> = RwSignal::new(None);
    if discord || !only_emoji {
        spawn_local(async move {
            let found = api::get::<Expressions>(&format!(
                "{BASE}/expressions?{}",
                search_params(&[("threadId", &thread_id.get_value())])
            ))
            .await;
            known.try_set(Some(found.map_err(|e| message_of(&e))));
        });
    }
    let matching = move |list: fn(&Expressions) -> &Vec<Expression>| {
        let q = query.get().trim().to_lowercase();
        known.with(|k| {
            k.iter()
                .flatten()
                .flat_map(list)
                .filter(|e| e.name.to_lowercase().contains(&q))
                .cloned()
                .collect::<Vec<_>>()
        })
    };
    let tabs: Vec<(&'static str, &'static str)> = if only_emoji {
        Vec::new()
    } else if discord {
        vec![
            ("emoji", "Emoji"),
            ("stickers", "Stickers"),
            ("gifs", "GIFs"),
        ]
    } else {
        vec![("emoji", "Emoji"), ("stickers", "Stickers")]
    };
    let problem = move || {
        known.with(|k| match k {
            None => Some("Loading\u{2026}".to_owned()),
            Some(Err(e)) => Some(e.clone()),
            Some(Ok(_)) => None,
        })
    };
    view! {
        {(!tabs.is_empty()).then(|| view! {
            <div class="chat-info-tabs chat-picker-tabs" role="tablist" aria-label="What to insert">
                {tabs.into_iter().map(|(id, label)| view! {
                    <button
                        type="button"
                        role="tab"
                        aria-selected=move || (tab.get() == id).to_string()
                        class=move || if tab.get() == id { "is-active" } else { "" }
                        on:click=move |_| { query.set(String::new()); tab.set(id); }
                    >{label}</button>
                }).collect_view()}
            </div>
        })}
        {discord.then(|| view! {
            <input
                type="search"
                class="chat-picker-search"
                aria-label=move || if tab.get() == "gifs" { "Search GIFs" } else { "Search this account's emoji and stickers" }
                placeholder=move || if tab.get() == "gifs" { "Search GIFs" } else { "Search by name" }
                prop:value=move || query.get()
                on:input=move |e| query.set(event_target_value(&e))
                on:keydown=|e| if e.key() == "Enter" { e.prevent_default(); }
            />
        })}
        <div class="chat-picker-body">
            {move || match tab.get() {
                "stickers" => view! {
                    {move || problem().map(|p| view! { <p class="chat-hint" role="status">{p}</p> })}
                    {move || {
                        let list = matching(|e| &e.stickers);
                        let none = list.is_empty() && problem().is_none();
                        view! {
                            {by_server(list).into_iter().map(|(server, list)| view! {
                                {(!server.is_empty()).then(|| view! { <h4>{server}</h4> })}
                                <div class="chat-sticker-grid">
                                    {list.into_iter().map(|s| view! { <Sticker sticker=s on_pick=on_pick/> }).collect_view()}
                                </div>
                            }).collect_view()}
                            {none.then(|| view! {
                                <p class="chat-hint">
                                    {if discord { "No stickers here." } else { "Stickers you send or receive on WhatsApp appear here." }}
                                </p>
                            })}
                        }
                    }}
                }.into_any(),
                "gifs" => view! { <Gifs thread_id=thread_id query=query on_pick=on_pick/> }.into_any(),
                _ => view! {
                    {move || by_server(matching(|e| &e.emoji)).into_iter().map(|(server, list)| view! {
                        <h4>{if server.is_empty() { platform_name("discord").to_owned() } else { server }}</h4>
                        <div class="chat-emoji-grid">
                            {list.into_iter().map(|e| {
                                let emoji = ChatRef { kind: "emoji".into(), id: e.id, name: e.name, animated: e.animated };
                                let (picked, name) = (emoji.clone(), emoji.token());
                                view! {
                                    <button type="button" aria-label=name on:click=move |_| { on_pick.try_run(Picked::Custom(picked.clone())); }>
                                        <CustomEmoji emoji=emoji/>
                                    </button>
                                }
                            }).collect_view()}
                        </div>
                    }).collect_view()}
                    {move || query.with(|q| q.trim().is_empty()).then(|| CHAT_EMOJI.into_iter().map(|(group, list)| view! {
                        <h4>{group}</h4>
                        <div class="chat-emoji-grid">
                            {list.split(' ').map(|emoji| view! {
                                <button type="button" on:click=move |_| { on_pick.try_run(Picked::Emoji(emoji)); }>{emoji}</button>
                            }).collect_view()}
                        </div>
                    }).collect_view())}
                }.into_any(),
            }}
        </div>
    }
}

#[component]
fn Sticker(sticker: Expression, on_pick: Callback<Picked>) -> impl IntoView {
    let missing = RwSignal::new(false);
    let seen = !sticker.message_id.is_empty();
    let (url, send) = if seen {
        (
            Some(media_url(&sticker.thread_id, &sticker.message_id, 0)),
            json!({ "threadId": sticker.thread_id, "messageId": sticker.message_id }),
        )
    } else {
        let animated = if sticker.format == 4 { "1" } else { "" };
        (
            // Lottie stickers are drawings Dar has no player for.
            (sticker.format != 3)
                .then(|| picture_url(&[("sticker", &sticker.id), ("animated", animated)])),
            json!({ "id": sticker.id, "name": sticker.name }),
        )
    };
    let name = if sticker.name.is_empty() {
        "Sticker".to_owned()
    } else {
        sticker.name
    };
    let (label, title) = (format!("Send {name}"), name.clone());
    view! {
        <button type="button" aria-label=label title=title on:click=move |_| { on_pick.try_run(Picked::Sticker(send.clone())); }>
            {move || match url.clone().filter(|_| !missing.get()) {
                Some(url) => view! { <img src=url alt="" loading="lazy" decoding="async" on:error=move |_| missing.set(true)/> }.into_any(),
                None => view! { <span>{name.clone()}</span> }.into_any(),
            }}
        </button>
    }
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
struct Gif {
    url: String,
    title: String,
    /// The address of the GIF as a small video.
    video: String,
    width: u32,
    height: u32,
}

#[component]
fn Gifs(
    thread_id: StoredValue<String>,
    query: RwSignal<String>,
    on_pick: Callback<Picked>,
) -> impl IntoView {
    let found: RwSignal<Option<Result<Vec<Gif>, String>>> = RwSignal::new(None);
    let ticket = StoredValue::new(0u32);
    Effect::new(move |_| {
        let q = query.get();
        ticket.update_value(|t| *t += 1);
        let mine = ticket.get_value();
        let wait = if q.is_empty() { 0 } else { 350 };
        set_timeout(
            move || {
                if ticket.try_get_value() != Some(mine) {
                    return;
                }
                spawn_local(async move {
                    #[derive(Deserialize)]
                    struct Items {
                        items: Vec<Gif>,
                    }
                    let id = thread_id.get_value();
                    let result = api::get::<Items>(&format!(
                        "{BASE}/gifs?{}",
                        search_params(&[("threadId", &id), ("q", q.trim())])
                    ))
                    .await;
                    if ticket.try_get_value() == Some(mine) {
                        found.set(Some(result.map(|r| r.items).map_err(|e| message_of(&e))));
                    }
                });
            },
            Duration::from_millis(wait),
        );
    });
    view! {
        {move || match found.get() {
            None => view! { <p class="chat-hint" role="status">"Loading\u{2026}"</p> }.into_any(),
            Some(Err(e)) => view! { <p class="error" role="alert">{e}</p> }.into_any(),
            Some(Ok(list)) if list.is_empty() => view! { <p class="chat-hint">"No GIF found."</p> }.into_any(),
            Some(Ok(list)) => view! {
                <div class="chat-gif-grid">
                    {list.into_iter().map(|g| {
                        let title = if g.title.is_empty() { "GIF".to_owned() } else { g.title };
                        let url = g.url;
                        view! {
                            <button type="button" aria-label=format!("Send {title}") title=title.clone() on:click=move |_| { on_pick.try_run(Picked::Gif(url.clone())); }>
                                <video src=picture_url(&[("gif", &g.video)]) width=g.width height=g.height autoplay loop playsinline prop:muted=true aria-hidden="true"></video>
                            </button>
                        }
                    }).collect_view()}
                </div>
            }.into_any(),
        }}
    }
}
