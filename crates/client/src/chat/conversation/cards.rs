//! What a message has besides text and files: link previews, GIFs, polls, places and contacts.

use leptos::prelude::*;

use super::super::{
    ChatAvatar, ChatCard, ChatPerson, ChatPlace, ChatPoll, LightboxItem, fit, now, picture_url,
};
use crate::dates::local_date_time;
use crate::icons::Icon;

/// The message a card belongs to, for the addresses of its pictures.
#[derive(Clone)]
pub(super) struct Of {
    pub thread_id: String,
    pub message_id: String,
    pub sender: String,
    pub time: String,
}

impl Of {
    fn picture(&self, key: &str, value: &str) -> String {
        picture_url(&[
            ("threadId", &self.thread_id),
            ("messageId", &self.message_id),
            (key, value),
        ])
    }
}

/// Whether a text is only the address of a picture that is shown anyway.
pub(super) fn only_names_picture(text: &str, cards: &[ChatCard]) -> bool {
    cards
        .iter()
        .any(|c| c.kind != "link" && (c.picture || c.video) && c.url == text.trim())
}

#[component]
pub(super) fn CardView(
    of: Of,
    index: usize,
    card: ChatCard,
    on_open_lightbox: Callback<LightboxItem>,
) -> impl IntoView {
    let missing = RwSignal::new(false);
    let picture = of.picture("index", &index.to_string());
    let (w, h) = fit(card.width, card.height, 300.0, 300.0);
    let sized = card.width > 0 && card.height > 0;
    let (w, h) = (sized.then_some(w), sized.then_some(h));
    if card.kind == "gif" && card.video {
        let video = format!("{picture}&video=1");
        let still = crate::ui::window()
            .match_media("(prefers-reduced-motion: reduce)")
            .ok()
            .flatten()
            .is_some_and(|m| m.matches());
        let title = if card.title.is_empty() {
            "GIF".to_owned()
        } else {
            card.title
        };
        return view! {
            <video
                class="chat-gif"
                src=video
                width=w
                height=h
                aria-label=title
                autoplay=!still
                controls=still
                loop
                playsinline
                preload="metadata"
                prop:muted=true
            ></video>
        }
        .into_any();
    }
    if card.kind != "link" && card.picture {
        let title = if card.title.is_empty() {
            "Picture".to_owned()
        } else {
            card.title
        };
        let item = LightboxItem {
            url: picture.clone(),
            download_url: picture.clone(),
            file_name: title.clone(),
            sender: of.sender,
            time: of.time,
            caption: String::new(),
            file: None,
        };
        let label = format!("Open {title}");
        return view! {
            <button type="button" class="chat-photo" aria-label=label on:click=move |_| { on_open_lightbox.try_run(item.clone()); }>
                <img src=picture alt=title width=w height=h loading="lazy" decoding="async"/>
            </button>
        }
        .into_any();
    }
    let has_picture = card.picture;
    let inner = view! {
        {move || (has_picture && !missing.get()).then(|| view! {
            <img src=picture.clone() alt="" loading="lazy" decoding="async" on:error=move |_| missing.set(true)/>
        })}
        <span>
            {(!card.site.is_empty()).then(|| view! { <small>{card.site.clone()}</small> })}
            {(!card.title.is_empty()).then(|| view! { <b>{card.title.clone()}</b> })}
            {(!card.text.is_empty()).then(|| view! { <span class="chat-card-text">{card.text.clone()}</span> })}
        </span>
    };
    if card.url.is_empty() {
        view! { <div class="chat-card">{inner}</div> }.into_any()
    } else {
        view! {
            <a class="chat-card" href=card.url target="_blank" rel="noopener noreferrer">{inner}</a>
        }
        .into_any()
    }
}

#[component]
pub(super) fn PollView(
    poll: ChatPoll,
    discord: bool,
    can_vote: bool,
    /// The whole choice, as the IDs of its answers.
    on_vote: Callback<Vec<String>>,
) -> impl IntoView {
    let closed = poll.closed || poll.ends > 0.0 && poll.ends < now();
    let votes: u32 = poll.options.iter().map(|o| o.count).sum();
    let most = poll
        .options
        .iter()
        .map(|o| o.count)
        .max()
        .unwrap_or(0)
        .max(1);
    let one = poll.max == 1;
    let mine: Vec<String> = poll
        .options
        .iter()
        .filter(|o| o.me)
        .map(|o| o.id.clone())
        .collect();
    let mut foot = vec![format!("{votes} vote{}", if votes == 1 { "" } else { "s" })];
    if closed {
        foot.push("Ended".into());
    } else {
        foot.push(
            if one {
                "Choose one"
            } else {
                "Choose one or more"
            }
            .into(),
        );
        if poll.ends > 0.0 {
            let ends = local_date_time(
                poll.ends,
                &[("dateStyle", "medium"), ("timeStyle", "short")],
            );
            foot.push(format!("Ends {ends}"));
        }
    }
    view! {
        <div class="chat-poll" role="group" aria-label=if discord { "Discord poll" } else { "Poll" }>
            {poll.options.into_iter().map(|o| {
                let id = o.id.clone();
                let mine = mine.clone();
                let who = {
                    let names = o.names.join(", ");
                    let more = (o.count as usize).saturating_sub(o.names.len() + usize::from(o.me));
                    match (names.is_empty(), more) {
                        (true, _) => String::new(),
                        (false, 0) => names,
                        (false, n) => format!("{names} and {n} more"),
                    }
                };
                view! {
                    <button
                        type="button"
                        class:is-mine=o.me
                        aria-pressed=o.me.to_string()
                        aria-label=format!("{}, {} vote{}", o.text, o.count, if o.count == 1 { "" } else { "s" })
                        title=who
                        disabled=closed || !can_vote
                        on:click=move |_| {
                            let mut choice: Vec<String> = if one { Vec::new() } else { mine.clone() };
                            choice.retain(|c| *c != id);
                            if !o.me {
                                choice.push(id.clone());
                            }
                            on_vote.try_run(choice);
                        }
                    >
                        <span class="chat-poll-mark" class:is-round=one aria-hidden="true">{o.me.then(|| view! { <Icon name="check"/> })}</span>
                        <span class="chat-poll-answer">
                            <span><b>{o.text.clone()}</b><small>{o.count}</small></span>
                            <progress max=most.to_string() value=o.count.to_string() aria-hidden="true"></progress>
                        </span>
                    </button>
                }
            }).collect_view()}
            <small>{foot.join(" \u{b7} ")}</small>
        </div>
    }
}

#[component]
pub(super) fn PlaceView(of: Of, name: String, place: ChatPlace) -> impl IntoView {
    let (lat, lon) = (place.lat, place.lon);
    let title = if !name.is_empty() {
        name
    } else if place.live {
        "Live location".to_owned()
    } else {
        "Location".to_owned()
    };
    let below = if place.address.is_empty() {
        format!("{lat:.5}, {lon:.5}")
    } else {
        place.address
    };
    view! {
        <a
            class="chat-card chat-place"
            href=format!("https://www.openstreetmap.org/?mlat={lat}&mlon={lon}#map=16/{lat}/{lon}")
            target="_blank"
            rel="noopener noreferrer"
        >
            {if place.picture {
                view! { <img src=of.picture("part", "place") alt="" loading="lazy" decoding="async"/> }.into_any()
            } else {
                view! { <span class="chat-file-icon"><Icon name="location"/></span> }.into_any()
            }}
            <span>
                {(place.live && title != "Live location").then(|| view! { <small>"Live location"</small> })}
                <b>{title}</b>
                <span class="chat-card-text">{below}</span>
                <small>"Open the map"</small>
            </span>
        </a>
    }
}

#[component]
pub(super) fn PeopleView(
    people: Vec<ChatPerson>,
    /// Opens a chat with a number; without it, numbers are only shown.
    on_message: Option<Callback<String>>,
) -> impl IntoView {
    view! {
        <ul class="chat-people" aria-label="Contacts">
            {people.into_iter().map(|p| {
                let phone = p.phones.first().cloned();
                view! {
                    <li>
                        <ChatAvatar name=p.name.clone() group=false size="is-small"/>
                        <span class="chat-file-name"><b>{p.name.clone()}</b><small>{p.phones.join(", ")}</small></span>
                        {on_message.zip(phone).map(|(on_message, phone)| view! {
                            <button type="button" class="text-button" aria-label=format!("Message {}", p.name) on:click=move |_| { on_message.try_run(phone.clone()); }>"Message"</button>
                        })}
                    </li>
                }
            }).collect_view()}
        </ul>
    }
}
