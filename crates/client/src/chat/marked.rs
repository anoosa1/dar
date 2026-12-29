//! Lists of messages someone marked: starred in an account, or pinned in a chat.

use leptos::prelude::*;
use leptos::task::spawn_local;
use serde::Deserialize;

use super::presence::Face;
use super::{
    BASE, ChatAvatar, ChatMessage, ChatThread, list_time, message_of, search_params,
    thread_display_name,
};
use crate::api;
use crate::ui::EditorPane;

#[derive(Clone, PartialEq, Deserialize)]
struct Marked {
    thread: ChatThread,
    message: ChatMessage,
}

#[component]
pub fn MarkedPane(
    pinned: bool,
    /// The chat's ID for pinned messages, the account's for starred ones.
    id: String,
    on_close: Callback<()>,
    /// Opens a chat at a message.
    on_open: Callback<(String, String)>,
) -> impl IntoView {
    #[derive(Deserialize)]
    struct Items {
        items: Vec<Marked>,
    }
    let found: RwSignal<Option<Result<Vec<Marked>, String>>> = RwSignal::new(None);
    spawn_local(async move {
        let key = if pinned { "threadId" } else { "accountId" };
        let url = format!("{BASE}/marked?{}", search_params(&[(key, &id)]));
        let result = api::get::<Items>(&url).await;
        found.try_set(Some(result.map(|r| r.items).map_err(|e| message_of(&e))));
    });
    let title = if pinned {
        "Pinned messages"
    } else {
        "Starred messages"
    };
    view! {
        <EditorPane title=title on_close=on_close>
            {move || match found.get() {
                None => view! { <p class="chat-hint" role="status">"Loading\u{2026}"</p> }.into_any(),
                Some(Err(e)) => view! { <p class="error" role="alert">{e}</p> }.into_any(),
                Some(Ok(list)) if list.is_empty() => view! {
                    <p class="chat-hint">
                        {if pinned {
                            "Nothing is pinned in this chat. Pin a message from its menu."
                        } else {
                            "No starred messages. Star one from its menu to find it here."
                        }}
                    </p>
                }.into_any(),
                Some(Ok(list)) => view! {
                    <div class="chat-picks" role="list" aria-label=title>
                        {list.into_iter().map(|Marked { thread, message }| {
                            let who = if message.from_me { "You".to_owned() } else { message.sender_name.clone() };
                            let chat = thread_display_name(&thread);
                            let line = match (pinned, who.is_empty()) {
                                (true, _) => list_time(message.at),
                                (false, true) => format!("{chat} \u{b7} {}", list_time(message.at)),
                                (false, false) => format!("{who} in {chat} \u{b7} {}", list_time(message.at)),
                            };
                            let face = if message.sender.is_empty() { Face::chat(&thread) } else { Face::person(&thread.account_id, &message.sender) };
                            let heading = if who.is_empty() { chat } else { who };
                            let target = (thread.id.clone(), message.message_id.clone());
                            view! {
                                <div role="listitem">
                                    <button type="button" class="chat-pick" on:click=move |_| { on_open.try_run(target.clone()); }>
                                        <ChatAvatar name=heading.clone() group=false size="is-small" face=face/>
                                        <span>
                                            <b>{message.summary()}</b>
                                            <small>{if pinned { format!("{heading} \u{b7} {line}") } else { line }}</small>
                                        </span>
                                    </button>
                                </div>
                            }
                        }).collect_view()}
                    </div>
                }.into_any(),
            }}
        </EditorPane>
    }
}
