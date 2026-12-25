//! What the agent waits for: approvals and questions, as cards above the message field, so they
//! are never scrolled away.

use std::collections::BTreeMap;

use dar_agent_protocol::{ApprovalKind, Body, Decision, Entry, EntryStatus, Question, Reply};
use leptos::prelude::*;
use leptos::task::spawn_local;

use super::entries::Conversation;
use super::store::{Kind, Row};
use crate::icons::Icon;

/// The choice of one's own words, which no option can be called.
const OTHER: &str = "\0";

#[component]
pub fn Waiting() -> impl IntoView {
    let thread = expect_context::<Conversation>();
    let list = Memo::new(move |_| {
        thread.pcs.rows.with(|rows| {
            rows.iter()
                .filter(|r| matches!(r.kind, Kind::Approval | Kind::Question))
                .filter(|r| r.entry.with(|e| e.status == EntryStatus::Waiting))
                .cloned()
                .collect::<Vec<Row>>()
        })
    });
    view! {
        {move || (!list.with(Vec::is_empty)).then(|| view! {
            <div class="agent-question-area pc-waiting">
                <For each=move || list.get() key=|row| row.id.clone() let:row>
                    {
                        let entry = RwSignal::from(row.entry);
                        if row.kind == Kind::Question {
                            view! { <Questions entry=entry/> }.into_any()
                        } else {
                            view! { <Approve entry=entry/> }.into_any()
                        }
                    }
                </For>
            </div>
        })}
    }
}

/// Sends the reply. The card goes away when the PC has it.
fn reply(
    thread: Conversation,
    entry: RwSignal<Entry>,
    busy: RwSignal<bool>,
    error: RwSignal<String>,
    reply: Reply,
) {
    if busy.get_untracked() {
        return;
    }
    busy.set(true);
    error.set(String::new());
    let id = entry.with_untracked(|e| e.id.clone());
    spawn_local(async move {
        if let Err(e) = thread.pcs.reply(&id, reply).await {
            error.try_set(e.message);
            busy.try_set(false);
        }
    });
}

#[component]
fn Approve(entry: RwSignal<Entry>) -> impl IntoView {
    let thread = expect_context::<Conversation>();
    let busy = RwSignal::new(false);
    let error = RwSignal::new(String::new());
    let note = RwSignal::new(String::new());
    let Body::Approval {
        what,
        title,
        detail,
        reason,
        remember,
        ..
    } = entry.with_untracked(|e| e.body.clone())
    else {
        return ().into_any();
    };
    let wants = match what {
        ApprovalKind::Command => "wants to run a command",
        ApprovalKind::Edit => "wants to change files",
        ApprovalKind::Network => "wants to use the network",
        ApprovalKind::Tool => "wants to use a tool",
    };
    let decide = move |decision: Decision| {
        let message = match decision {
            Decision::Deny => note.get_untracked().trim().to_owned(),
            _ => String::new(),
        };
        reply(
            thread,
            entry,
            busy,
            error,
            Reply::Decide { decision, message },
        );
    };
    view! {
        <form class="agent-question pc-approval" aria-label="Approval" on:submit=move |e| {
            e.prevent_default();
            // Enter in the note sends the note.
            decide(Decision::Deny);
        }>
            <div class="agent-question-title">
                <Icon name="shield"/>
                <strong>{move || format!("{} {wants}", thread.agent.get())}</strong>
            </div>
            {(!title.is_empty() && title != detail).then(|| view! { <p>{title}</p> })}
            {(!detail.is_empty()).then(|| view! { <pre class="agent-step-output" tabindex="0">{detail}</pre> })}
            {reason.map(|reason| view! { <p class="muted">{reason}</p> })}
            {move || { let e = error.get(); (!e.is_empty()).then(|| view! { <p role="alert" class="error">{e}</p> }) }}
            <div class="agent-question-actions">
                <input type="text" aria-label="What to do instead" placeholder="Or say what to do instead" maxlength="2000"
                    prop:value=note on:input=move |e| note.set(event_target_value(&e))/>
                <button type="submit" class="secondary-button" disabled=busy>"Deny"</button>
                {remember.map(|what| view! {
                    <button type="button" class="secondary-button pc-always" disabled=busy title=format!("Always allow {what} in this thread")
                        on:click=move |_| decide(Decision::Always)>"Always allow "<span>{what.clone()}</span></button>
                })}
                <button type="button" class="primary-button" disabled=busy on:click=move |_| decide(Decision::Once)>"Allow"</button>
            </div>
        </form>
    }
    .into_any()
}

/// Chosen options and own words, by question.
type Chosen = RwSignal<BTreeMap<String, Vec<String>>>;

fn answers(
    questions: &[Question],
    chosen: &BTreeMap<String, Vec<String>>,
    own: &BTreeMap<String, String>,
) -> Option<BTreeMap<String, Vec<String>>> {
    let mut answers = BTreeMap::new();
    for question in questions {
        let own = own.get(&question.id).map_or("", |s| s.trim());
        let mut list: Vec<String> = Vec::new();
        for value in chosen.get(&question.id).into_iter().flatten() {
            if value != OTHER {
                list.push(value.clone());
            } else if !own.is_empty() {
                list.push(own.to_owned());
            }
        }
        if list.is_empty() {
            return None;
        }
        answers.insert(question.id.clone(), list);
    }
    Some(answers)
}

#[component]
fn Questions(entry: RwSignal<Entry>) -> impl IntoView {
    let thread = expect_context::<Conversation>();
    let busy = RwSignal::new(false);
    let error = RwSignal::new(String::new());
    let chosen: Chosen = RwSignal::new(BTreeMap::new());
    let own: RwSignal<BTreeMap<String, String>> = RwSignal::new(BTreeMap::new());
    let questions = match entry.with_untracked(|e| e.body.clone()) {
        Body::Question { questions, .. } => questions,
        _ => Vec::new(),
    };
    let form = entry.with_untracked(|e| e.id.clone());
    let fields = questions
        .iter()
        .map(|q| view! { <Field form=form.clone() question=q.clone() chosen=chosen own=own/> })
        .collect_view();
    let ready = Memo::new(move |_| chosen.with(|c| own.with(|o| answers(&questions, c, o))));
    view! {
        <form class="agent-question" aria-label="Question" on:submit=move |e| {
            e.prevent_default();
            if let Some(answers) = ready.get_untracked() {
                reply(thread, entry, busy, error, Reply::Answer { answers });
            }
        }>
            <div class="agent-question-title">
                <Icon name="info"/>
                <strong>{move || format!("{} needs your input", thread.agent.get())}</strong>
            </div>
            {fields}
            {move || { let e = error.get(); (!e.is_empty()).then(|| view! { <p role="alert" class="error">{e}</p> }) }}
            <div class="agent-question-actions">
                <button class="primary-button" disabled=move || ready.with(Option::is_none) || busy.get()>
                    {move || if busy.get() { "Sending\u{2026}" } else { "Send answer" }}
                </button>
            </div>
        </form>
    }
}

#[component]
fn Field(
    form: String,
    question: Question,
    chosen: Chosen,
    own: RwSignal<BTreeMap<String, String>>,
) -> impl IntoView {
    let id = StoredValue::new(question.id);
    let multiple = question.multiple;
    let options = !question.options.is_empty();
    let kind = if multiple { "checkbox" } else { "radio" };
    let name = StoredValue::new(format!("{form}-{}", id.get_value()));
    let has = move |value: &str| {
        chosen.with(|c| id.with_value(|id| c.get(id).is_some_and(|l| l.iter().any(|v| v == value))))
    };
    let choose = move |value: String, on: bool| {
        chosen.update(|c| {
            let list = c.entry(id.get_value()).or_default();
            if !multiple {
                list.clear();
            }
            list.retain(|v| *v != value);
            if on {
                list.push(value);
            }
        });
    };
    let title = if question.secret {
        question.header.clone()
    } else {
        question.question.clone()
    };
    view! {
        <fieldset>
            <legend>
                {(!question.header.is_empty()).then(|| view! { <small>{question.header}</small> })}
                <span>{question.question}</span>
            </legend>
            {question.link.map(|link| view! {
                <a class="secondary-button pc-answer-link" href=link target="_blank" rel="noopener noreferrer"><Icon name="external"/>"Open the page"</a>
            })}
            {question.options.into_iter().map(|option| {
                let label = StoredValue::new(option.label.clone());
                let on = move || label.with_value(|l| has(l));
                view! {
                    <label class="agent-q-option" class:is-selected=on>
                        <input type=kind class="pc-choice" name=name.get_value() prop:checked=on
                            on:change=move |e| choose(label.get_value(), event_target_checked(&e))/>
                        <span class="agent-q-copy">
                            <strong>{option.label}</strong>
                            {(!option.description.is_empty()).then(|| view! { <small>{option.description}</small> })}
                        </span>
                    </label>
                }
            }).collect_view()}
            <label class="agent-q-option agent-question-other" class:is-selected=move || has(OTHER)>
                {options.then(|| view! {
                    <input type=kind class="pc-choice" aria-label="Your own answer" name=name.get_value() prop:checked=move || has(OTHER)
                        on:change=move |e| choose(OTHER.into(), event_target_checked(&e))/>
                })}
                <input type=if question.secret { "password" } else { "text" } maxlength="4000" autocomplete="off"
                    aria-label=if options { "Other answer".to_owned() } else { title }
                    placeholder=if options { "Something else\u{2026}" } else { "Your answer" }
                    prop:value=move || own.with(|o| id.with_value(|id| o.get(id).cloned().unwrap_or_default()))
                    on:input=move |e| {
                        let text = event_target_value(&e);
                        choose(OTHER.into(), !text.trim().is_empty());
                        own.update(|o| { o.insert(id.get_value(), text); });
                    }/>
            </label>
            {question.secret.then(|| view! {
                <p class="muted small">"The agent gets it in a file that is removed when its turn ends. It is not kept in the conversation."</p>
            })}
        </fieldset>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_question_needs_an_answer() {
        let question = |id: &str| Question {
            id: id.into(),
            header: String::new(),
            question: String::new(),
            options: Vec::new(),
            multiple: true,
            secret: false,
            link: None,
        };
        let questions = [question("a"), question("b")];
        let mut chosen = BTreeMap::from([("a".to_owned(), vec!["x".to_owned(), OTHER.to_owned()])]);
        let mut own = BTreeMap::from([("b".to_owned(), " y ".to_owned())]);
        assert_eq!(answers(&questions, &chosen, &own), None);
        chosen.insert("b".into(), vec![OTHER.into()]);
        let all = answers(&questions, &chosen, &own).unwrap();
        assert_eq!(all["a"], ["x"]);
        assert_eq!(all["b"], ["y"]);
        own.insert("b".into(), " ".into());
        assert_eq!(answers(&questions, &chosen, &own), None);
    }
}
