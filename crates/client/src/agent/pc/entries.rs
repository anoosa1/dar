//! The conversation: one view per entry. A view reads only its own entry's signal, so text that
//! arrives changes one view and nothing around it.

use dar_agent_protocol::{
    Body, Change, Decision, Entry, EntryStatus, FileEdit, Origin, Outcome, Queued, TodoState, is_id,
};
use leptos::html;
use leptos::prelude::*;
use leptos::task::spawn_local;
use serde_json::{Value, json};

use super::files::{Page, paths};
use super::store::{Kind, Pcs, Row};
use crate::agent::workspace::{AgentThread, duration, iso_string, tokens, write_clipboard};
use crate::dates::local_time;
use crate::git::diff::{Diff, DiffStat};
use crate::icons::Icon;
use crate::markdown::Markdown;

/// Steps shown of a running turn; the ones before are one click away.
const LATEST: usize = 8;

/// What the views of one open thread share.
#[derive(Clone, Copy)]
pub struct Conversation {
    pub pcs: Pcs,
    pub agent: Memo<String>,
    pub active: Memo<bool>,
    /// Shows what a turn changed.
    pub review: Option<Callback<String>>,
    /// Shows the preview.
    pub preview: Option<Callback<()>>,
    /// Shows a file.
    pub file: Option<Callback<String>>,
    /// The entry that find is at.
    pub found: RwSignal<Option<String>>,
    pub forked: Callback<AgentThread>,
    /// Leaves plan mode and carries out the last plan.
    pub carry_out: Callback<()>,
    /// Shows another thread.
    pub open: Callback<String>,
}

/// Entries shown together: a message, or the steps between two messages.
#[derive(Clone, PartialEq)]
struct Block {
    id: String,
    steps: bool,
    rows: Vec<Row>,
}

fn is_step(kind: Kind) -> bool {
    matches!(
        kind,
        Kind::Reasoning
            | Kind::Command
            | Kind::Edit
            | Kind::Tool
            | Kind::Todos
            | Kind::Agent
            | Kind::Approval
    )
}

/// `parent` is the subagent whose entries these are.
fn blocks(rows: &[Row], parent: Option<&str>) -> Vec<Block> {
    let mut blocks: Vec<Block> = Vec::new();
    let known = |id: &str| rows.iter().any(|r| r.id == id);
    for row in rows {
        // A subagent that is not loaded yet cannot show its entries.
        let own = match (parent, row.parent.as_deref()) {
            (Some(parent), own) => own == Some(parent),
            (None, Some(own)) => !known(own),
            (None, None) => true,
        };
        if !own {
            continue;
        }
        let steps = is_step(row.kind);
        match blocks.last_mut() {
            Some(last) if steps && last.steps => last.rows.push(row.clone()),
            _ => blocks.push(Block {
                id: row.id.clone(),
                steps,
                rows: vec![row.clone()],
            }),
        }
    }
    blocks
}

/// "3 commands · 2 edits".
fn summary(kinds: impl Iterator<Item = Kind>) -> String {
    let mut counts = [0usize; 5];
    for kind in kinds {
        let slot = match kind {
            Kind::Command => 0,
            Kind::Edit => 1,
            Kind::Tool => 2,
            Kind::Agent => 3,
            Kind::Reasoning | Kind::Todos => 4,
            _ => continue,
        };
        counts[slot] += 1;
    }
    let names = [
        ("command", "commands"),
        ("edit", "edits"),
        ("tool call", "tool calls"),
        ("subagent", "subagents"),
        ("note", "notes"),
    ];
    let parts: Vec<String> = counts
        .iter()
        .zip(names)
        .filter(|(n, _)| **n > 0)
        .map(|(n, (one, more))| format!("{n} {}", if *n == 1 { one } else { more }))
        .collect();
    if parts.is_empty() {
        "Details".into()
    } else {
        parts.join(" \u{b7} ")
    }
}

/// All entries, or those of one subagent.
#[component]
pub fn Entries(#[prop(optional)] parent: Option<String>) -> impl IntoView {
    let thread = expect_context::<Conversation>();
    let nested = parent.is_some();
    let list = Memo::new(move |_| thread.pcs.rows.with(|rows| blocks(rows, parent.as_deref())));
    view! {
        <For each=move || list.get() key=|block| block.id.clone() let:block>
            {if block.steps {
                let id = StoredValue::new(block.id);
                let last = StoredValue::new(block.rows);
                let rows = Memo::new(move |_| {
                    let found = list.with(|l| {
                        id.with_value(|id| l.iter().rev().find(|b| b.id == *id).map(|b| b.rows.clone()))
                    });
                    found.unwrap_or_else(|| last.get_value())
                });
                let live = Memo::new(move |_| {
                    thread.active.get()
                        && list.with(|l| l.last().is_some_and(|b| id.with_value(|id| b.id == *id)))
                });
                view! { <Steps rows=rows live=live nested=nested/> }.into_any()
            } else {
                block.rows.into_iter().next().map(|row| view! { <Message row=row/> }).into_any()
            }}
        </For>
    }
}

#[component]
fn Steps(rows: Memo<Vec<Row>>, live: Memo<bool>, nested: bool) -> impl IntoView {
    let chosen: RwSignal<Option<bool>> = RwSignal::new(None);
    let all = RwSignal::new(nested);
    let single = Memo::new(move |_| rows.with(|r| r.len() == 1));
    let open = Memo::new(move |_| {
        chosen
            .get()
            .unwrap_or_else(|| nested || live.get() || single.get())
    });
    let hidden = Memo::new(move |_| {
        if all.get() || !live.get() {
            0
        } else {
            rows.with(|r| r.len().saturating_sub(LATEST))
        }
    });
    view! {
        <section class="agent-work" aria-label="Steps">
            {move || (!single.get() && !nested && !live.get()).then(|| view! {
                <button type="button" class="agent-work-toggle" aria-expanded=move || open.get().to_string()
                    on:click=move |_| chosen.set(Some(!open.get_untracked()))>
                    <span>{move || rows.with(|r| summary(r.iter().map(|r| r.kind)))}</span>
                    <Icon name="chevron"/>
                </button>
            })}
            {move || (hidden.get() > 0).then(|| view! {
                <button type="button" class="agent-work-toggle" on:click=move |_| all.set(true)>
                    <span>{move || format!("Show {} earlier steps", hidden.get())}</span>
                </button>
            })}
            {move || open.get().then(|| view! {
                <ol class="agent-work-entries">
                    <For each=move || rows.get().split_off(hidden.get().min(rows.with(Vec::len))) key=|row| row.id.clone() let:row>
                        <Step row=row/>
                    </For>
                </ol>
            })}
        </section>
    }
}

#[component]
fn Step(row: Row) -> impl IntoView {
    let entry = RwSignal::from(row.entry);
    match row.kind {
        Kind::Reasoning => view! { <Reasoning entry=entry/> }.into_any(),
        Kind::Command => view! { <Command entry=entry/> }.into_any(),
        Kind::Edit => view! { <Edit entry=entry/> }.into_any(),
        Kind::Tool => view! { <Tool entry=entry/> }.into_any(),
        Kind::Todos => view! { <Todos entry=entry/> }.into_any(),
        Kind::Agent => view! { <Agent entry=entry/> }.into_any(),
        _ => view! { <Approval entry=entry/> }.into_any(),
    }
}

#[component]
fn Message(row: Row) -> impl IntoView {
    let entry = RwSignal::from(row.entry);
    match row.kind {
        Kind::User => match origin(&entry.read_untracked()) {
            Some(from) => view! { <Told entry=entry from=from/> }.into_any(),
            None => view! { <User entry=entry/> }.into_any(),
        },
        Kind::Text => view! { <Text entry=entry/> }.into_any(),
        Kind::Plan => view! { <Plan entry=entry/> }.into_any(),
        Kind::Question => view! { <Question entry=entry/> }.into_any(),
        Kind::Turn => view! { <Turn entry=entry/> }.into_any(),
        Kind::Page => view! { <Page entry=entry/> }.into_any(),
        _ => view! { <p class="pc-notice">{move || text_of(&entry.read())}</p> }.into_any(),
    }
}

pub fn text_of(entry: &Entry) -> String {
    match &entry.body {
        Body::User { text, .. }
        | Body::Text { text }
        | Body::Reasoning { text }
        | Body::Plan { text }
        | Body::Notice { text } => text.clone(),
        _ => String::new(),
    }
}

fn text(entry: RwSignal<Entry>) -> Memo<String> {
    Memo::new(move |_| entry.with(text_of))
}

fn status(entry: RwSignal<Entry>) -> Memo<EntryStatus> {
    Memo::new(move |_| entry.with(|e| e.status))
}

/// Copy and the time, under a message.
#[component]
fn Meta(
    at: f64,
    text: Callback<(), String>,
    label: &'static str,
    /// More buttons.
    #[prop(optional)]
    children: Option<Children>,
) -> impl IntoView {
    let copied = RwSignal::new(false);
    let time = local_time(at, &[("hour", "numeric"), ("minute", "2-digit")]);
    let copy = move |_| {
        let text = text.run(());
        spawn_local(async move {
            if write_clipboard(&text).await.is_ok() {
                copied.try_set(true);
                crate::sleep(1500).await;
                copied.try_set(false);
            }
        });
    };
    view! {
        <div class="agent-message-meta">
            <time datetime=iso_string(at)>{time}</time>
            <button type="button" class="icon-button" aria-label=label title="Copy" on:click=copy>
                {move || view! { <Icon name=if copied.get() { "check" } else { "copy" }/> }}
            </button>
            {children.map(|c| c())}
        </div>
    }
}

/// Marks the entry that find is at.
fn is_found(entry: RwSignal<Entry>) -> Memo<Option<&'static str>> {
    let thread = expect_context::<Conversation>();
    let id = entry.with_untracked(|e| e.id.clone());
    Memo::new(move |_| {
        thread
            .found
            .with(|f| f.as_ref() == Some(&id))
            .then_some("true")
    })
}

/// Changes an earlier message: everything after it goes, and the agent answers the new one.
#[component]
fn EditMessage(entry: RwSignal<Entry>, on_close: Callback<()>) -> impl IntoView {
    let thread = expect_context::<Conversation>();
    let old = entry.get_untracked();
    let draft = RwSignal::new(text_of(&old));
    let undo = RwSignal::new(false);
    let busy = RwSignal::new(false);
    let error = RwSignal::new(String::new());
    // Files can go back when their state before this message was saved and something changed.
    let changed = thread.pcs.rows.with_untracked(|rows| {
        let mut saved = false;
        let mut files = 0;
        for row in rows.iter().filter(|r| r.kind == Kind::Turn) {
            row.entry.with_untracked(|e| {
                if let Body::Turn { changed, .. } = &e.body
                    && e.sequence > old.sequence
                {
                    saved |= e.turn_id == old.id && changed.checkpoint;
                    files += changed.files;
                }
            });
        }
        saved && files > 0
    });
    let next_id = crate::random_uuid();
    let id = StoredValue::new(old.id.clone());
    let attachments = match old.body {
        Body::User { attachments, .. } => attachments,
        _ => Vec::new(),
    };
    let send = Callback::new(move |()| {
        let content = draft.get_untracked().trim().to_owned();
        if content.is_empty() || busy.get_untracked() {
            return;
        }
        let message = Queued {
            id: next_id.clone(),
            content,
            settings: thread.pcs.state.with_untracked(|s| s.settings.clone()),
            attachments: attachments.clone(),
            origin: None,
            fresh: false,
        };
        busy.set(true);
        error.set(String::new());
        spawn_local(async move {
            let old = id.get_value();
            let answer = async {
                if undo.get_untracked() {
                    let params = json!({ "turnId": old });
                    thread.pcs.ask_thread::<Value>("restore", params).await?;
                }
                thread.pcs.replace(&old, message).await
            };
            // On success this message is gone, and this form with it.
            if let Err(e) = answer.await {
                busy.try_set(false);
                if e.code != "cancelled" {
                    error.try_set(e.message);
                }
            }
        });
    });
    let field = NodeRef::<html::Textarea>::new();
    Effect::new(move |_| {
        if let Some(field) = field.get() {
            let _ = field.focus();
        }
    });
    view! {
        <form class="pc-edit" aria-label="Edit message" on:submit=move |e| { e.prevent_default(); send.run(()); }>
            <textarea node_ref=field aria-label="Message" prop:value=draft disabled=busy
                rows=draft.with_untracked(|d| d.lines().count().clamp(2, 12)).to_string()
                on:input=move |e| draft.set(event_target_value(&e))
                on:keydown=move |e| {
                    if e.key() == "Escape" {
                        e.prevent_default();
                        e.stop_propagation();
                        on_close.run(());
                    } else if e.key() == "Enter" && (e.ctrl_key() || e.meta_key()) {
                        e.prevent_default();
                        send.run(());
                    }
                }/>
            {changed.then(|| view! {
                <label class="pc-check">
                    <input type="checkbox" prop:checked=undo disabled=busy on:change=move |e| undo.set(event_target_checked(&e))/>
                    "Also put the files back to how they were before this message"
                </label>
            })}
            {move || { let e = error.get(); (!e.is_empty()).then(|| view! { <p class="error" role="alert">{e}</p> }) }}
            <footer>
                <span>"Everything after this message is removed."</span>
                <button type="button" class="secondary-button" disabled=busy on:click=move |_| on_close.run(())>"Cancel"</button>
                <button class="primary-button" disabled=move || busy.get() || thread.active.get() || draft.with(|d| d.trim().is_empty())>
                    {move || if busy.get() { "Sending\u{2026}" } else { "Send" }}
                </button>
            </footer>
        </form>
    }
}

/// Who wrote a message, when it was not the user.
pub fn origin(entry: &Entry) -> Option<Origin> {
    match &entry.body {
        Body::User { origin, .. } => origin.clone(),
        _ => None,
    }
}

/// "github.com/a/b/pull/7" as "a/b#7".
fn pull_request(url: &str) -> String {
    let parts: Vec<&str> = url.trim_end_matches('/').rsplit('/').take(4).collect();
    match parts.as_slice() {
        [number, _, name, owner] => format!("{owner}/{name}#{number}"),
        _ => url.to_owned(),
    }
}

pub fn from_words(origin: &Origin) -> String {
    match origin {
        Origin::Agent { title, .. } => format!("From the agent of \u{201c}{title}\u{201d}"),
        Origin::Result { title, .. } => format!("\u{201c}{title}\u{201d} has ended its turn"),
        Origin::Schedule { title, .. } => format!("Started by \u{201c}{title}\u{201d}"),
        Origin::PullRequest { url } => format!("News about {}", pull_request(url)),
    }
}

/// A message that the user did not write: of another agent, a schedule or a pull request.
#[component]
fn Told(entry: RwSignal<Entry>, from: Origin) -> impl IntoView {
    let thread = expect_context::<Conversation>();
    let text = text(entry);
    let found = is_found(entry);
    let long = Memo::new(move |_| text.with(|t| t.len() > 700 || t.lines().count() > 9));
    let all = RwSignal::new(false);
    let words = from_words(&from);
    let icon = match &from {
        Origin::Agent { .. } | Origin::Result { .. } => "agent",
        Origin::Schedule { .. } => "clock",
        Origin::PullRequest { .. } => "git",
    };
    let link = match from {
        Origin::Agent { thread_id, .. } | Origin::Result { thread_id, .. } => view! {
            <button type="button" class="text-button" on:click=move |_| thread.open.run(thread_id.clone())>"Open thread"</button>
        }
        .into_any(),
        Origin::PullRequest { url } => view! {
            <a class="text-button" href=url target="_blank" rel="noreferrer">"Open"</a>
        }
        .into_any(),
        Origin::Schedule { .. } => ().into_any(),
    };
    view! {
        <article class="agent-message pc-told" data-match=found data-entry=entry.with_untracked(|e| e.id.clone())>
            <header><Icon name=icon/><span>{words}</span>{link}</header>
            <div class="agent-message-body" class:is-short=move || long.get() && !all.get()>{move || view! { <Markdown source=text.get()/> }}</div>
            {move || long.get().then(|| view! {
                <button type="button" class="text-button" aria-expanded=move || all.get().to_string() on:click=move |_| all.update(|a| *a = !*a)>
                    {move || if all.get() { "Show less" } else { "Show all" }}
                </button>
            })}
        </article>
    }
}

#[component]
fn User(entry: RwSignal<Entry>) -> impl IntoView {
    let thread = expect_context::<Conversation>();
    let text = text(entry);
    let editing = RwSignal::new(false);
    let found = is_found(entry);
    let id = entry.with_untracked(|e| e.id.clone());
    let sending = Memo::new(move |_| {
        thread
            .pcs
            .state
            .with(|s| s.sending.iter().any(|m| m.id == id))
    });
    let attached = move || {
        let list = entry.with(|e| match &e.body {
            Body::User { attachments, .. } => attachments.clone(),
            _ => Vec::new(),
        });
        let base = thread.pcs.thread.with_untracked(|t| {
            format!(
                "/api/v1/agent/threads/{}/attachments",
                t.as_deref().unwrap_or_default()
            )
        });
        (!list.is_empty()).then(|| {
            let items = list
                .into_iter()
                .map(|file| {
                    let href = format!("{base}/{}", file.id);
                    if file.is_image() {
                        view! {
                            <a href=href.clone() target="_blank" rel="noreferrer">
                                <img src=href.clone() alt=file.name loading="lazy"/>
                            </a>
                        }
                        .into_any()
                    } else {
                        view! {
                            <a class="pc-file-chip" href=href download=file.name.clone()>
                                <Icon name="file"/>
                                <span>{file.name.clone()}</span>
                            </a>
                        }
                        .into_any()
                    }
                })
                .collect_view();
            view! { <div class="agent-message-images">{items}</div> }
        })
    };
    let steered = move || entry.with(|e| matches!(&e.body, Body::User { steered: true, .. }));
    // A message in the middle of a turn has no state to go back to.
    let fixed = entry.with_untracked(|e| matches!(&e.body, Body::User { steered: true, .. }));
    view! {
        <article class="agent-message agent-message-user" data-match=found data-entry=entry.with_untracked(|e| e.id.clone())>
            {move || if editing.get() {
                Some(view! { <EditMessage entry=entry on_close=Callback::new(move |()| editing.set(false))/> }.into_any())
            } else {
                (!text.with(String::is_empty)).then(|| view! { <div class="agent-message-body"><p>{text.get()}</p></div> }.into_any())
            }}
            {attached}
            {move || if sending.get() {
                Some("Sending\u{2026}")
            } else if steered() {
                Some("Joined the running turn")
            } else {
                None
            }.map(|label| view! { <small class="agent-saved-label">{label}</small> })}
            <Meta at=entry.with_untracked(|e| e.created_at) text=Callback::new(move |()| text.get_untracked()) label="Copy message">
                {(!fixed).then(|| view! {
                    <button type="button" class="icon-button" aria-label="Edit message" title="Edit and send again"
                        disabled=move || thread.active.get() || editing.get() on:click=move |_| editing.set(true)><Icon name="pencil"/></button>
                })}
            </Meta>
        </article>
    }
}

#[component]
fn Text(entry: RwSignal<Entry>) -> impl IntoView {
    let text = text(entry);
    let found = is_found(entry);
    let links = paths();
    view! {
        <article class="agent-message agent-message-assistant" data-match=found data-entry=entry.with_untracked(|e| e.id.clone())>
            <div class="agent-message-body">{move || view! { <Markdown source=text.get() links=links/> }}</div>
        </article>
    }
}

#[component]
fn Reasoning(entry: RwSignal<Entry>) -> impl IntoView {
    let text = text(entry);
    let status = status(entry);
    let open = RwSignal::new(false);
    view! {
        <li class="agent-step agent-step-reasoning" class:is-open=open>
            <Icon name="agent"/>
            <span>
                {move || if text.with(|t| t.trim().is_empty()) {
                    view! { <em>{if status.get().open() { "Thinking\u{2026}" } else { "Thought" }}</em> }.into_any()
                } else {
                    view! {
                        <button type="button" class="agent-step-command" aria-label="Thinking"
                            aria-expanded=move || open.get().to_string()
                            on:click=move |_| open.update(|o| *o = !*o)>
                            <em>{move || text.with(|t| t.trim().replace("**", ""))}</em>
                        </button>
                    }.into_any()
                }}
            </span>
        </li>
    }
}

/// Terminal output without its colours and cursor movements.
fn plain(output: &str) -> String {
    let mut text = String::with_capacity(output.len());
    let mut chars = output.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            if c != '\r' {
                text.push(c);
            }
            continue;
        }
        match chars.next() {
            Some('[') => {
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            Some(']') => {
                while let Some(c) = chars.next() {
                    if c == '\u{7}' || (c == '\u{1b}' && chars.next_if_eq(&'\\').is_some()) {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    text
}

fn first_line(text: &str) -> &str {
    text.trim().lines().next().unwrap_or_default()
}

#[component]
fn Command(entry: RwSignal<Entry>) -> impl IntoView {
    let open = RwSignal::new(false);
    let status = status(entry);
    let head = Memo::new(move |_| {
        entry.with(|e| match &e.body {
            Body::Command {
                command,
                description,
                exit_code,
                background,
                truncated,
                ..
            } => (
                command.clone(),
                description.clone().unwrap_or_default(),
                exit_code.filter(|c| *c != 0),
                *background,
                *truncated,
            ),
            _ => Default::default(),
        })
    });
    let output = move || {
        entry.with(|e| match &e.body {
            Body::Command { output, .. } => plain(output),
            _ => String::new(),
        })
    };
    let verb = move || match status.get() {
        EntryStatus::Running if head.with(|h| h.3) => "Running in the background",
        EntryStatus::Running => "Running",
        EntryStatus::Waiting => "Wants to run",
        EntryStatus::Cancelled => "Stopped",
        _ => "Ran",
    };
    let screen = NodeRef::<html::Pre>::new();
    // The end is what matters while it runs.
    Effect::new(move |_| {
        entry.track();
        if let Some(screen) = screen.get()
            && status.get_untracked().open()
        {
            screen.set_scroll_top(screen.scroll_height());
        }
    });
    view! {
        <li class="agent-step" class:is-failed=move || status.get() == EntryStatus::Failed>
            <Icon name="terminal"/>
            <span>
                <button type="button" class="agent-step-command" aria-expanded=move || open.get().to_string()
                    title=move || head.with(|h| h.1.clone())
                    on:click=move |_| open.update(|o| *o = !*o)>
                    {verb}" "
                    <code>{move || head.with(|h| first_line(&h.0).to_owned())}</code>
                    {move || head.with(|h| h.2).map(|code| view! { <span class="agent-step-exit">{format!("exit {code}")}</span> })}
                    {move || status.get().open().then(|| view! { <span class="agent-pulse" aria-hidden="true"/> })}
                </button>
                {move || open.get().then(|| view! {
                    <pre class="agent-step-output pc-command" tabindex="0" node_ref=screen>
                        <span class="pc-prompt">{move || format!("$ {}\n", head.with(|h| h.0.clone()))}</span>
                        {move || head.with(|h| h.4).then_some("[earlier output is not kept]\n")}
                        {output}
                    </pre>
                })}
            </span>
        </li>
    }
}

/// One changed file; its diff opens below it.
#[component]
pub fn FileRow(file: FileEdit, #[prop(into)] verb: String) -> impl IntoView {
    let open = RwSignal::new(false);
    let has_diff = !file.diff.is_empty();
    let diff = StoredValue::new(file.diff);
    let wrap = Signal::derive(|| false);
    view! {
        <button type="button" class="agent-step-command" aria-expanded=move || open.get().to_string()
            disabled=!has_diff on:click=move |_| open.update(|o| *o = !*o)>
            {verb}" "<code>{file.path}</code>" "
            <DiffStat added=file.added as usize removed=file.removed as usize/>
        </button>
        {move || open.get().then(|| view! { <div class="pc-diff"><Diff source=diff.get_value() wrap=wrap/></div> })}
    }
}

#[component]
fn Edit(entry: RwSignal<Entry>) -> impl IntoView {
    let status = status(entry);
    let files = Memo::new(move |_| {
        entry.with(|e| match &e.body {
            Body::Edit { files } => files.clone(),
            _ => Vec::new(),
        })
    });
    view! {
        <li class="agent-step" class:is-failed=move || status.get() == EntryStatus::Failed>
            <Icon name="pencil"/>
            <span class="pc-files">
                {move || files.get().into_iter().map(|file| {
                    let verb = match (status.get(), file.change) {
                        (EntryStatus::Running, _) => "Editing",
                        (EntryStatus::Waiting, _) => "Wants to edit",
                        (EntryStatus::Failed | EntryStatus::Cancelled, _) => "Did not edit",
                        (_, Change::Added) => "Created",
                        (_, Change::Deleted) => "Deleted",
                        (_, Change::Modified) => "Edited",
                    };
                    view! { <FileRow file=file verb=verb/> }
                }).collect_view()}
            </span>
        </li>
    }
}

/// A tool of Dar's own in words, with its icon.
fn dar_tool(name: &str) -> Option<(&'static str, &'static str)> {
    Some(match name {
        "delegate_task" => ("Agent started", "agent"),
        "task_status" => ("Agent looked at", "agent"),
        "task_cancel" => ("Agent stopped", "pause"),
        "orchestrator_capabilities" => ("Models", "list"),
        "submit_output" => ("Result handed in", "check"),
        "create_threads" | "thread_launch" => ("Thread started", "chat"),
        "thread_send" => ("Message sent", "send"),
        "thread_read" => ("Thread read", "chat"),
        "thread_wait" => ("Waited for a thread", "clock"),
        "thread_interrupt" => ("Thread stopped", "pause"),
        "thread_list" | "thread_search" => ("Threads", "search"),
        "thread_update" | "thread_configure" | "thread_organize" => ("Thread changed", "pencil"),
        "thread_transfer" => ("Conversation carried over", "forward"),
        "pending_request" => ("Open question", "info"),
        "queue" => ("Waiting messages", "queue"),
        "project_list" | "project_read" => ("Projects", "folder"),
        "project_create" | "project_clone" => ("Project added", "folder"),
        "project_update" => ("Project changed", "folder"),
        "project_delete" => ("Project removed", "folder"),
        "worktree_list" | "worktree_status" => ("Worktrees", "branch"),
        "worktree_handoff" => ("Moved to a worktree", "branch"),
        "request_secret" => ("Secret asked for", "key"),
        "send_to_user" => ("Message to you", "chat"),
        "background_wait" => ("Waits in the background", "clock"),
        "schedule_task" => ("Automation saved", "clock"),
        "list_scheduled_tasks" => ("Automations", "clock"),
        "delete_scheduled_task" => ("Automation removed", "clock"),
        "run_scheduled_task_now" => ("Automation started", "clock"),
        "watch_pull_request" => ("Pull request watched", "pull"),
        "unwatch_pull_request" => ("Pull request not watched any more", "pull"),
        "link_pull_request" | "link_pull_requests" => ("Pull request linked", "link"),
        "unlink_pull_request" | "unlink_pull_requests" => ("Pull request unlinked", "link"),
        "list_thread_pull_requests" | "pull_request_list" => ("Pull requests", "pull"),
        "pull_request_create" => ("Pull request opened", "pull"),
        "pull_request_read" => ("Pull request read", "pull"),
        "pull_request_update" => ("Pull request changed", "pull"),
        "pull_request_merge" => ("Pull request merged", "merge"),
        "pull_request_review" | "pull_request_respond" => ("Pull request reviewed", "comment"),
        "ci_logs" => ("Check logs read", "checks"),
        "ci_rerun" => ("Checks started again", "checks"),
        "list_issues" | "list_thread_issues" => ("Issues", "issue"),
        "read_issue" => ("Issue read", "issue"),
        "create_issue" => ("Issue opened", "issue"),
        "comment_on_issue" => ("Issue commented on", "comment"),
        "set_issue_state" => ("Issue changed", "issue"),
        "link_issue" => ("Issue linked", "link"),
        "unlink_issue" => ("Issue unlinked", "link"),
        "preview_open" | "preview_navigate" => ("Page opened", "globe"),
        "preview_status" | "preview_snapshot" => ("Page looked at", "eye"),
        "preview_act" | "preview_dialog" => ("Page used", "pointer"),
        "preview_evaluate" => ("Script run in the page", "code"),
        "preview_wait_for" => ("Waited for the page", "clock"),
        "preview_resize" | "preview_set_appearance" => ("Page resized", "expand"),
        "preview_recording_start" => ("Recording started", "video"),
        "preview_recording_stop" => ("Recording saved", "video"),
        "preview_close" => ("Page closed", "close"),
        "html_preview" => ("Page tried out", "eye"),
        "html_render" => ("Page shown", "chart"),
        _ => return None,
    })
}

/// What a use of one of Dar's tools was about.
fn about(input: &str) -> String {
    let input: Value = serde_json::from_str(input).unwrap_or_default();
    if let Some(action) = input["action"].as_str() {
        let what = ["text", "key"].iter().find_map(|n| input[n].as_str());
        let action = action.replace('_', " ");
        return what.map_or(action.clone(), |what| format!("{action} {what}"));
    }
    [
        "title", "label", "name", "task", "prompt", "message", "query", "url", "path",
    ]
    .iter()
    .find_map(|name| input[name].as_str())
    .unwrap_or_default()
    .to_owned()
}

/// The first other thread that a tool's input or output names.
fn named_thread(name: &str, input: &str, output: &str, own: &str) -> Option<String> {
    let about = ["thread_", "task_", "delegate_task", "create_threads"];
    let many = matches!(name, "thread_list" | "thread_search");
    if many || !about.iter().any(|start| name.starts_with(start)) {
        return None;
    }
    let keys = ["\"threadId\"", "\"childThreadId\"", "\"taskId\""];
    let mut ids = [input, output].into_iter().flat_map(|text| {
        // The output may be cut, so it is not read as JSON.
        keys.iter()
            .flat_map(move |key| text.split(key).skip(1))
            .filter_map(|rest| rest.split('"').nth(1))
    });
    ids.find(|id| is_id(id) && *id != own).map(str::to_owned)
}

#[component]
fn Tool(entry: RwSignal<Entry>) -> impl IntoView {
    let thread = expect_context::<Conversation>();
    let open = RwSignal::new(false);
    view! {
        <li class="agent-step" class:is-failed=move || entry.with(|e| e.status == EntryStatus::Failed)>
            {move || entry.with(|e| {
                let Body::Tool { name, server, summary, input, output } = &e.body else {
                    return ().into_any();
                };
                let own = (server.as_deref() == Some("dar")).then(|| dar_tool(name)).flatten();
                let other = own.and_then(|_| {
                    let this = thread.pcs.thread.get_untracked().unwrap_or_default();
                    named_thread(name, input, output, &this)
                });
                let opened = matches!(name.as_str(), "preview_open" | "preview_navigate");
                let preview = thread.preview.filter(|_| own.is_some() && opened);
                let icon = match name.as_str() {
                    _ if own.is_some() => own.map_or("plug", |o| o.1),
                    "WebSearch" | "Grep" | "Glob" | "webSearch" => "search",
                    "WebFetch" => "globe",
                    "Read" => "file",
                    _ => "plug",
                };
                let name = match server {
                    _ if own.is_some() => own.map(|o| o.0.to_owned()).unwrap_or_default(),
                    Some(server) => format!("{server} \u{b7} {name}"),
                    None => name.clone(),
                };
                let summary = match own {
                    // The message is right there.
                    Some(("Message to you", _)) => String::new(),
                    Some(_) => about(input),
                    None => summary.clone(),
                };
                let details = !input.is_empty() || !output.is_empty();
                let (input, output) = (input.clone(), plain(output));
                view! {
                    <Icon name=icon/>
                    <span>
                        <button type="button" class="agent-step-command" aria-expanded=move || open.get().to_string()
                            disabled=!details on:click=move |_| open.update(|o| *o = !*o)>
                            {name}" "<code>{first_line(&summary).to_owned()}</code>
                            {e.status.open().then(|| view! { <span class="agent-pulse" aria-hidden="true"/> })}
                        </button>
                        {other.map(|id| view! {
                            <button type="button" class="text-button pc-open-thread" on:click=move |_| thread.open.run(id.clone())>"Open thread"</button>
                        })}
                        {preview.map(|show| view! {
                            <button type="button" class="text-button pc-open-thread" on:click=move |_| show.run(())>"Show preview"</button>
                        })}
                        {move || open.get().then(|| view! {
                            {(!input.is_empty()).then(|| view! { <pre class="agent-step-output" tabindex="0">{input.clone()}</pre> })}
                            {(!output.is_empty()).then(|| view! { <pre class="agent-step-output" tabindex="0">{output.clone()}</pre> })}
                        })}
                    </span>
                }.into_any()
            })}
        </li>
    }
}

#[component]
fn Todos(entry: RwSignal<Entry>) -> impl IntoView {
    view! {
        <li class="agent-step">
            <Icon name="list"/>
            <span>
                <span class="agent-step-title">"To do"</span>
                <ul class="agent-plan">
                    {move || {
                        let items = entry.with(|e| match &e.body {
                            Body::Todos { items } => items.clone(),
                            _ => Vec::new(),
                        });
                        items.into_iter().map(|item| {
                            let (mark, words) = match item.state {
                                TodoState::Done => ("\u{2713}", "Done: "),
                                TodoState::Active => ("\u{25c9}", "Now: "),
                                TodoState::Pending => ("\u{25cb}", "To do: "),
                            };
                            view! {
                                <li data-done=(item.state == TodoState::Done).then_some("true")
                                    data-active=(item.state == TodoState::Active).then_some("true")>
                                    <span aria-hidden="true">{mark}</span>
                                    <span class="sr-only">{words}</span>
                                    <span>{item.text}</span>
                                </li>
                            }
                        }).collect_view()
                    }}
                </ul>
            </span>
        </li>
    }
}

#[component]
fn Agent(entry: RwSignal<Entry>) -> impl IntoView {
    let open = RwSignal::new(false);
    let status = status(entry);
    let id = StoredValue::new(entry.with_untracked(|e| e.id.clone()));
    let field = move |pick: fn(&Entry) -> String| Memo::new(move |_| entry.with(pick));
    let name = field(|e| match &e.body {
        Body::Agent { name, .. } => name.clone(),
        _ => String::new(),
    });
    let prompt = field(|e| match &e.body {
        Body::Agent { prompt, .. } => prompt.clone(),
        _ => String::new(),
    });
    let summary = field(|e| match &e.body {
        Body::Agent { summary, .. } => summary.clone(),
        _ => String::new(),
    });
    let activity = field(|e| match &e.body {
        Body::Agent { activity, .. } if e.status.open() => activity.clone(),
        _ => String::new(),
    });
    view! {
        <li class="agent-step" class:is-failed=move || status.get() == EntryStatus::Failed>
            <Icon name="stack"/>
            <span>
                <button type="button" class="agent-step-command" aria-expanded=move || open.get().to_string()
                    on:click=move |_| open.update(|o| *o = !*o)>
                    "Subagent "<code>{name}</code>
                    {move || status.get().open().then(|| view! { <span class="agent-pulse" aria-hidden="true"/> })}
                    <span class="agent-work-count">{activity}</span>
                </button>
                {move || open.get().then(|| view! {
                    <div class="pc-subagent">
                        {move || (!prompt.with(String::is_empty)).then(|| view! { <p class="muted">{prompt.get()}</p> })}
                        {view! { <Entries parent=id.get_value()/> }.into_any()}
                        {move || (!summary.with(String::is_empty)).then(|| view! {
                            <div class="agent-message"><Markdown source=summary.get()/></div>
                        })}
                    </div>
                })}
            </span>
        </li>
    }
}

/// An approval in the conversation is one line. While it waits it is also a card above the
/// message field (`ask.rs`).
#[component]
fn Approval(entry: RwSignal<Entry>) -> impl IntoView {
    view! {
        <li class="agent-step">
            <Icon name="shield"/>
            <span>
                {move || entry.with(|e| {
                    let Body::Approval { detail, title, decision, .. } = &e.body else {
                        return ().into_any();
                    };
                    let words = match (decision, e.status) {
                        (Some(Decision::Deny), _) => "You denied",
                        (Some(Decision::Always), _) => "You allowed for this thread",
                        (Some(Decision::Once), _) => "You allowed",
                        (None, EntryStatus::Waiting) => "Waiting for you",
                        (None, _) => "Not answered",
                    };
                    let about = if detail.is_empty() { title } else { detail };
                    view! { {words}" "<code>{first_line(about).to_owned()}</code> }.into_any()
                })}
            </span>
        </li>
    }
}

#[component]
fn Question(entry: RwSignal<Entry>) -> impl IntoView {
    move || {
        entry.with(|e| {
            let Body::Question { questions, answers } = &e.body else {
                return ().into_any();
            };
            let waiting = e.status == EntryStatus::Waiting;
            let items = questions
                .iter()
                .map(|q| {
                    let answer = match answers.get(&q.id) {
                        Some(list) if !list.is_empty() => list.join(", "),
                        _ if waiting => "Waiting for you".into(),
                        _ if q.secret && e.status == EntryStatus::Completed => "Answered".into(),
                        _ => "Not answered".into(),
                    };
                    view! { <dt>{q.question.clone()}</dt><dd>{answer}</dd> }
                })
                .collect_view();
            view! { <dl class="pc-answers">{items}</dl> }.into_any()
        })
    }
}

#[component]
fn Plan(entry: RwSignal<Entry>) -> impl IntoView {
    let thread = expect_context::<Conversation>();
    let text = text(entry);
    let id = entry.with_untracked(|e| e.id.clone());
    // Only the newest plan, and only until the user answers it.
    let ready = Memo::new(move |_| {
        !thread.active.get()
            && thread.pcs.rows.with(|rows| {
                rows.iter()
                    .rev()
                    .find(|r| matches!(r.kind, Kind::Plan | Kind::User))
                    .is_some_and(|r| r.id == id)
            })
    });
    view! {
        <section class="pc-plan" aria-label="Plan" data-entry=entry.with_untracked(|e| e.id.clone())>
            <header><Icon name="list"/><strong>"Plan"</strong></header>
            <div class="agent-message">{move || view! { <Markdown source=text.get()/> }}</div>
            {move || ready.get().then(|| view! {
                <footer>
                    <span>"Write a message to change the plan."</span>
                    <button type="button" class="primary-button" on:click=move |_| thread.carry_out.run(())>"Carry out the plan"</button>
                </footer>
            })}
        </section>
    }
}

/// Closes a turn: how long, how much, what changed, and why it failed.
#[component]
fn Turn(entry: RwSignal<Entry>) -> impl IntoView {
    let thread = expect_context::<Conversation>();
    let asking = RwSignal::new(false);
    let busy = RwSignal::new(false);
    let result: RwSignal<std::result::Result<String, String>> = RwSignal::new(Ok(String::new()));
    let turn_id = StoredValue::new(entry.with_untracked(|e| e.turn_id.clone()));
    let sequence = entry.with_untracked(|e| e.sequence);
    let fork = move |_| {
        busy.set(true);
        spawn_local(async move {
            match thread.pcs.fork::<AgentThread>(sequence).await {
                Ok(row) => thread.forked.run(row),
                Err(e) => {
                    result.try_set(Err(e.message));
                }
            }
            busy.try_set(false);
        });
    };
    let undo = move |_| {
        busy.set(true);
        spawn_local(async move {
            let params = json!({ "turnId": turn_id.get_value() });
            let answer = thread.pcs.ask_thread::<Value>("restore", params).await;
            busy.try_set(false);
            match answer {
                Ok(_) => {
                    asking.try_set(false);
                    result.try_set(Ok("Undone.".into()));
                }
                Err(e) => {
                    result.try_set(Err(e.message));
                }
            }
        });
    };
    move || {
        let e = entry.get();
        let Body::Turn {
            duration_ms,
            usage,
            changed,
            error,
            ..
        } = e.body
        else {
            return ().into_any();
        };
        let spent = duration(duration_ms as f64);
        let words = match e.status {
            EntryStatus::Failed => format!("Failed after {spent}"),
            EntryStatus::Cancelled => format!("Stopped after {spent}"),
            _ => format!("Worked for {spent}"),
        };
        let usage = usage.map(|u| {
            let title = format!(
                "{} input tokens ({} cached), {} output tokens",
                u.input, u.cached, u.output
            );
            view! { <span title=title>{format!("\u{b7} {} tokens", tokens((u.input + u.output) as f64))}</span> }
        });
        let changes = (changed.files > 0).then(|| {
            let files = if changed.files == 1 { "file" } else { "files" };
            view! {
                <span>{format!("\u{b7} {} {files}", changed.files)}</span>
                <DiffStat added=changed.added as usize removed=changed.removed as usize/>
                {thread.review.map(|review| view! { <button type="button" class="text-button" on:click=move |_| review.run(turn_id.get_value())>"Review"</button> })}
                {changed.checkpoint.then(|| view! {
                    <button type="button" class="text-button" disabled=move || thread.active.get() || busy.get()
                        on:click=move |_| asking.set(true)>"Undo"</button>
                })}
            }
        });
        // The answer: what the agent wrote last.
        let answer = Callback::new(move |()| {
            thread.pcs.rows.with_untracked(|rows| {
                let mut own = rows
                    .iter()
                    .rev()
                    .filter(|r| r.kind == Kind::Text && r.parent.is_none());
                let found = own.find(|r| {
                    r.entry
                        .with_untracked(|e| turn_id.with_value(|id| e.turn_id == *id))
                });
                found
                    .map(|r| r.entry.with_untracked(text_of))
                    .unwrap_or_default()
            })
        });
        view! {
            <div class="pc-turn">
                <div class="pc-turn-line"><span>{words}</span>{usage}{changes}<Meta at=e.created_at text=answer label="Copy response">
                    <button type="button" class="icon-button" aria-label="Fork from here" title="Go on from here in a new thread" disabled=busy on:click=fork><Icon name="branch"/></button>
                </Meta></div>
                {(!error.is_empty()).then(|| view! { <p class="error">{error.clone()}</p> })}
                {move || asking.get().then(|| view! {
                    <div class="pc-confirm" role="group" aria-label="Undo this turn">
                        <span>"Put the files back to how they were before this turn? Changes made after it go too."</span>
                        <button type="button" class="secondary-button" disabled=move || busy.get() on:click=move |_| asking.set(false)>"Cancel"</button>
                        <button type="button" class="danger-button" disabled=move || busy.get() on:click=undo>
                            {move || if busy.get() { "Undoing\u{2026}" } else { "Undo turn" }}
                        </button>
                    </div>
                })}
                {move || match result.get() {
                    Ok(words) => (!words.is_empty()).then(|| view! { <p class="muted" role="status">{words}</p> }.into_any()),
                    Err(words) => Some(view! { <p class="error" role="alert">{words}</p> }.into_any()),
                }}
            </div>
        }
        .into_any()
    }
}

/// How the last turn ended, for the thread's details.
pub fn outcome(outcome: Option<Outcome>) -> &'static str {
    match outcome {
        None => "Ready",
        Some(Outcome::Completed) => "Finished",
        Some(Outcome::Failed) => "Failed",
        Some(Outcome::Cancelled) => "Stopped",
        Some(Outcome::Interrupted) => "Interrupted",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tools_of_dar_say_what_they_are_about() {
        assert_eq!(about(r#"{"prompt":"Look","title":"A look"}"#), "A look");
        assert_eq!(about(""), "");
        let id = "7a4f3c1e-0000-4000-8000-00000000000a";
        let output = format!(r#"{{"projectId":"p","threadId":"{id}","status":"runn"#);
        let named = |name| named_thread(name, "{}", &output, "");
        assert_eq!(named("delegate_task").as_deref(), Some(id));
        assert_eq!(named("thread_list"), None);
        assert_eq!(named_thread("thread_update", &output, "", id), None);
        assert_eq!(pull_request("https://github.com/a/b/pull/7/"), "a/b#7");
    }

    fn row(id: &str, parent: Option<&str>, kind: Kind) -> Row {
        let entry = Entry {
            id: id.into(),
            turn_id: "t".into(),
            parent: parent.map(str::to_owned),
            sequence: 1,
            status: EntryStatus::Completed,
            body: Body::Notice { text: "".into() },
            created_at: 0.0,
            modified_at: 0.0,
        };
        Row {
            id: id.into(),
            kind,
            parent: parent.map(str::to_owned),
            entry: ArcRwSignal::new(entry),
        }
    }

    #[test]
    fn steps_between_messages_belong_together() {
        let rows = [
            row("u", None, Kind::User),
            row("a", None, Kind::Command),
            row("b", None, Kind::Agent),
            row("c", Some("b"), Kind::Command),
            row("d", None, Kind::Edit),
            row("e", None, Kind::Text),
            row("f", None, Kind::Command),
            row("g", Some("not loaded"), Kind::Command),
        ];
        let ids = |list: Vec<Block>| -> Vec<Vec<String>> {
            list.into_iter()
                .map(|b| b.rows.into_iter().map(|r| r.id).collect())
                .collect()
        };
        assert_eq!(
            ids(blocks(&rows, None)),
            [vec!["u"], vec!["a", "b", "d"], vec!["e"], vec!["f", "g"]]
        );
        assert_eq!(ids(blocks(&rows, Some("b"))), [vec!["c"]]);
    }

    #[test]
    fn a_summary_counts_steps() {
        let kinds = [Kind::Command, Kind::Edit, Kind::Command, Kind::Approval];
        assert_eq!(summary(kinds.into_iter()), "2 commands \u{b7} 1 edit");
        assert_eq!(summary([Kind::Approval].into_iter()), "Details");
    }

    #[test]
    fn output_is_shown_without_control_codes() {
        assert_eq!(
            plain("\u{1b}[1;32mok\u{1b}[0m\r\n\u{1b}]0;title\u{7}done"),
            "ok\ndone"
        );
    }
}
