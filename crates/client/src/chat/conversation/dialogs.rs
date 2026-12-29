//! Dialogs that write something other than text: polls, places, contacts, and messages passed on.

use std::time::Duration;

use leptos::prelude::*;
use leptos::task::spawn_local;
use serde::Deserialize;
use serde_json::{Value, json};

use super::super::{
    BASE, ChatAvatar, ChatMessage, ChatOverview, ChatPerson, ChatServer, ChatThreadPage, Face,
    message_of, platform_name, search_params, thread_display_name,
};
use crate::api;
use crate::icons::Icon;
use crate::prayers::tz::request_geolocation;
use crate::ui::{Dialog, Select};

/// Sends a message's payload and says how it went.
pub(super) type Send = Callback<(Value, Callback<Result<(), String>>)>;

const FORWARD_CHATS: usize = 5;

/// The error, Cancel and the button that sends; closes the dialog once it is sent.
#[component]
fn Actions(
    #[prop(into)] label: Signal<String>,
    #[prop(into)] ready: Signal<bool>,
    /// What to send, or why it can't be sent yet.
    payload: Callback<(), Result<Value, String>>,
    on_send: Send,
    on_close: Callback<()>,
) -> impl IntoView {
    let busy = RwSignal::new(false);
    let error = RwSignal::new(String::new());
    let send = move |_| {
        let Some(payload) = payload.try_run(()) else {
            return;
        };
        match payload {
            Err(why) => error.set(why),
            Ok(value) => {
                busy.set(true);
                error.set(String::new());
                on_send.try_run((
                    value,
                    Callback::new(move |result: Result<(), String>| match result {
                        Ok(()) => {
                            on_close.try_run(());
                        }
                        Err(why) => {
                            busy.try_set(false);
                            error.try_set(why);
                        }
                    }),
                ));
            }
        }
    };
    view! {
        {move || (!error.with(String::is_empty)).then(|| view! { <p class="error" role="alert">{error.get()}</p> })}
        <div class="dialog-actions">
            <button type="button" class="text-button" on:click=move |_| { on_close.try_run(()); }>"Cancel"</button>
            <button type="button" class="primary-button" disabled=move || busy.get() || !ready.get() on:click=send>
                {move || if busy.get() { "Sending\u{2026}".to_owned() } else { label.get() }}
            </button>
        </div>
    }
}

#[component]
pub(super) fn PollDialog(discord: bool, on_send: Send, on_close: Callback<()>) -> impl IntoView {
    const HOURS: [(&str, &str); 7] = [
        ("1", "1 hour"),
        ("4", "4 hours"),
        ("8", "8 hours"),
        ("24", "24 hours"),
        ("72", "3 days"),
        ("168", "1 week"),
        ("336", "2 weeks"),
    ];
    let question = RwSignal::new(String::new());
    let answers = RwSignal::new(vec![String::new(); 2]);
    let shown = Memo::new(move |_| answers.with(Vec::len));
    let many = RwSignal::new(false);
    let hours = RwSignal::new("24".to_owned());
    let most = if discord { 10 } else { 12 };
    let given = move || {
        answers.with(|l| {
            l.iter()
                .map(|a| a.trim().to_owned())
                .filter(|a| !a.is_empty())
                .collect::<Vec<_>>()
        })
    };
    let ready =
        Signal::derive(move || question.with(|q| !q.trim().is_empty()) && given().len() >= 2);
    let payload = Callback::new(move |_| {
        let options = untrack(given);
        let mut seen = std::collections::HashSet::new();
        if !options.iter().all(|o| seen.insert(o.clone())) {
            return Err("Two answers are the same.".to_owned());
        }
        Ok(json!({
            "text": question.get_untracked().trim(),
            "poll": { "options": options, "many": many.get_untracked(), "hours": hours.with_untracked(|h| h.parse::<u32>().unwrap_or(24)) },
        }))
    });
    // An empty answer is always there to write in, up to the platform's limit.
    let written = move |i: usize, answer: String| {
        answers.update(|l| {
            l[i] = answer;
            if l.len() < most && l.iter().all(|a| !a.trim().is_empty()) {
                l.push(String::new());
            }
        });
    };
    view! {
        <Dialog title="New poll" on_close=on_close>
            <div class="chat-dialog">
                <label>"Question"
                    <input type="text" autofocus maxlength=if discord { 300 } else { 255 } prop:value=move || question.get() on:input=move |e| question.set(event_target_value(&e))/>
                </label>
                <fieldset>
                    <legend>"Answers"</legend>
                    {move || (0..shown.get()).map(|i| view! {
                        <input
                            type="text"
                            maxlength=if discord { 55 } else { 100 }
                            aria-label=format!("Answer {}", i + 1)
                            placeholder=if i < 2 { "Answer" } else { "Another answer" }
                            prop:value=move || answers.with(|l| l[i].clone())
                            on:input=move |e| written(i, event_target_value(&e))
                        />
                    }).collect_view()}
                </fieldset>
                <label class="ui-switch">
                    <span>"Allow several answers"</span>
                    <input type="checkbox" role="switch" prop:checked=move || many.get() on:change=move |e| many.set(event_target_checked(&e))/>
                </label>
                {discord.then(|| view! {
                    <label>"Ends after"
                        <Select options=HOURS.map(|(n, label)| (n.to_owned(), label.to_owned())) value=hours/>
                    </label>
                })}
                <Actions label="Send poll" ready=ready payload=payload on_send=on_send on_close=on_close/>
            </div>
        </Dialog>
    }
}

/// Reads "24.7136, 46.6753".
fn coordinates(text: &str) -> Option<(f64, f64)> {
    let mut parts = text
        .split([',', ' ', ';'])
        .filter(|p| !p.is_empty())
        .map(|p| p.trim_end_matches('\u{b0}').parse::<f64>());
    let (lat, lon) = (parts.next()?.ok()?, parts.next()?.ok()?);
    (parts.next().is_none() && lat.abs() <= 90.0 && lon.abs() <= 180.0).then_some((lat, lon))
}

#[component]
pub(super) fn LocationDialog(on_send: Send, on_close: Callback<()>) -> impl IntoView {
    let place = RwSignal::new(String::new());
    let name = RwSignal::new(String::new());
    let asking = RwSignal::new(false);
    let problem = RwSignal::new(String::new());
    let here = move |_| {
        asking.set(true);
        problem.set(String::new());
        spawn_local(async move {
            match request_geolocation().await {
                Ok((lat, lon)) => {
                    place.try_set(format!("{lat:.6}, {lon:.6}"));
                }
                Err(why) => {
                    problem.try_set(why);
                }
            }
            asking.try_set(false);
        });
    };
    let ready = Signal::derive(move || place.with(|p| coordinates(p).is_some()));
    let payload = Callback::new(move |_| {
        let (lat, lon) = place
            .with_untracked(|p| coordinates(p))
            .ok_or("Enter a latitude and a longitude.")?;
        Ok(json!({ "text": name.get_untracked().trim(), "place": { "lat": lat, "lon": lon } }))
    });
    view! {
        <Dialog title="Send a location" on_close=on_close>
            <div class="chat-dialog">
                <button type="button" class="secondary-button" disabled=move || asking.get() on:click=here>
                    <Icon name="location"/>{move || if asking.get() { "Finding you\u{2026}" } else { "Use where I am" }}
                </button>
                <label>"Coordinates"
                    <input type="text" placeholder="24.7136, 46.6753" prop:value=move || place.get() on:input=move |e| place.set(event_target_value(&e))/>
                </label>
                <label>"Name (optional)"
                    <input type="text" maxlength="200" prop:value=move || name.get() on:input=move |e| name.set(event_target_value(&e))/>
                </label>
                {move || (!problem.with(String::is_empty)).then(|| view! { <p class="error" role="alert">{problem.get()}</p> })}
                <Actions label="Send location" ready=ready payload=payload on_send=on_send on_close=on_close/>
            </div>
        </Dialog>
    }
}

#[component]
pub(super) fn ContactDialog(
    account_id: String,
    on_send: Send,
    on_close: Callback<()>,
) -> impl IntoView {
    #[derive(Clone, PartialEq, Deserialize)]
    struct Found {
        name: String,
        phone: String,
    }
    #[derive(Deserialize)]
    struct Items {
        items: Vec<Found>,
    }
    let account_id = StoredValue::new(account_id);
    let query = RwSignal::new(String::new());
    let found: RwSignal<Option<Vec<Found>>> = RwSignal::new(None);
    let chosen: RwSignal<Vec<ChatPerson>> = RwSignal::new(Vec::new());
    let ticket = StoredValue::new(0u32);
    Effect::new(move |_| {
        let q = query.get();
        ticket.update_value(|t| *t += 1);
        let mine = ticket.get_value();
        set_timeout(
            move || {
                if ticket.try_get_value() != Some(mine) {
                    return;
                }
                spawn_local(async move {
                    let result = api::get::<Items>(&format!(
                        "{BASE}/contacts?{}",
                        search_params(&[("accountId", &account_id.get_value()), ("q", &q)])
                    ))
                    .await;
                    if ticket.try_get_value() == Some(mine) {
                        found.set(Some(result.map(|r| r.items).unwrap_or_default()));
                    }
                });
            },
            Duration::from_millis(if query.with_untracked(String::is_empty) {
                0
            } else {
                200
            }),
        );
    });
    let toggle = move |c: &Found| {
        chosen.update(|l| {
            if let Some(at) = l
                .iter()
                .position(|p| p.name == c.name && p.phones.contains(&c.phone))
            {
                l[at].phones.retain(|p| *p != c.phone);
                if l[at].phones.is_empty() {
                    l.remove(at);
                }
            } else if let Some(person) = l.iter_mut().find(|p| p.name == c.name) {
                person.phones.push(c.phone.clone());
            } else {
                l.push(ChatPerson {
                    name: c.name.clone(),
                    phones: vec![c.phone.clone()],
                });
            }
        });
    };
    let label = Signal::derive(move || match chosen.with(Vec::len) {
        0 | 1 => "Send contact".to_owned(),
        n => format!("Send {n} contacts"),
    });
    view! {
        <Dialog title="Send a contact" on_close=on_close>
            <div class="chat-dialog">
                <input type="search" autofocus aria-label="Search your Dar contacts" placeholder="Search your Dar contacts" prop:value=move || query.get() on:input=move |e| query.set(event_target_value(&e))/>
                <div class="chat-picks" role="group" aria-label="Dar contacts">
                    {move || found.get().map(|list| if list.is_empty() {
                        view! { <p class="chat-hint">"No Dar contact with a phone number matches."</p> }.into_any()
                    } else {
                        list.into_iter().map(|c| {
                            let known = c.clone();
                            let on = Memo::new(move |_| chosen.with(|l| l.iter().any(|p| p.name == known.name && p.phones.contains(&known.phone))));
                            let (name, phone) = (c.name.clone(), c.phone.clone());
                            view! {
                                <button type="button" class="chat-pick" aria-pressed=move || on.get().to_string() on:click=move |_| toggle(&c)>
                                    <ChatAvatar name=name.clone() group=false size="is-small" face=Face::phone(&account_id.get_value(), &phone)/>
                                    <span><b>{name.clone()}</b><small>{phone}</small></span>
                                </button>
                            }
                        }).collect_view().into_any()
                    })}
                </div>
                <Actions
                    label=label
                    ready=Signal::derive(move || !chosen.with(Vec::is_empty))
                    payload=Callback::new(move |_| Ok(json!({ "text": "", "people": chosen.get_untracked() })))
                    on_send=on_send
                    on_close=on_close
                />
            </div>
        </Dialog>
    }
}

/// A chat a message can go to.
#[derive(Clone, PartialEq)]
struct Target {
    id: String,
    name: String,
    detail: String,
    group: bool,
    face: Face,
    at: f64,
}

async fn targets() -> Result<Vec<Target>, api::RequestError> {
    let overview = api::get::<ChatOverview>(&format!("{BASE}/overview")).await?;
    let mut out: Vec<Target> = Vec::new();
    let several = overview.accounts.len() > 1;
    for account in overview.accounts {
        if !matches!(account.state.as_str(), "connected" | "disconnected") {
            continue;
        }
        let service = platform_name(&account.platform);
        let place = if several && account.name != service {
            format!("{service} \u{b7} {}", account.name)
        } else {
            service.to_owned()
        };
        let mut cursor = String::new();
        // The newest few hundred chats; anyone older is a search in the chat list away.
        for _ in 0..5 {
            let mut pairs = vec![("accountId", account.id.as_str()), ("view", "chats")];
            if !cursor.is_empty() {
                pairs.push(("cursor", &cursor));
            }
            let page =
                api::get::<ChatThreadPage>(&format!("{BASE}/threads?{}", search_params(&pairs)))
                    .await?;
            for t in page.pinned.iter().chain(&page.threads) {
                if !out.iter().any(|o| o.id == t.id) {
                    out.push(Target {
                        id: t.id.clone(),
                        name: thread_display_name(t),
                        detail: place.clone(),
                        group: t.kind == "group",
                        face: Face::chat(t),
                        at: t.at,
                    });
                }
            }
            match page.cursor {
                Some(next) => cursor = next,
                None => break,
            }
        }
        if account.platform == "discord" {
            #[derive(Deserialize)]
            struct Servers {
                servers: Vec<ChatServer>,
            }
            let found = api::get::<Servers>(&format!(
                "{BASE}/servers?{}",
                search_params(&[("accountId", &account.id)])
            ))
            .await?;
            for server in found.servers {
                for c in server.channels.iter().filter(|c| c.kind != "voice") {
                    out.push(Target {
                        id: c.id.clone(),
                        name: format!("#{}", c.name),
                        detail: format!("{} \u{b7} {place}", server.name),
                        group: true,
                        face: Face::server(&account.id, &server.server_id),
                        at: c.at,
                    });
                }
            }
        }
    }
    out.sort_by(|a, b| b.at.total_cmp(&a.at));
    Ok(out)
}

#[component]
pub(super) fn ForwardDialog(
    message: ChatMessage,
    /// Takes the chats to send to, as `chats`.
    on_send: Send,
    on_close: Callback<()>,
) -> impl IntoView {
    let query = RwSignal::new(String::new());
    let known: RwSignal<Option<Result<Vec<Target>, String>>> = RwSignal::new(None);
    let chosen: RwSignal<Vec<String>> = RwSignal::new(Vec::new());
    spawn_local(async move {
        let found = targets().await.map_err(|e| message_of(&e));
        known.try_set(Some(found));
    });
    let summary = StoredValue::new(message.summary());
    let shown = Memo::new(move |_| {
        let q = query.get().trim().to_lowercase();
        known.with(|k| {
            k.iter()
                .flatten()
                .flatten()
                .filter(|t| {
                    q.is_empty()
                        || t.name.to_lowercase().contains(&q)
                        || t.detail.to_lowercase().contains(&q)
                })
                .take(60)
                .cloned()
                .collect::<Vec<_>>()
        })
    });
    let label = Signal::derive(move || match chosen.with(Vec::len) {
        0 | 1 => "Forward".to_owned(),
        n => format!("Forward to {n} chats"),
    });
    view! {
        <Dialog title="Forward to" on_close=on_close>
            <div class="chat-dialog">
                <p class="chat-forwarding">{summary.get_value()}</p>
                <input type="search" autofocus aria-label="Search chats" placeholder="Search chats" prop:value=move || query.get() on:input=move |e| query.set(event_target_value(&e))/>
                <div class="chat-picks" role="group" aria-label="Chats">
                    {move || match known.get() {
                        None => view! { <p class="chat-hint" role="status">"Loading chats\u{2026}"</p> }.into_any(),
                        Some(Err(e)) => view! { <p class="error" role="alert">{e}</p> }.into_any(),
                        Some(Ok(_)) => shown.get().into_iter().map(|t| {
                            let id = StoredValue::new(t.id);
                            let on = Memo::new(move |_| chosen.with(|l| id.with_value(|id| l.contains(id))));
                            view! {
                                <button
                                    type="button"
                                    class="chat-pick"
                                    aria-pressed=move || on.get().to_string()
                                    disabled=move || { !on.get() && chosen.with(Vec::len) >= FORWARD_CHATS }
                                    on:click=move |_| {
                                        let id = id.get_value();
                                        chosen.update(|l| match l.iter().position(|c| *c == id) {
                                            Some(at) => { l.remove(at); }
                                            None => l.push(id),
                                        });
                                    }
                                >
                                    <ChatAvatar name=t.name.clone() group=t.group size="is-small" face=t.face/>
                                    <span><b>{t.name.clone()}</b><small>{t.detail}</small></span>
                                </button>
                            }
                        }).collect_view().into_any(),
                    }}
                    {move || (known.with(|k| matches!(k, Some(Ok(_)))) && shown.with(Vec::is_empty)).then(|| view! { <p class="chat-hint">"No chat matches."</p> })}
                </div>
                <Actions
                    label=label
                    ready=Signal::derive(move || !chosen.with(Vec::is_empty))
                    payload=Callback::new(move |_| Ok(json!({ "chats": chosen.get_untracked() })))
                    on_send=on_send
                    on_close=on_close
                />
            </div>
        </Dialog>
    }
}

#[cfg(test)]
mod tests {
    use super::coordinates;

    #[test]
    fn reads_coordinates() {
        assert_eq!(coordinates("24.7136, 46.6753"), Some((24.7136, 46.6753)));
        assert_eq!(coordinates("-33.9\u{b0} 18.4\u{b0}"), Some((-33.9, 18.4)));
        assert_eq!(coordinates("91, 0"), None);
        assert_eq!(coordinates("24.7"), None);
        assert_eq!(coordinates("Riyadh"), None);
    }
}
