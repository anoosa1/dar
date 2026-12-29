//! What chat info can change: a group's name, rules, invite link and people, how long messages
//! stay, and blocking someone. Also who is in a Discord channel.

use leptos::prelude::*;
use leptos::task::spawn_local;
use serde::Deserialize;
use serde_json::{Value, json};

use super::model::{
    ChatAvatar, ChatInfo, ChatInfoGroup, ChatMember, ChatThread, phone_of, window_clipboard_write,
};
use super::places::{Change, MemberList, Place, Places, Someone, look, manage};
use super::presence::Face;
use crate::icons::Icon;
use crate::ui::{ActionMenu, MenuAction, Select};

/// How long messages stay, as WhatsApp offers it.
const STAY: [(&str, &str); 4] = [
    ("0", "Always"),
    ("86400", "24 hours"),
    ("604800", "7 days"),
    ("7776000", "90 days"),
];

#[derive(Default, Deserialize)]
#[serde(default)]
struct Timer {
    seconds: i64,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Blocked {
    items: Vec<Someone>,
}

fn change(thread_id: &str, action: &str, mut more: Value, done: &str) -> Change {
    more["threadId"] = json!(thread_id);
    more["action"] = json!(action);
    Change {
        body: more,
        done: done.into(),
        ..Change::default()
    }
}

/// How long messages stay in this chat.
#[component]
fn Disappearing(thread_id: String, seconds: i64) -> impl IntoView {
    let places = expect_context::<Places>();
    let options: Vec<(String, String)> = STAY
        .iter()
        .map(|(value, label)| ((*value).to_owned(), (*label).to_owned()))
        .collect();
    let value = RwSignal::new(seconds.to_string());
    view! {
        <div class="chat-setting">
            <span>"Messages stay"</span>
            <Select
                options=options
                value=value
                aria_label="Messages stay"
                on_change=Callback::new(move |next: String| {
                    let seconds: i64 = next.parse().unwrap_or(0);
                    let done = if seconds == 0 { "New messages stay" } else { "New messages disappear by themselves" };
                    places.change.run(change(&thread_id, "disappearing", json!({ "seconds": seconds }), done));
                })
            />
        </div>
    }
}

/// A group's rules, its invite link, and leaving it.
#[component]
pub fn GroupManage(
    thread: ChatThread,
    group: ChatInfoGroup,
    csrf: StoredValue<String>,
) -> impl IntoView {
    let places = expect_context::<Places>();
    let id = StoredValue::new(thread.id.clone());
    let editing = RwSignal::new(false);
    let name = RwSignal::new(group.name.clone());
    let topic = RwSignal::new(group.topic.clone());
    let link = RwSignal::new(String::new());
    let error = RwSignal::new(String::new());
    let busy = RwSignal::new(false);
    let before = StoredValue::new((group.name.clone(), group.topic.clone()));
    let may_edit = group.admin || !group.locked;
    let save = move |event: web_sys::SubmitEvent| {
        event.prevent_default();
        let (old_name, old_topic) = before.get_value();
        let (new_name, new_topic) = (name.get_untracked(), topic.get_untracked());
        busy.set(true);
        error.set(String::new());
        let csrf = csrf.get_value();
        spawn_local(async move {
            let thread = id.get_value();
            let mut wishes = Vec::new();
            if new_name.trim() != old_name {
                wishes.push(
                    json!({ "threadId": thread, "action": "rename", "name": new_name.trim() }),
                );
            }
            if new_topic.trim() != old_topic {
                wishes.push(
                    json!({ "threadId": thread, "action": "describe", "text": new_topic.trim() }),
                );
            }
            let mut problem = String::new();
            for wish in wishes {
                if let Err(why) = manage(&csrf, wish).await {
                    problem = why;
                    break;
                }
            }
            if problem.is_empty() {
                editing.try_set(false);
                places.refresh.run(());
            }
            error.try_set(problem);
            busy.try_set(false);
        });
    };
    let show_link = move |_| {
        error.set(String::new());
        spawn_local(async move {
            match look::<super::places::Managed>("invite", &[("threadId", &id.get_value())]).await {
                Ok(found) => {
                    link.try_set(found.link);
                }
                Err(why) => {
                    error.try_set(why);
                }
            }
        });
    };
    let reset = move |_| {
        let mut wish = change(
            &id.get_value(),
            "resetInvite",
            json!({}),
            "The old link no longer works",
        );
        wish.ask = Some((
            "Make a new invite link?".into(),
            "The link people have now stops working.".into(),
            "New link".into(),
        ));
        link.set(String::new());
        places.change.run(wish);
    };
    let leave = move |_| {
        let mut wish = change(
            &id.get_value(),
            "leaveGroup",
            json!({}),
            "You left the group",
        );
        wish.ask = Some((
            "Leave this group?".into(),
            "You get no more messages from it. What was written stays in Dar.".into(),
            "Leave".into(),
        ));
        places.change.run(wish);
    };
    let switch = move |label: &'static str, action: &'static str, on: bool| {
        view! {
            <label class="ui-switch chat-setting">
                <span>{label}</span>
                <input type="checkbox" role="switch" prop:checked=on on:change=move |e| {
                    let on = event_target_checked(&e);
                    places.change.run(change(&id.get_value(), action, json!({ "on": on }), "Saved for everyone in the group"));
                }/>
            </label>
        }
    };
    view! {
        <div class="chat-manage">
            {may_edit.then(|| view! {
                {move || if editing.get() {
                    view! {
                        <form class="chat-manage-edit" on:submit=save>
                            <label>"Name"<input autofocus required maxlength="100" prop:value=move || name.get() on:input=move |e| name.set(event_target_value(&e))/></label>
                            <label>"Description"<textarea rows="3" maxlength="2048" prop:value=move || topic.get() on:input=move |e| topic.set(event_target_value(&e))></textarea></label>
                            <div class="dialog-actions">
                                <button type="button" class="text-button" on:click=move |_| editing.set(false)>"Cancel"</button>
                                <button class="primary-button" disabled=move || busy.get() || name.with(|n| n.trim().is_empty())>"Save"</button>
                            </div>
                        </form>
                    }.into_any()
                } else {
                    view! {
                        <button type="button" class="chat-manage-row" on:click=move |_| editing.set(true)><Icon name="pencil"/>"Edit name and description"</button>
                    }.into_any()
                }}
            })}
            {move || {
                let text = link.get();
                if text.is_empty() {
                    view! {
                        <button type="button" class="chat-manage-row" on:click=show_link><Icon name="link"/>"Invite link"</button>
                    }.into_any()
                } else {
                    let copied = text.clone();
                    view! {
                        <div class="chat-invite">
                            <code>{text}</code>
                            <button type="button" class="text-button" on:click=move |_| window_clipboard_write(&copied)>"Copy"</button>
                            <button type="button" class="text-button" on:click=reset>"New link\u{2026}"</button>
                        </div>
                    }.into_any()
                }
            }}
            {move || (!error.with(String::is_empty)).then(|| view! { <p class="error" role="alert">{error.get()}</p> })}
            {may_edit.then(|| view! { <Disappearing thread_id=id.get_value() seconds=group.disappearing/> })}
            {group.admin.then(|| view! {
                {switch("Only admins write", "announce", group.announce)}
                {switch("Only admins edit the group", "locked", group.locked)}
            })}
            <button type="button" class="chat-manage-row danger" on:click=leave><Icon name="logout"/>"Leave group\u{2026}"</button>
        </div>
    }
}

/// How long messages stay with one person on WhatsApp, and blocking them.
#[component]
pub fn PersonManage(thread: ChatThread) -> impl IntoView {
    let places = expect_context::<Places>();
    let id = StoredValue::new(thread.id.clone());
    let jid = StoredValue::new(thread.jid.clone());
    let seconds: RwSignal<Option<i64>> = RwSignal::new(None);
    let blocked: RwSignal<Option<bool>> = RwSignal::new(None);
    spawn_local(async move {
        let of = id.get_value();
        let found = look::<Timer>("disappearing", &[("threadId", &of)]).await;
        seconds.try_set(found.ok().map(|t| t.seconds));
        if let Ok(list) = look::<Blocked>("blocked", &[("threadId", &of)]).await {
            let me = jid.try_get_value().unwrap_or_default();
            blocked.try_set(Some(list.items.iter().any(|p| p.jid == me)));
        }
    });
    let block = move |on: bool| {
        let user = json!({ "user": jid.get_value() });
        let mut wish = if on {
            change(&id.get_value(), "block", user, "Blocked")
        } else {
            change(&id.get_value(), "unblock", user, "Unblocked")
        };
        if on {
            wish.ask = Some((
                "Block this person?".into(),
                "They can't call or message you on WhatsApp any more, and are not told.".into(),
                "Block".into(),
            ));
        } else {
            blocked.set(Some(false));
        }
        places.change.run(wish);
    };
    view! {
        <div class="chat-manage">
            {move || seconds.get().map(|s| view! { <Disappearing thread_id=id.get_value() seconds=s/> })}
            {move || blocked.get().map(|is| view! {
                <button type="button" class="chat-manage-row danger" on:click=move |_| block(!is)>
                    <Icon name="lock"/>{if is { "Unblock" } else { "Block\u{2026}" }}
                </button>
            })}
        </div>
    }
}

/// The people of a WhatsApp group, with what an admin can do about each.
#[component]
pub fn GroupMembers(info: ChatInfo) -> impl IntoView {
    let places = expect_context::<Places>();
    let account = info.account.id.clone();
    let mine = StoredValue::new(info.account.jid.clone());
    let id = StoredValue::new(info.thread.id.clone());
    let group = info.group.clone().unwrap_or_default();
    let admin = group.admin;
    let actions = move |member: &ChatMember, shown: &str| -> Vec<MenuAction> {
        let act = |label: &str, icon: &'static str, action: &'static str, done: String| {
            let body = json!({ "people": [member.jid] });
            let wish = change(&id.get_value(), action, body, &done);
            MenuAction::new(label, icon).run(move || {
                places.change.run(wish.clone());
            })
        };
        vec![
            if member.admin {
                act(
                    "Take admin away",
                    "contacts",
                    "demote",
                    format!("{shown} is no longer an admin"),
                )
            } else {
                act(
                    "Make admin",
                    "contacts",
                    "promote",
                    format!("{shown} is an admin now"),
                )
            },
            act(
                "Remove from group",
                "trash",
                "remove",
                format!("{shown} was removed"),
            )
            .danger(),
        ]
    };
    view! {
        <h4 class="chat-info-heading">{format!("Members \u{b7} {}", group.members.len())}</h4>
        {(!info.group_error.is_empty()).then(|| view! { <p class="chat-hint">{info.group_error.clone()}</p> })}
        {admin.then(|| view! {
            <button type="button" class="chat-manage-row" on:click=move |_| places.open.run(Place::AddPeople(id.get_value()))><Icon name="plus"/>"Add people"</button>
        })}
        <ul class="chat-info-members">
            {group.members.into_iter().map(|member| {
                let shown = Some(member.name.clone())
                    .filter(|n| !n.is_empty())
                    .or_else(|| Some(phone_of(&member.jid)).filter(|p| !p.is_empty()))
                    .unwrap_or_else(|| "Unknown".into());
                let avatar_name = if member.name.is_empty() { member.jid.clone() } else { member.name.clone() };
                let is_me = mine.with_value(|m| *m == member.jid);
                let face = Face::person(&account, &member.jid);
                let is_admin = member.admin;
                let label = format!("Actions for {shown}");
                let name = shown.clone();
                view! {
                    <li>
                        <ChatAvatar name=avatar_name group=false size="is-tiny" face=face/>
                        <span class="chat-member-name">{shown}</span>
                        {is_admin.then(|| view! { <small>"Admin"</small> })}
                        {(admin && !is_me).then(|| view! {
                            <ActionMenu label=label actions=Callback::new(move |_| actions(&member, &name))><Icon name="more"/></ActionMenu>
                        })}
                    </li>
                }
            }).collect_view()}
        </ul>
    }
}

/// Who is in a Discord channel or chat, by role; the server has more than it shows at once.
#[component]
pub fn ServerMembers(thread: ChatThread) -> impl IntoView {
    let places = expect_context::<Places>();
    let list: RwSignal<Option<Result<MemberList, String>>> = RwSignal::new(None);
    let account = StoredValue::new(thread.account_id.clone());
    let server = StoredValue::new(thread.server_id.clone());
    let id = thread.id.clone();
    spawn_local(async move {
        list.try_set(Some(look("members", &[("threadId", &id)]).await));
    });
    move || match list.get() {
        None => view! { <p class="chat-hint" role="status">"Loading\u{2026}"</p> }.into_any(),
        Some(Err(why)) => view! { <p class="error" role="alert">{why}</p> }.into_any(),
        Some(Ok(found)) => {
            let shown: usize = found.groups.iter().map(|g| g.people.len()).sum();
            let more = (found.total as usize).saturating_sub(shown);
            view! {
                {found.groups.into_iter().map(|g| view! {
                    <h4 class="chat-info-heading">{format!("{} \u{b7} {}", g.name, g.count)}</h4>
                    <ul class="chat-info-members">
                        {g.people.into_iter().map(|p| {
                            let id = p.id.clone();
                            let state = match p.state.as_str() {
                                "online" => "Online",
                                "idle" => "Away",
                                "dnd" => "Do not disturb",
                                _ => "",
                            };
                            view! {
                                <li>
                                    <button type="button" class="chat-member" on:click=move |_| {
                                        places.open.run(Place::Profile(account.get_value(), id.clone(), server.get_value()));
                                    }>
                                        <ChatAvatar name=p.name.clone() group=false size="is-tiny" face=Face::person(&account.get_value(), &p.id)/>
                                        <span class="chat-member-name">{p.name.clone()}</span>
                                        {(p.bot || !state.is_empty()).then(|| view! { <small>{if p.bot { "Bot" } else { state }}</small> })}
                                    </button>
                                </li>
                            }
                        }).collect_view()}
                    </ul>
                }).collect_view()}
                {(more > 0).then(|| view! { <p class="chat-hint">{format!("and {more} more in this server")}</p> })}
            }.into_any()
        }
    }
}
