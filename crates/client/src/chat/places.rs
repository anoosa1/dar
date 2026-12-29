//! Panes for what is around the chats: new groups and invite links, whom to add, friend requests
//! and blocked people, profiles, threads and forum posts, and a Discord server's settings.

use std::time::Duration;

use leptos::prelude::*;
use leptos::task::spawn_local;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::model::{
    BASE, ChatAccount, ChatAvatar, ChatThread, account_of, phone_of, search_params,
};
use super::presence::Face;
use crate::api::{self, BrowserSession};
use crate::dates::local_date_time;
use crate::icons::Icon;
use crate::ui::{EditorPane, Select};

/// A pane to open.
#[derive(Clone, Debug, PartialEq)]
pub enum Place {
    NewGroup(ChatAccount),
    /// The group to add people to.
    AddPeople(String),
    /// Friend requests and who is blocked.
    People(ChatAccount),
    /// A channel's threads.
    Threads(ChatThread),
    /// A new thread of a channel, below one of its messages if there is one.
    NewThread(String, String),
    /// The server that this channel is in.
    Server(ChatThread),
    /// Someone on Discord, by account, ID and server.
    Profile(String, String, String),
}

/// Something to change, and what is said when it is done.
#[derive(Clone, Debug, Default)]
pub struct Change {
    pub body: Value,
    pub done: String,
    /// Title, text and button of a question before it.
    pub ask: Option<(String, String, String)>,
    /// The open chat is over then.
    pub closes: bool,
}

/// What the parts of Chat can ask the workspace for.
#[derive(Clone, Copy)]
pub struct Places {
    pub open: Callback<Place>,
    pub change: Callback<Change>,
    /// Loads the open chat and its info again.
    pub refresh: Callback<()>,
}

/// What came of a change.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Managed {
    pub thread: Option<ChatThread>,
    /// People who could not be added.
    pub left: Vec<String>,
    /// The admins have to agree first.
    pub asked: bool,
    pub link: String,
}

pub async fn manage(csrf: &str, body: Value) -> Result<Managed, String> {
    api::send::<Managed>(&format!("{BASE}/manage"), "POST", Some(body), csrf)
        .await
        .map_err(|c| c.message)
}

pub async fn look<T: DeserializeOwned>(what: &str, of: &[(&str, &str)]) -> Result<T, String> {
    let mut pairs = vec![("what", what)];
    pairs.extend(of);
    api::get::<T>(&format!("{BASE}/look?{}", search_params(&pairs)))
        .await
        .map_err(|c| c.message)
}

/// The names that could not be added, in words.
pub fn left_out(names: &[String]) -> String {
    format!(
        "{} could not be added. Send the invite link instead.",
        names.join(", ")
    )
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Someone {
    pub id: String,
    pub jid: String,
    pub name: String,
    pub state: String,
    pub bot: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MemberGroup {
    pub name: String,
    pub count: u32,
    pub people: Vec<Someone>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MemberList {
    pub groups: Vec<MemberGroup>,
    pub total: u32,
    pub online: u32,
}

#[component]
pub fn PlacePane(
    place: Place,
    session: BrowserSession,
    on_close: Callback<()>,
    on_opened: Callback<ChatThread>,
    /// Goes to a message, by chat and ID.
    on_go: Callback<(String, String)>,
    on_notice: Callback<String>,
) -> impl IntoView {
    let csrf = StoredValue::new(session.csrf_token);
    match place {
        Place::NewGroup(account) => view! {
            <EditorPane title="New group" on_close=on_close>
                <NewGroup account=account.clone() csrf=csrf on_opened=on_opened on_notice=on_notice/>
            </EditorPane>
        }
        .into_any(),
        Place::AddPeople(thread_id) => view! {
            <EditorPane title="Add people" on_close=on_close>
                <AddPeople thread_id=thread_id.clone() csrf=csrf on_close=on_close on_notice=on_notice/>
            </EditorPane>
        }
        .into_any(),
        Place::People(account) => {
            let title = if account.platform == "discord" {
                "Friend requests"
            } else {
                "Blocked people"
            };
            view! {
                <EditorPane title=title on_close=on_close>
                    <People account=account.clone() csrf=csrf on_notice=on_notice/>
                </EditorPane>
            }
            .into_any()
        }
        Place::Threads(thread) => view! {
            <EditorPane title=format!("Threads in #{}", thread.name) on_close=on_close>
                <Posts thread=thread.clone() csrf=csrf on_opened=on_opened/>
            </EditorPane>
        }
        .into_any(),
        Place::NewThread(thread_id, message_id) => view! {
            <EditorPane title="New thread" on_close=on_close>
                <NewThread thread_id=thread_id.clone() message_id=message_id.clone() csrf=csrf on_opened=on_opened/>
            </EditorPane>
        }
        .into_any(),
        Place::Server(thread) => view! {
            <EditorPane title="Server" on_close=on_close>
                <ServerSettings thread=thread.clone() csrf=csrf on_close=on_close on_go=on_go on_notice=on_notice/>
            </EditorPane>
        }
        .into_any(),
        Place::Profile(account, user, server) => view! {
            <EditorPane title="Profile" on_close=on_close>
                <Profile account=account.clone() user=user.clone() server=server.clone() csrf=csrf on_opened=on_opened on_notice=on_notice/>
            </EditorPane>
        }
        .into_any(),
    }
}

fn problem(error: RwSignal<String>) -> impl IntoView {
    move || {
        let text = error.get();
        (!text.is_empty()).then(|| view! { <p role="alert" class="error">{text}</p> })
    }
}

/// Runs a change of a pane: while it runs the pane is busy, and a problem is shown in it.
fn run(
    csrf: StoredValue<String>,
    busy: RwSignal<bool>,
    error: RwSignal<String>,
    body: Value,
    then: impl FnOnce(Managed) + 'static,
) {
    if busy.get_untracked() {
        return;
    }
    busy.set(true);
    error.set(String::new());
    let csrf = csrf.get_value();
    spawn_local(async move {
        match manage(&csrf, body).await {
            Ok(done) => then(done),
            Err(why) => {
                error.try_set(why);
            }
        }
        busy.try_set(false);
    });
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
struct Choice {
    name: String,
    phone: String,
}

/// Chooses several people by name from Dar's contacts, or by phone number.
#[component]
fn PickPeople(account_id: String, chosen: RwSignal<Vec<Choice>>) -> impl IntoView {
    let query = RwSignal::new(String::new());
    let found: RwSignal<Vec<Choice>> = RwSignal::new(Vec::new());
    let account = StoredValue::new(account_id);
    Effect::new(move |_| {
        let q = query.get();
        let wait = if q.is_empty() { 0 } else { 200 };
        let fetch = move || {
            let q = q.clone();
            spawn_local(async move {
                #[derive(Deserialize)]
                struct Items {
                    items: Vec<Choice>,
                }
                let id = account.get_value();
                let route = search_params(&[("accountId", &id), ("q", &q)]);
                let list = api::get::<Items>(&format!("{BASE}/contacts?{route}")).await;
                found.try_set(list.map(|l| l.items).unwrap_or_default());
            });
        };
        if let Ok(handle) = set_timeout_with_handle(fetch, Duration::from_millis(wait)) {
            on_cleanup(move || handle.clear());
        }
    });
    let number = Memo::new(move |_| {
        let typed = query.get();
        let digits = typed.chars().filter(char::is_ascii_digit).count();
        let is_number = typed
            .chars()
            .all(|c| c.is_ascii_digit() || "+ -()".contains(c));
        (is_number && (7..=15).contains(&digits)).then(|| typed.trim().to_owned())
    });
    let toggle = move |person: Choice| {
        chosen.update(
            |list| match list.iter().position(|p| p.phone == person.phone) {
                Some(at) => {
                    list.remove(at);
                }
                None => list.push(person),
            },
        );
        query.set(String::new());
    };
    view! {
        <label>"People"<input type="search" prop:value=move || query.get() placeholder="Name or +966 55 123 4567" on:input=move |e| query.set(event_target_value(&e))/></label>
        {move || {
            let list = chosen.get();
            (!list.is_empty()).then(|| view! {
                <div class="chat-chosen" role="list" aria-label="Chosen people">
                    {list.into_iter().map(|p| {
                        let name = if p.name.is_empty() { p.phone.clone() } else { p.name.clone() };
                        view! {
                            <button type="button" role="listitem" class="chat-chosen-person" aria-label=format!("Remove {name}") on:click=move |_| toggle(p.clone())>
                                {name.clone()}<Icon name="close"/>
                            </button>
                        }
                    }).collect_view()}
                </div>
            })
        }}
        <div class="chat-picks" role="list" aria-label="Dar contacts">
            {move || number.get().map(|phone| {
                let person = Choice { name: String::new(), phone: phone.clone() };
                view! {
                    <div role="listitem"><button type="button" class="chat-pick" on:click=move |_| toggle(person.clone())>
                        <span class="chat-avatar contact-initials avatar-hue-0 is-small" aria-hidden="true"><Icon name="phone"/></span>
                        <span><b>{phone.clone()}</b><small>"Number as typed"</small></span>
                    </button></div>
                }
            })}
            {move || found.get().into_iter().map(|p| {
                let phone = p.phone.clone();
                let is_chosen = Memo::new(move |_| chosen.with(|l| l.iter().any(|c| c.phone == phone)));
                let person = p.clone();
                view! {
                    <div role="listitem"><button type="button" class="chat-pick" aria-pressed=move || is_chosen.get().to_string() on:click=move |_| toggle(person.clone())>
                        <ChatAvatar name=p.name.clone() group=false size="is-small" face=Face::phone(&account.get_value(), &p.phone)/>
                        <span><b>{p.name.clone()}</b><small>{p.phone.clone()}</small></span>
                        {move || is_chosen.get().then(|| view! { <Icon name="check"/> })}
                    </button></div>
                }
            }).collect_view()}
        </div>
    }
}

fn numbers(people: &[Choice]) -> Vec<String> {
    people.iter().map(|p| p.phone.clone()).collect()
}

#[component]
fn NewGroup(
    account: ChatAccount,
    csrf: StoredValue<String>,
    on_opened: Callback<ChatThread>,
    on_notice: Callback<String>,
) -> impl IntoView {
    let name = RwSignal::new(String::new());
    let link = RwSignal::new(String::new());
    let chosen = RwSignal::new(Vec::new());
    let (busy, error) = (RwSignal::new(false), RwSignal::new(String::new()));
    let account_id = StoredValue::new(account.id.clone());
    let create = move |event: web_sys::SubmitEvent| {
        event.prevent_default();
        let people = chosen.with_untracked(|c| numbers(c));
        let body = json!({ "accountId": account_id.get_value(), "action": "createGroup",
            "name": name.get_untracked().trim(), "people": people });
        run(csrf, busy, error, body, move |done| {
            if !done.left.is_empty() {
                on_notice.try_run(left_out(&done.left));
            }
            if let Some(thread) = done.thread {
                on_opened.try_run(thread);
            }
        });
    };
    let join = move |event: web_sys::SubmitEvent| {
        event.prevent_default();
        let body = json!({ "accountId": account_id.get_value(), "action": "joinGroup",
            "text": link.get_untracked().trim() });
        run(csrf, busy, error, body, move |done| {
            if done.asked {
                on_notice.try_run("The group's admins were asked to let you in".into());
            }
            if let Some(thread) = done.thread {
                on_opened.try_run(thread);
            }
        });
    };
    view! {
        <form class="chat-link" on:submit=create>
            <label>"Group name"<input autofocus required maxlength="100" prop:value=move || name.get() on:input=move |e| name.set(event_target_value(&e))/></label>
            <PickPeople account_id=account.id.clone() chosen=chosen/>
            {problem(error)}
            <div class="dialog-actions">
                <button class="primary-button" disabled=move || busy.get() || name.with(|n| n.trim().is_empty()) || chosen.with(Vec::is_empty)>{move || if busy.get() { "One moment\u{2026}" } else { "Create group" }}</button>
            </div>
        </form>
        <form class="chat-link chat-join" on:submit=join>
            <label>"Or join with an invite link"<input type="url" prop:value=move || link.get() placeholder="https://chat.whatsapp.com/\u{2026}" on:input=move |e| link.set(event_target_value(&e))/></label>
            <div class="dialog-actions">
                <button class="secondary-button" disabled=move || busy.get() || link.with(|l| l.trim().is_empty())>"Join"</button>
            </div>
        </form>
    }
}

#[component]
fn AddPeople(
    thread_id: String,
    csrf: StoredValue<String>,
    on_close: Callback<()>,
    on_notice: Callback<String>,
) -> impl IntoView {
    let chosen = RwSignal::new(Vec::new());
    let (busy, error) = (RwSignal::new(false), RwSignal::new(String::new()));
    let places = expect_context::<Places>();
    let account = account_of(&thread_id).to_owned();
    let thread_id = StoredValue::new(thread_id);
    let add = move |event: web_sys::SubmitEvent| {
        event.prevent_default();
        let people = chosen.with_untracked(|c| numbers(c));
        let body = json!({ "threadId": thread_id.get_value(), "action": "add", "people": people });
        run(csrf, busy, error, body, move |done| {
            places.refresh.run(());
            on_notice.try_run(if done.left.is_empty() {
                "Added".into()
            } else {
                left_out(&done.left)
            });
            on_close.try_run(());
        });
    };
    view! {
        <form class="chat-link" on:submit=add>
            <PickPeople account_id=account chosen=chosen/>
            {problem(error)}
            <div class="dialog-actions">
                <button class="primary-button" disabled=move || busy.get() || chosen.with(Vec::is_empty)>{move || if busy.get() { "One moment\u{2026}" } else { "Add" }}</button>
            </div>
        </form>
    }
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
struct Requests {
    incoming: Vec<Someone>,
    outgoing: Vec<Someone>,
    blocked: Vec<Someone>,
    /// Whom WhatsApp blocks.
    items: Vec<Someone>,
}

#[component]
fn People(
    account: ChatAccount,
    csrf: StoredValue<String>,
    on_notice: Callback<String>,
) -> impl IntoView {
    let discord = account.platform == "discord";
    let list: RwSignal<Option<Requests>> = RwSignal::new(None);
    let name = RwSignal::new(String::new());
    let (busy, error) = (RwSignal::new(false), RwSignal::new(String::new()));
    let account_id = StoredValue::new(account.id.clone());
    let load = move || {
        spawn_local(async move {
            let what = if discord { "requests" } else { "blocked" };
            let id = account_id.get_value();
            match look::<Requests>(what, &[("accountId", &id)]).await {
                Ok(found) => {
                    list.try_set(Some(found));
                }
                Err(why) => {
                    list.try_set(Some(Requests::default()));
                    error.try_set(why);
                }
            }
        });
    };
    load();
    let act = move |action: &'static str, person: Someone, done: String| {
        let user = if discord { person.id } else { person.jid };
        let body = json!({ "accountId": account_id.get_value(), "action": action, "user": user });
        run(csrf, busy, error, body, move |_| {
            on_notice.try_run(done);
            load();
        });
    };
    let befriend = move |event: web_sys::SubmitEvent| {
        event.prevent_default();
        let user = name.get_untracked().trim().to_owned();
        let body =
            json!({ "accountId": account_id.get_value(), "action": "addFriend", "name": user });
        run(csrf, busy, error, body, move |_| {
            on_notice.try_run(format!("Friend request sent to {user}"));
            name.try_set(String::new());
            load();
        });
    };
    let rows = move |title: &'static str,
                     people: Vec<Someone>,
                     actions: Vec<(&'static str, &'static str, &'static str)>| {
        (!people.is_empty()).then(|| view! {
            <h4 class="chat-info-heading">{title}</h4>
            <ul class="chat-info-members">
                {people.into_iter().map(|p| {
                    let shown = if p.name.is_empty() { phone_of(&p.jid) } else { p.name.clone() };
                    let id = if discord { p.id.clone() } else { p.jid.clone() };
                    let buttons = actions.iter().map(|(label, action, done)| {
                        let (p, action, done) = (p.clone(), *action, format!("{done} {shown}"));
                        view! {
                            <button type="button" class="text-button" disabled=move || busy.get() on:click=move |_| act(action, p.clone(), done.clone())>{*label}</button>
                        }
                    }).collect_view();
                    view! {
                        <li>
                            <ChatAvatar name=shown.clone() group=false size="is-tiny" face=Face::person(&account_id.get_value(), &id)/>
                            <span class="chat-member-name">{shown.clone()}</span>
                            {buttons}
                        </li>
                    }
                }).collect_view()}
            </ul>
        })
    };
    view! {
        <div class="chat-link">
            {discord.then(|| view! {
                <form class="chat-link" on:submit=befriend>
                    <label>"Add a friend"<input autofocus maxlength="64" prop:value=move || name.get() placeholder="User name" on:input=move |e| name.set(event_target_value(&e))/></label>
                    <div class="dialog-actions"><button class="primary-button" disabled=move || busy.get() || name.with(|n| n.trim().is_empty())>"Send request"</button></div>
                </form>
            })}
            {problem(error)}
            {move || match list.get() {
                None => view! { <p class="chat-hint" role="status">"Loading\u{2026}"</p> }.into_any(),
                Some(r) => {
                    let empty = r.incoming.is_empty() && r.outgoing.is_empty() && r.blocked.is_empty() && r.items.is_empty();
                    view! {
                        {rows("They want to be your friend", r.incoming, vec![("Accept", "acceptFriend", "You are friends with"), ("Ignore", "removeFriend", "Ignored")])}
                        {rows("Sent by you", r.outgoing, vec![("Take back", "removeFriend", "Took back the request to")])}
                        {rows("Blocked", if discord { r.blocked } else { r.items }, vec![("Unblock", "unblock", "Unblocked")])}
                        {empty.then(|| view! { <p class="chat-hint">{if discord { "No requests, and nobody is blocked." } else { "Nobody is blocked. Block someone from their chat info." }}</p> })}
                    }.into_any()
                }
            }}
        </div>
    }
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
struct Post {
    id: String,
    name: String,
    author: String,
    text: String,
    count: u32,
    at: f64,
    archived: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
struct PostPage {
    items: Vec<Post>,
    next: u32,
    more: bool,
}

/// The posts of a forum, or the threads of a channel, and a way to begin another.
#[component]
pub fn Posts(
    thread: ChatThread,
    csrf: StoredValue<String>,
    on_opened: Callback<ChatThread>,
) -> impl IntoView {
    let forum = thread.kind == "forum";
    let page: RwSignal<Option<PostPage>> = RwSignal::new(None);
    let writing = RwSignal::new(false);
    let (name, text) = (RwSignal::new(String::new()), RwSignal::new(String::new()));
    let (busy, error) = (RwSignal::new(false), RwSignal::new(String::new()));
    let thread_id = StoredValue::new(thread.id.clone());
    let account_id = StoredValue::new(thread.account_id.clone());
    let load = move || {
        busy.set(true);
        spawn_local(async move {
            let from = page
                .with_untracked(|p| p.as_ref().map_or(0, |p| p.next))
                .to_string();
            let id = thread_id.get_value();
            match look::<PostPage>("posts", &[("threadId", &id), ("offset", &from)]).await {
                Ok(next) => {
                    page.try_update(|p| {
                        let mut all = p.take().unwrap_or_default();
                        all.items.extend(next.items);
                        (all.next, all.more) = (next.next, next.more);
                        *p = Some(all);
                    });
                }
                Err(why) => {
                    error.try_set(why);
                }
            }
            busy.try_set(false);
        });
    };
    load();
    let open = move |id: String| {
        // A thread is not one of Dar's chats yet, so it is asked for by its ID at Discord.
        let chat =
            json!({ "accountId": account_id.get_value(), "action": "openThread", "chat": id });
        run(csrf, busy, error, chat, move |done| {
            if let Some(thread) = done.thread {
                on_opened.try_run(thread);
            }
        });
    };
    let create = move |event: web_sys::SubmitEvent| {
        event.prevent_default();
        let action = if forum { "createPost" } else { "createThread" };
        let body = json!({ "threadId": thread_id.get_value(), "action": action,
            "name": name.get_untracked().trim(), "text": text.get_untracked().trim() });
        run(csrf, busy, error, body, move |done| {
            if let Some(thread) = done.thread {
                on_opened.try_run(thread);
            }
        });
    };
    view! {
        <div class="chat-link chat-posts">
            {move || if writing.get() {
                view! {
                    <form class="chat-link" on:submit=create>
                        <label>"Title"<input autofocus required maxlength="100" prop:value=move || name.get() on:input=move |e| name.set(event_target_value(&e))/></label>
                        {forum.then(|| view! {
                            <label>"Text"<textarea required rows="4" maxlength="4000" prop:value=move || text.get() on:input=move |e| text.set(event_target_value(&e))></textarea></label>
                        })}
                        <div class="dialog-actions">
                            <button type="button" class="text-button" on:click=move |_| writing.set(false)>"Cancel"</button>
                            <button class="primary-button" disabled=move || busy.get() || name.with(|n| n.trim().is_empty())>{if forum { "Post" } else { "Create" }}</button>
                        </div>
                    </form>
                }.into_any()
            } else {
                view! {
                    <button type="button" class="secondary-button" on:click=move |_| writing.set(true)><Icon name="plus"/>{if forum { "New post" } else { "New thread" }}</button>
                }.into_any()
            }}
            {problem(error)}
            {move || match page.get() {
                None => busy.get().then(|| view! { <p class="chat-hint" role="status">"Loading\u{2026}"</p> }).into_any(),
                Some(p) if p.items.is_empty() => view! { <p class="chat-hint">{if forum { "Nothing was posted here yet." } else { "This channel has no threads." }}</p> }.into_any(),
                Some(p) => view! {
                    <div class="chat-picks" role="list" aria-label=if forum { "Posts" } else { "Threads" }>
                        {p.items.into_iter().map(|post| {
                            let id = post.id.clone();
                            let about = [
                                post.author.clone(),
                                format!("{} messages", post.count),
                                local_date_time(post.at, &[("dateStyle", "medium")]),
                                if post.archived { "archived".into() } else { String::new() },
                            ];
                            let about: Vec<String> = about.into_iter().filter(|a| !a.is_empty()).collect();
                            view! {
                                <div role="listitem"><button type="button" class="chat-pick chat-post" disabled=move || busy.get() on:click=move |_| open(id.clone())>
                                    <span class="chat-channel-mark" aria-hidden="true"><Icon name="chat"/></span>
                                    <span><b>{post.name.clone()}</b>{(!post.text.is_empty()).then(|| view! { <span class="chat-post-text">{post.text.clone()}</span> })}<small>{about.join(" \u{b7} ")}</small></span>
                                </button></div>
                            }
                        }).collect_view()}
                    </div>
                    {p.more.then(|| view! { <button type="button" class="text-button" disabled=move || busy.get() on:click=move |_| load()>"Show more"</button> })}
                }.into_any(),
            }}
        </div>
    }
}

/// An open forum: its posts in place of messages.
#[component]
pub fn ForumView(
    thread: ChatThread,
    session: BrowserSession,
    on_opened: Callback<ChatThread>,
    on_info: Callback<()>,
    on_close: Callback<()>,
) -> impl IntoView {
    let csrf = StoredValue::new(session.csrf_token);
    let topic = Some(thread.topic.clone()).filter(|t| !t.is_empty());
    view! {
        <section class="chat-conversation is-flat">
            <header class="chat-conversation-head">
                <button type="button" class="icon-button chat-back" aria-label="Back to chats" on:click=move |_| { on_close.try_run(()); }><Icon name="back"/></button>
                <span class="chat-channel-mark" aria-hidden="true"><Icon name="chat"/></span>
                <div class="chat-who"><h2 tabindex="-1">{thread.name.clone()}</h2><small><span>{topic.unwrap_or_else(|| "Forum".into())}</span></small></div>
                <button type="button" class="icon-button" aria-label="Channel info" title="Channel info" on:click=move |_| { on_info.try_run(()); }><Icon name="info"/></button>
                <button type="button" class="icon-button chat-close" aria-label="Close chat" on:click=move |_| { on_close.try_run(()); }><Icon name="close"/></button>
            </header>
            <div class="chat-forum"><Posts thread=thread csrf=csrf on_opened=on_opened/></div>
        </section>
    }
}

#[component]
fn NewThread(
    thread_id: String,
    message_id: String,
    csrf: StoredValue<String>,
    on_opened: Callback<ChatThread>,
) -> impl IntoView {
    let name = RwSignal::new(String::new());
    let (busy, error) = (RwSignal::new(false), RwSignal::new(String::new()));
    let from = StoredValue::new((thread_id, message_id));
    let create = move |event: web_sys::SubmitEvent| {
        event.prevent_default();
        let (thread, message) = from.get_value();
        let body = json!({ "threadId": thread, "action": "createThread", "message": message, "name": name.get_untracked().trim() });
        run(csrf, busy, error, body, move |done| {
            if let Some(thread) = done.thread {
                on_opened.try_run(thread);
            }
        });
    };
    view! {
        <form class="chat-link" on:submit=create>
            <label>"Name"<input autofocus required maxlength="100" prop:value=move || name.get() on:input=move |e| name.set(event_target_value(&e))/>
                <small class="chat-hint">"Others can read and answer in it below the message."</small></label>
            {problem(error)}
            <div class="dialog-actions"><button class="primary-button" disabled=move || busy.get() || name.with(|n| n.trim().is_empty())>"Create"</button></div>
        </form>
    }
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct ServerPrefs {
    notify: String,
    quiet_everyone: bool,
    muted_until: f64,
    owner: bool,
    /// How many seconds are left until then: 0 is none, and -1 no end.
    #[serde(skip)]
    left: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct FoundMessage {
    id: String,
    text: String,
    sender_name: String,
    at: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Hit {
    name: String,
    thread_id: String,
    stored: bool,
    message: FoundMessage,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
struct Hits {
    items: Vec<Hit>,
    total: u32,
}

/// What a Discord server tells the user about, looking for its messages, and leaving it.
#[component]
fn ServerSettings(
    thread: ChatThread,
    csrf: StoredValue<String>,
    on_close: Callback<()>,
    on_go: Callback<(String, String)>,
    on_notice: Callback<String>,
) -> impl IntoView {
    let prefs: RwSignal<Option<ServerPrefs>> = RwSignal::new(None);
    let notify = RwSignal::new(String::new());
    let mute = RwSignal::new("0".to_owned());
    let quiet = RwSignal::new(false);
    let query = RwSignal::new(String::new());
    let hits: RwSignal<Option<Hits>> = RwSignal::new(None);
    let (busy, error) = (RwSignal::new(false), RwSignal::new(String::new()));
    let thread_id = StoredValue::new(thread.id.clone());
    let places = expect_context::<Places>();
    spawn_local(async move {
        let id = thread_id.get_value();
        match look::<ServerPrefs>("serverSettings", &[("threadId", &id)]).await {
            Ok(mut p) => {
                let left = ((p.muted_until - js_sys::Date::now()) / 1000.0).max(0.0) as i64;
                p.left = if p.muted_until < 0.0 { -1 } else { left };
                notify.try_set(p.notify.clone());
                quiet.try_set(p.quiet_everyone);
                mute.try_set(p.left.to_string());
                prefs.try_set(Some(p));
            }
            Err(why) => {
                error.try_set(why);
            }
        }
    });
    let save = move |event: web_sys::SubmitEvent| {
        event.prevent_default();
        let seconds: i64 = mute.get_untracked().parse().unwrap_or(0);
        let body = json!({ "threadId": thread_id.get_value(), "action": "serverSettings",
            "notify": notify.get_untracked(), "seconds": seconds, "on": quiet.get_untracked() });
        run(csrf, busy, error, body, move |_| {
            on_notice.try_run("Saved in Discord".into());
            on_close.try_run(());
        });
    };
    let search = move |event: web_sys::SubmitEvent| {
        event.prevent_default();
        busy.set(true);
        error.set(String::new());
        spawn_local(async move {
            let (id, text) = (thread_id.get_value(), query.get_untracked());
            match look::<Hits>("search", &[("threadId", &id), ("text", text.trim())]).await {
                Ok(found) => {
                    hits.try_set(Some(found));
                }
                Err(why) => {
                    error.try_set(why);
                }
            }
            busy.try_set(false);
        });
    };
    let choices = |list: &[(&str, &str)]| -> Vec<(String, String)> {
        let pairs = list.iter().map(|(a, b)| ((*a).to_owned(), (*b).to_owned()));
        pairs.collect()
    };
    let levels = StoredValue::new(choices(&[
        ("all", "Every message"),
        ("mentions", "Only mentions"),
        ("none", "Nothing"),
    ]));
    let mutes = move |p: &ServerPrefs| {
        let mut list = choices(&[
            ("0", "Not muted"),
            ("3600", "For an hour"),
            ("28800", "For 8 hours"),
            ("86400", "For a day"),
            ("-1", "Always"),
        ]);
        if p.left > 0 {
            // It stays as it is, unless something else is chosen.
            let style = [("dateStyle", "medium"), ("timeStyle", "short")];
            let time = local_date_time(p.muted_until, &style);
            list.push((p.left.to_string(), format!("Until {time}")));
        }
        list
    };
    view! {
        {move || prefs.get().map(|p| view! {
            <form class="chat-link" on:submit=save>
                <label>"Notifications"<Select options=levels.get_value() value=notify/></label>
                <label>"Mute"<Select options=mutes(&p) value=mute/></label>
                <label class="check"><input type="checkbox" prop:checked=move || quiet.get() on:change=move |e| quiet.set(event_target_checked(&e))/>"Leave out @everyone and @here"</label>
                <div class="dialog-actions">
                    {(!p.owner).then(|| view! {
                        <button type="button" class="text-button danger" on:click=move |_| {
                            on_close.try_run(());
                            places.change.run(Change {
                                body: json!({ "threadId": thread_id.get_value(), "action": "leaveServer" }),
                                done: "You left the server".into(),
                                ask: Some(("Leave this server?".into(), "Its channels go from Dar too. You need an invite to come back.".into(), "Leave".into())),
                                closes: true,
                            });
                        }>"Leave server\u{2026}"</button>
                    })}
                    <button class="primary-button" disabled=move || busy.get()>"Save"</button>
                </div>
            </form>
        })}
        <form class="chat-link chat-join" on:submit=search>
            <label>"Search on Discord"<input type="search" prop:value=move || query.get() placeholder="Also messages that Dar does not have" on:input=move |e| query.set(event_target_value(&e))/></label>
            <div class="dialog-actions"><button class="secondary-button" disabled=move || busy.get() || query.with(|q| q.trim().is_empty())>"Search"</button></div>
        </form>
        {problem(error)}
        {move || hits.get().map(|found| view! {
            <p class="chat-hint">{format!("{} messages", found.total)}</p>
            <div class="chat-picks" role="list" aria-label="Found on Discord">
                {found.items.into_iter().map(|h| {
                    let time = local_date_time(h.message.at, &[("dateStyle", "medium"), ("timeStyle", "short")]);
                    let target = (h.thread_id.clone(), h.message.id.clone());
                    let body = view! {
                        <span><b>{h.message.sender_name.clone()}</b><span class="chat-post-text">{h.message.text.clone()}</span><small>{format!("#{} \u{b7} {time}", h.name)}</small></span>
                    };
                    view! {
                        <div role="listitem">
                            {if h.stored {
                                view! { <button type="button" class="chat-pick chat-post" on:click=move |_| { on_go.try_run(target.clone()); }>{body}</button> }.into_any()
                            } else {
                                view! { <div class="chat-pick chat-post is-static">{body}</div> }.into_any()
                            }}
                        </div>
                    }
                }).collect_view()}
            </div>
        })}
    }
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Person {
    id: String,
    name: String,
    username: String,
    nick: String,
    bot: bool,
    me: bool,
    pronouns: String,
    bio: String,
    /// `friend`, `blocked`, `incoming`, `outgoing` or nothing.
    relation: String,
    roles: Vec<String>,
    servers: Vec<String>,
    accounts: Vec<String>,
    since: f64,
    joined: f64,
    mutual_friends: u32,
}

#[component]
fn Profile(
    account: String,
    user: String,
    server: String,
    csrf: StoredValue<String>,
    on_opened: Callback<ChatThread>,
    on_notice: Callback<String>,
) -> impl IntoView {
    let person: RwSignal<Option<Person>> = RwSignal::new(None);
    let (busy, error) = (RwSignal::new(false), RwSignal::new(String::new()));
    let ids = StoredValue::new((account.clone(), user.clone(), server));
    let load = move || {
        spawn_local(async move {
            let (account, user, server) = ids.get_value();
            let of = [
                ("accountId", account.as_str()),
                ("user", &user),
                ("server", &server),
            ];
            match look::<Person>("profile", &of).await {
                Ok(p) => {
                    person.try_set(Some(p));
                }
                Err(why) => {
                    error.try_set(why);
                }
            }
        });
    };
    load();
    let act = move |action: &'static str, done: &'static str| {
        let (account, user, _) = ids.get_value();
        let body = json!({ "accountId": account, "action": action, "user": user });
        run(csrf, busy, error, body, move |_| {
            on_notice.try_run(done.into());
            load();
        });
    };
    let write = move |_| {
        let (account, user, _) = ids.get_value();
        busy.set(true);
        let csrf = csrf.get_value();
        spawn_local(async move {
            let body = json!({ "accountId": account, "user": user });
            match api::send::<ChatThread>(&format!("{BASE}/chats"), "POST", Some(body), &csrf).await
            {
                Ok(thread) => {
                    on_opened.try_run(thread);
                }
                Err(cause) => {
                    error.try_set(cause.message);
                }
            }
            busy.try_set(false);
        });
    };
    let face = StoredValue::new(Face::person(&account, &user));
    view! {
        <div class="chat-link">
            {problem(error)}
            {move || match person.get() {
                None => error.with(String::is_empty).then(|| view! { <p class="chat-hint" role="status">"Loading\u{2026}"</p> }).into_any(),
                Some(p) => {
                    let day = |at: f64| (at > 0.0).then(|| local_date_time(at, &[("dateStyle", "medium")]));
                    let rows = [
                        ("contacts", "Roles", Some(p.roles.join(", "))),
                        ("clock", "On Discord since", day(p.since)),
                        ("clock", "Here since", day(p.joined)),
                        ("hash", "Servers you share", Some(p.servers.join(", "))),
                        ("contacts", "Friends you share", (p.mutual_friends > 0).then(|| p.mutual_friends.to_string())),
                        ("link", "Accounts", Some(p.accounts.join(", "))),
                    ];
                    let about = [p.username.clone(), p.nick.clone(), p.pronouns.clone(), if p.bot { "Bot".into() } else { String::new() }];
                    let about: Vec<String> = about.into_iter().filter(|a| !a.is_empty()).collect();
                    let friend = match p.relation.as_str() {
                        "friend" => Some(("removeFriend", "Remove friend", "Not a friend any more")),
                        "incoming" => Some(("acceptFriend", "Accept request", "You are friends")),
                        "outgoing" => Some(("removeFriend", "Take the request back", "Request taken back")),
                        "blocked" => None,
                        _ => Some(("addFriend", "Add friend", "Friend request sent")),
                    };
                    let blocked = p.relation == "blocked";
                    view! {
                        <div class="chat-info-hero">
                            <ChatAvatar name=p.name.clone() group=false size="is-large" face=face.get_value()/>
                            <h3>{p.name.clone()}</h3>
                            <p>{about.join(" \u{b7} ")}</p>
                        </div>
                        {(!p.bio.is_empty()).then(|| view! { <p class="chat-info-topic">{p.bio.clone()}</p> })}
                        <dl class="chat-info-card">
                            {rows.into_iter().filter_map(|(icon, label, value)| {
                                let value = value.filter(|v| !v.is_empty())?;
                                Some(view! { <div><dt><Icon name=icon/>{label}</dt><dd>{value}</dd></div> })
                            }).collect_view()}
                        </dl>
                        {(!p.me).then(|| view! {
                            <div class="dialog-actions">
                                <button type="button" class="text-button danger" disabled=move || busy.get() on:click=move |_| if blocked { act("unblock", "Unblocked") } else { act("block", "Blocked") }>{if blocked { "Unblock" } else { "Block" }}</button>
                                {friend.map(|(action, label, done)| view! {
                                    <button type="button" class="secondary-button" disabled=move || busy.get() on:click=move |_| act(action, done)>{label}</button>
                                })}
                                <button type="button" class="primary-button" disabled=move || busy.get() on:click=write>"Message"</button>
                            </div>
                        })}
                    }.into_any()
                }
            }}
        </div>
    }
}
