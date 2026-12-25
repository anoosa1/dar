//! An open thread on a PC, the start of a new one, and the details beside it.

use dar_agent_protocol::{LinkKind, Runner, ThreadStatus};
use leptos::html;
use leptos::prelude::*;
use leptos::task::spawn_local;
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;

use super::ask::Waiting;
use super::composer::{Composer, Habits, NewThread};
use super::entries::{Conversation, Entries, origin, outcome};
use super::find::Find;
use super::review::WorkTree;
use super::store::{Kind, Pcs};
use crate::agent::surfaces::ContextChip;
use crate::agent::workspace::{
    AgentProject, AgentThread, ProjectMark, SlashCommand, duration, effort_label, provider_name,
    request_animation_frame, scroll_into_view_block, tokens, use_now,
};
use crate::git::diff::DiffStat;
use crate::icons::Icon;

/// How close to the end still counts as reading the end.
const NEAR: i32 = 48;

#[component]
pub fn PcThread(
    pcs: Pcs,
    #[prop(into)] runner: Signal<Option<Runner>>,
    #[prop(into)] project_name: Signal<String>,
    draft_key: String,
    habits: Habits,
    #[prop(into)] own_commands: Signal<Vec<SlashCommand>>,
    incoming: RwSignal<Option<String>>,
    chips: RwSignal<Vec<ContextChip>>,
    /// Shows what a turn changed.
    #[prop(optional)]
    review: Option<Callback<String>>,
    /// Shows the preview.
    #[prop(optional)]
    preview: Option<Callback<()>>,
    /// Shows a file.
    #[prop(optional)]
    file: Option<Callback<String>>,
    on_forked: Callback<AgentThread>,
    #[prop(optional)] find_open: Option<RwSignal<bool>>,
    /// Shows another thread.
    on_open: Callback<String>,
    /// Threads that this one's agent started, newest first.
    #[prop(optional, into)]
    started: Signal<Vec<AgentThread>>,
    /// Shown beside the main thread.
    #[prop(optional)]
    side: bool,
) -> impl IntoView {
    let found = RwSignal::new(None::<String>);
    let active = Memo::new(move |_| pcs.state.with(|s| s.status.active()));
    let agent = Memo::new(move |_| {
        pcs.state
            .with(|s| provider_name(&s.settings.model).to_owned())
    });
    let carry_out = RwSignal::new(false);
    provide_context(Conversation {
        pcs,
        agent,
        active,
        review,
        preview,
        file,
        found,
        forked: on_forked,
        carry_out: Callback::new(move |()| carry_out.set(true)),
        open: on_open,
    });

    let viewport = NodeRef::<html::Div>::new();
    let content = NodeRef::<html::Div>::new();
    let following = RwSignal::new(true);
    let last_top = StoredValue::new(0);
    let earlier_busy = RwSignal::new(false);
    let earlier_error = RwSignal::new(String::new());

    // A message that was sent is shown, wherever the user was reading.
    let sent = Memo::new(move |_| {
        pcs.rows.with(|rows| {
            // Not one that came from elsewhere.
            let last = rows
                .iter()
                .rev()
                .find(|r| r.kind == Kind::User && r.entry.with_untracked(|e| origin(e).is_none()));
            last.map(|r| r.id.clone())
        })
    });
    Effect::new(move |before: Option<Option<String>>| {
        let now = sent.get();
        if before.is_some_and(|b| b != now) {
            following.set(true);
        }
        now
    });
    Effect::new(move |_| {
        let (Some(id), Some(viewport)) = (found.get(), viewport.get_untracked()) else {
            return;
        };
        following.set(viewport.scroll_height() - viewport.client_height() < NEAR);
        if let Ok(Some(el)) = viewport.query_selector(&format!("[data-entry=\"{id}\"]")) {
            scroll_into_view_block(&el, web_sys::ScrollLogicalPosition::Center);
        }
    });
    // Stay at the end while the user reads there.
    Effect::new(move |_| {
        let (Some(viewport), Some(content)) = (viewport.get(), content.get()) else {
            return;
        };
        let element = viewport.clone();
        let callback = Closure::<dyn FnMut()>::new(move || {
            if following.try_get_untracked() == Some(true) {
                element.set_scroll_top(element.scroll_height());
            }
        });
        let observer =
            web_sys::ResizeObserver::new(callback.as_ref().unchecked_ref()).expect("observer");
        observer.observe(&content);
        observer.observe(&viewport);
        let kept = send_wrapper::SendWrapper::new((observer, callback));
        on_cleanup(move || kept.take().0.disconnect());
    });

    let earlier = move || {
        if earlier_busy.get_untracked() || pcs.next_before.with_untracked(Option::is_none) {
            return;
        }
        earlier_busy.set(true);
        earlier_error.set(String::new());
        spawn_local(async move {
            let answer = pcs.earlier().await;
            // The page still shows the old entries here; keep them where they are.
            if let Some(viewport) = viewport.try_get_untracked().flatten() {
                let (height, top) = (viewport.scroll_height(), viewport.scroll_top());
                request_animation_frame(move || {
                    viewport.set_scroll_top(top + viewport.scroll_height() - height);
                });
            }
            if let Err(e) = answer {
                earlier_error.try_set(e.message);
            }
            earlier_busy.try_set(false);
        });
    };

    let empty = Memo::new(move |_| {
        !pcs.loading.get() && pcs.error.with(String::is_empty) && pcs.rows.with(Vec::is_empty)
    });

    view! {
        {find_open.map(|open| move || open.get().then(|| view! {
            <Find pcs=pcs found=found on_close=Callback::new(move |()| open.set(false))/>
        }))}
        <div class="agent-timeline-wrap">
            <div node_ref=viewport class="agent-conversation" aria-label="Conversation" aria-busy=move || pcs.loading.get().to_string()
                on:scroll=move |_| {
                    let Some(el) = viewport.get_untracked() else { return };
                    let top = el.scroll_top();
                    let end = el.scroll_height() - top - el.client_height() < NEAR;
                    // Only going up leaves the end; text that arrives also moves it away.
                    let up = top < last_top.get_value();
                    last_top.set_value(top);
                    if following.get_untracked() != end && (end || up) {
                        following.set(end);
                    }
                    if !end && el.scroll_top() < 160 && earlier_error.with_untracked(String::is_empty) {
                        earlier();
                    }
                }>
                <div class="agent-timeline-content" node_ref=content>
                    {move || {
                        let error = pcs.error.get();
                        (!error.is_empty()).then(|| view! { <p class="error" role="alert">{error}" Trying again\u{2026}"</p> })
                    }}
                    {move || (pcs.loading.get() && pcs.error.with(String::is_empty)).then(|| view! { <p class="muted" role="status">"Loading conversation\u{2026}"</p> })}
                    {move || pcs.next_before.with(Option::is_some).then(|| view! {
                        <button type="button" class="text-button" disabled=earlier_busy on:click=move |_| earlier()>
                            {move || if earlier_busy.get() { "Loading\u{2026}" } else { "Load earlier messages" }}
                        </button>
                    })}
                    {move || { let e = earlier_error.get(); (!e.is_empty()).then(|| view! { <p class="error" role="alert">{e}</p> }) }}
                    {move || empty.get().then(|| if side {
                        view! { <p class="pc-notice">"This side chat knows the main thread up to when it started. Ask away."</p> }.into_any()
                    } else {
                        view! {
                            <div class="agent-empty agent-hero">
                                <h2>"What should we do in "<strong>{project_name}</strong>"?"</h2>
                            </div>
                        }.into_any()
                    })}
                    <Entries/>
                    <Progress runner=runner/>
                </div>
            </div>
            {move || (!pcs.live.get()).then(|| view! { <p class="pc-reconnecting" role="status">"Reconnecting\u{2026}"</p> })}
            {move || (!following.get()).then(|| view! {
                <button type="button" class="agent-jump secondary-button" on:click=move |_| {
                    following.set(true);
                    if let Some(el) = viewport.get_untracked() { el.set_scroll_top(el.scroll_height()); }
                }>"Jump to latest "<Icon name="download"/></button>
            })}
        </div>
        <Started threads=started on_open=on_open/>
        <Waiting/>
        <Composer pcs=pcs runner=runner draft_key=draft_key habits=habits own_commands=own_commands
            incoming=incoming chips=chips carry_out=carry_out side=side/>
    }
}

/// The agents this thread's agent has at work, and those that are done.
#[component]
fn Started(threads: Signal<Vec<AgentThread>>, on_open: Callback<String>) -> impl IntoView {
    let how = |t: &AgentThread| match t.run_status.as_deref() {
        _ if t.waiting => ("Needs you", "is-waiting"),
        Some("queued" | "running") => ("Working", "is-working"),
        Some("failed") => ("Failed", "is-failed"),
        Some("cancelled" | "interrupted") => ("Stopped", ""),
        _ => ("Done", ""),
    };
    let count = Memo::new(move |_| {
        threads.with(|list| {
            let working = list.iter().filter(|t| how(t).1.starts_with("is-w")).count();
            (working, list.len())
        })
    });
    let chosen: RwSignal<Option<bool>> = RwSignal::new(None);
    let open = Memo::new(move |_| chosen.get().unwrap_or_else(|| count.get().0 > 0));
    view! {
        {move || (count.get().1 > 0).then(|| view! {
            <section class="pc-started" aria-label="Agents started here">
                <button type="button" class="agent-work-toggle" aria-expanded=move || open.get().to_string()
                    on:click=move |_| chosen.set(Some(!open.get_untracked()))>
                    <Icon name="agent"/>
                    <span>{move || {
                        let (working, all) = count.get();
                        let agents = if all == 1 { "1 agent".to_owned() } else { format!("{all} agents") };
                        if working > 0 { format!("{agents} \u{b7} {working} working") } else { format!("{agents} \u{b7} done") }
                    }}</span>
                    <Icon name="chevron"/>
                </button>
                {move || open.get().then(|| view! {
                    <ul>
                        {threads.get().into_iter().map(|t| {
                            let (words, class) = how(&t);
                            view! {
                                <li><button type="button" on:click=move |_| on_open.run(t.id.clone())>
                                    <span>{t.title.clone()}</span><small class=class>{words}</small>
                                </button></li>
                            }
                        }).collect_view()}
                    </ul>
                })}
            </section>
        })}
    }
}

/// The last line while a turn goes on.
#[component]
fn Progress(#[prop(into)] runner: Signal<Option<Runner>>) -> impl IntoView {
    let thread = expect_context::<Conversation>();
    let status = Memo::new(move |_| thread.pcs.state.with(|s| s.status));
    let now = use_now(thread.active.into(), 1000);
    let since = Memo::new(move |_| {
        thread.pcs.rows.with(|rows| {
            let turn = rows.iter().rev().find(|r| r.kind == Kind::User)?;
            Some(turn.entry.with_untracked(|e| e.created_at))
        })
    });
    let words = move || match status.get() {
        ThreadStatus::Idle => None,
        ThreadStatus::Waiting => Some("Waiting for you".to_owned()),
        ThreadStatus::Queued => Some(match runner.get() {
            Some(r) if !r.online => format!("Waiting for {}", r.name),
            _ => "Starting\u{2026}".into(),
        }),
        ThreadStatus::Running => Some(match since.get() {
            Some(since) => format!("Working for {}", duration((now.get() - since).max(0.0))),
            None => "Working\u{2026}".into(),
        }),
    };
    view! {
        <p class="pc-progress" role="status" aria-live="off">
            {move || words().map(|words| view! { <span class="agent-pulse" aria-hidden="true"/><span>{words}</span> })}
        </p>
    }
}

/// The start of a thread in a project on a PC.
#[component]
pub fn PcDraft(
    pcs: Pcs,
    #[prop(into)] runner: Signal<Option<Runner>>,
    project: AgentProject,
    folder: String,
    draft_key: String,
    habits: Habits,
    #[prop(into)] own_commands: Signal<Vec<SlashCommand>>,
    incoming: RwSignal<Option<String>>,
    chips: RwSignal<Vec<ContextChip>>,
    on_choose_project: Callback<()>,
    on_created: Callback<AgentThread>,
) -> impl IntoView {
    let name = project.name;
    view! {
        <div class="agent-draft">
            <div class="agent-hero">
                <h2>
                    "What should we do in "
                    <button type="button" class="agent-hero-project" aria-label=format!("Project: {name}. Change project") on:click=move |_| on_choose_project.run(())>
                        <ProjectMark name=name.clone()/>{name.clone()}<Icon name="chevron"/>
                    </button>
                    "?"
                </h2>
                <p>{move || runner.get().map(|r| format!("On {}", r.name))}</p>
            </div>
            <Composer pcs=pcs runner=runner draft_key=draft_key habits=habits own_commands=own_commands
                incoming=incoming chips=chips
                new=Some(NewThread { project_id: project.id, folder, on_created })/>
        </div>
    }
}

/// What the details panel says about a thread on a PC, below the project.
#[component]
pub fn PcDetails(
    pcs: Pcs,
    #[prop(into)] runner: Signal<Option<Runner>>,
    folder: Signal<String>,
    tree: WorkTree,
    on_changes: Callback<()>,
    on_pcs: Callback<()>,
) -> impl IntoView {
    let state = pcs.state;
    let place = Memo::new(move |_| state.with(|s| s.workspace.clone()));
    let path = move || {
        place
            .with(|p| p.path.clone())
            .unwrap_or_else(|| folder.get())
    };
    let changes = Memo::new(move |_| {
        pcs.rows.with(|rows| {
            let turn = rows.iter().rev().find(|r| r.kind == Kind::Turn)?;
            turn.entry.with(|e| match &e.body {
                dar_agent_protocol::Body::Turn { changed, usage, .. } => Some((*changed, *usage)),
                _ => None,
            })
        })
    });
    view! {
        <div class="agent-source-ref"><Icon name=if place.with_untracked(|p| p.worktree) { "branch" } else { "folder" }/><code>{path}</code></div>
        {move || tree.status.get().filter(|g| g.git).map(|git| view! {
            <div class="agent-context-git">
                <Icon name="branch"/>
                <span class="agent-git-branch">{git.branch.unwrap_or_else(|| "No branch".into())}</span>
                <span>{match git.files { 0 => "Clean".to_owned(), n => format!("{n} changed") }}</span>
            </div>
        })}
        <button type="button" on:click=move |_| on_changes.run(())>
            <Icon name="file"/>"Changes"
            {move || changes.get().filter(|(c, _)| c.files > 0).map(|(c, _)| view! { <DiffStat added=c.added as usize removed=c.removed as usize/> })}
            <Icon name="chevron"/>
        </button>
        <div class="agent-context-usage">
            <Icon name="info"/>"Status"
            <span>{move || state.with(|s| match s.status {
                ThreadStatus::Idle => outcome(s.outcome),
                ThreadStatus::Queued => "Queued",
                ThreadStatus::Running => "Working",
                ThreadStatus::Waiting => "Needs you",
            })}</span>
        </div>
        {move || {
            let links = state.with(|s| s.links.clone());
            (!links.is_empty()).then(|| view! {
                <ul class="pc-links" aria-label="Pull requests and issues">
                    {links.into_iter().map(|link| {
                        let short = link.short();
                        let icon = if link.kind == LinkKind::Issue { "issue" } else { "pull" };
                        view! {
                            <li><a href=link.url target="_blank" rel="noopener noreferrer" title=link.title.clone()>
                                <Icon name=icon/><span>{short}</span><small>{link.state}</small>
                            </a></li>
                        }
                    }).collect_view()}
                </ul>
            })
        }}
        {move || changes.get().and_then(|(_, usage)| usage).map(|u| view! {
            <div class="agent-context-usage"><Icon name="chart"/>"Latest turn"<span>{format!("{} in \u{b7} {} out", tokens(u.input as f64), tokens(u.output as f64))}</span></div>
        })}
        {move || state.with(|s| s.settings.effort.clone()).map(|e| view! {
            <div class="agent-context-usage"><Icon name="agent"/>"Reasoning"<span>{effort_label(&e)}</span></div>
        })}
        {move || {
            let (online, words) = match runner.get() {
                Some(r) if r.online => (true, format!("{} is online", r.name)),
                Some(r) => (false, format!("{} is offline", r.name)),
                None => (false, "This PC is not connected any more".into()),
            };
            view! {
                <div class="agent-context-provider">
                    <span class:agent-connected=online/>{words}
                    <button type="button" class="icon-button" aria-label="PCs" title="PCs" on:click=move |_| on_pcs.run(())><Icon name="settings"/></button>
                </div>
            }
        }}
    }
}
