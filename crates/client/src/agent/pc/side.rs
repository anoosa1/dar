//! Side chats: threads beside the open one that know what was said there and do not disturb it.

use dar_agent_protocol::Runner;
use leptos::prelude::*;
use leptos::task::spawn_local;

use super::composer::Habits;
use super::store::Pcs;
use super::thread::PcThread;
use crate::agent::workspace::{AgentThread, SlashCommand};
use crate::api::BrowserSession;
use crate::icons::Icon;
use crate::random_uuid;
use crate::ui::{ActionMenu, MenuAction};

#[component]
pub fn SideChats(
    pcs: Pcs,
    session: BrowserSession,
    #[prop(into)] runner: Signal<Option<Runner>>,
    /// The open thread.
    #[prop(into)]
    thread: Signal<Option<String>>,
    /// Its side chats, newest first.
    #[prop(into)]
    chats: Signal<Vec<AgentThread>>,
    habits: Habits,
    #[prop(into)] own_commands: Signal<Vec<SlashCommand>>,
    on_created: Callback<AgentThread>,
    /// Shows a side chat as the main thread.
    on_open: Callback<AgentThread>,
    /// Shows any other thread.
    on_other: Callback<String>,
    on_delete: Callback<AgentThread>,
) -> impl IntoView {
    let own = Pcs::beside(pcs, &session);
    let chosen: RwSignal<Option<String>> = RwSignal::new(None);
    let busy = RwSignal::new(false);
    let error = RwSignal::new(String::new());
    let shown = Memo::new(move |_| {
        chats.with(|list| {
            let wanted = chosen.get();
            list.iter()
                .find(|t| Some(&t.id) == wanted.as_ref())
                .or(list.first())
                .cloned()
        })
    });
    let shown_id = Memo::new(move |_| shown.with(|t| t.as_ref().map(|t| t.id.clone())));
    Effect::new(move |_| own.watch(shown_id.get()));
    Effect::new(move |_| {
        thread.track();
        chosen.set(None);
        error.set(String::new());
    });
    let start = move || {
        let Some(from) = thread.get_untracked().filter(|_| !busy.get_untracked()) else {
            return;
        };
        busy.set(true);
        error.set(String::new());
        spawn_local(async move {
            let id = random_uuid();
            match pcs.side_chat::<AgentThread>(&from, &id).await {
                Ok(mut row) => {
                    row.side_of = Some(from);
                    chosen.try_set(Some(id));
                    on_created.run(row);
                }
                Err(e) => {
                    error.try_set(e.message);
                }
            }
            busy.try_set(false);
        });
    };
    let incoming = RwSignal::new(None);
    let chips = RwSignal::new(Vec::new());
    view! {
        <div class="pc-side">
            {move || shown.get().map(|chat| {
                let (open, delete) = (StoredValue::new(chat.clone()), StoredValue::new(chat.clone()));
                view! {
                    <div class="pc-side-bar">
                        <ActionMenu label="Side chats" actions=Callback::new(move |()| {
                            chats.get().into_iter().map(|t| {
                                let current = shown_id.get_untracked().as_ref() == Some(&t.id);
                                MenuAction::new(t.title, "chat").current(current).run(move || chosen.set(Some(t.id.clone())))
                            }).collect()
                        })>
                            <span>{chat.title}</span><Icon name="chevron"/>
                        </ActionMenu>
                        <button type="button" class="icon-button" aria-label="New side chat" title="New side chat" disabled=busy on:click=move |_| start()><Icon name="plus"/></button>
                        <button type="button" class="icon-button" aria-label="Open as the main thread" title="Open as the main thread" on:click=move |_| on_open.run(open.get_value())><Icon name="external"/></button>
                        <button type="button" class="icon-button" aria-label="Delete side chat" title="Delete side chat"
                            disabled=move || own.state.with(|s| s.status.active()) on:click=move |_| on_delete.run(delete.get_value())><Icon name="trash"/></button>
                    </div>
                }
            })}
            {move || { let e = error.get(); (!e.is_empty()).then(|| view! { <p class="error" role="alert">{e}</p> }) }}
            {move || match shown_id.get() {
                Some(id) => view! {
                    <PcThread
                        pcs=own
                        runner=runner
                        project_name=String::new()
                        draft_key=format!("dar.agent.draft.side.{id}")
                        habits=habits
                        own_commands=own_commands
                        incoming=incoming
                        chips=chips
                        on_forked=on_open
                        on_open=on_other
                        side=true
                    />
                }.into_any(),
                None => view! {
                    <div class="agent-review-empty">
                        <Icon name="chat"/>
                        <h3>"Side chat"</h3>
                        <p>"Ask something without disturbing this thread. The side chat knows what was said here so far, and asks before it changes a file."</p>
                        <button type="button" class="primary-button" disabled=move || busy.get() || thread.with(Option::is_none) on:click=move |_| start()>"Start a side chat"</button>
                    </div>
                }.into_any(),
            }}
        </div>
    }
}
