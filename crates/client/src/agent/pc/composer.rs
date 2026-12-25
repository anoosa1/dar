//! The message field, for an open thread and for a new one: text, files, commands, model,
//! permissions, plan mode, the messages that wait, Send and Stop.

use dar_agent_protocol::{
    Attachment, MAX_ATTACHMENT_BYTES, MAX_ATTACHMENTS, MAX_MESSAGE_BYTES, ModelInfo, Permission,
    QueueChange, Queued, Request, Runner, RunnerInfo, Settings, Workspace,
};
use leptos::html;
use leptos::prelude::*;
use leptos::task::spawn_local;
use send_wrapper::SendWrapper;
use serde::Deserialize;
use serde_json::json;
use wasm_bindgen::JsCast;

use super::entries::from_words;
use super::store::{Failure, Pcs};
use crate::agent::surfaces::ContextChip;
use crate::agent::workspace::{
    AgentModel, AgentThread, AttachButton, ContextMeter, ModelPicker, PromptInput, SlashCommand,
    files_from_list, focus_prevent_scroll, local_storage, long_text, session_storage, storage_get,
    storage_remove, storage_set,
};
use crate::icons::Icon;
use crate::random_uuid;
use crate::ui::{ActionMenu, MenuAction, document, listen};

/// The settings last used in any thread, for the next new one.
const LAST_USED: &str = "dar.agent.pc.settings";

/// The user's choices from Agent settings.
#[derive(Clone, Copy)]
pub struct Habits {
    pub send_key: Signal<&'static str>,
    pub follow_up: Signal<&'static str>,
    pub starred: Signal<Vec<String>>,
    pub on_star: Callback<String>,
}

/// A slash command or skill of the agent itself.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct AgentCommand {
    pub name: String,
    /// What it is in a message.
    pub insert: String,
    #[serde(default)]
    pub description: String,
}

#[derive(Deserialize)]
struct Commands {
    items: Vec<AgentCommand>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(default)]
struct Repository {
    git: bool,
    branch: Option<String>,
    branches: Vec<String>,
}

/// Where a new thread will be made.
#[derive(Clone)]
pub struct NewThread {
    pub project_id: String,
    pub folder: String,
    pub on_created: Callback<AgentThread>,
}

#[derive(Clone)]
struct Picked {
    id: String,
    file: SendWrapper<web_sys::File>,
    url: Option<String>,
    /// Set once Dar has it, so a repeated send does not upload it again.
    stored: Option<Attachment>,
}

fn models(info: &RunnerInfo) -> impl Iterator<Item = (&str, &ModelInfo)> {
    info.providers
        .iter()
        .filter(|p| p.ready)
        .flat_map(|p| p.models.iter().map(|m| (p.id.as_str(), m)))
}

/// The settings last used in any thread.
pub(super) fn last_used() -> Settings {
    storage_get(local_storage(), LAST_USED)
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub(super) fn picker_models(runner: Signal<Option<Runner>>) -> Signal<Vec<AgentModel>> {
    Signal::derive(move || {
        runner.with(|r| {
            let Some(runner) = r else { return Vec::new() };
            models(&runner.info)
                .map(|(provider, m)| AgentModel {
                    id: m.id.clone(),
                    name: m.name.clone(),
                    is_default: m.is_default,
                    efforts: Some(m.efforts.clone()),
                    default_effort: m.default_effort.clone(),
                    provider: Some(provider.to_owned()),
                })
                .collect::<Vec<_>>()
        })
    })
}

/// The nearest settings this PC can work with. `None` when no agent is ready there.
pub(super) fn usable(info: &RunnerInfo, wanted: &Settings) -> Option<Settings> {
    let (_, model) = models(info)
        .find(|(_, m)| m.id == wanted.model)
        .or_else(|| models(info).find(|(_, m)| m.is_default))
        .or_else(|| models(info).next())?;
    let effort = wanted
        .effort
        .clone()
        .filter(|e| model.efforts.contains(e))
        .or_else(|| model.default_effort.clone());
    Some(Settings {
        model: model.id.clone(),
        effort,
        permission: wanted.permission.min(info.highest),
        plan: wanted.plan,
    })
}

#[component]
pub fn Composer(
    pcs: Pcs,
    #[prop(into)] runner: Signal<Option<Runner>>,
    /// Where the unsent text is kept.
    draft_key: String,
    #[prop(optional_no_strip)] new: Option<NewThread>,
    habits: Habits,
    #[prop(into)] own_commands: Signal<Vec<SlashCommand>>,
    /// Text to put in the field.
    incoming: RwSignal<Option<String>>,
    chips: RwSignal<Vec<ContextChip>>,
    /// Set to leave plan mode and carry out the plan.
    #[prop(optional)]
    carry_out: Option<RwSignal<bool>>,
    /// Shown beside the main thread, which has a field of its own.
    #[prop(optional)]
    side: bool,
) -> impl IntoView {
    let key = StoredValue::new(draft_key);
    let is_new = new.is_some();
    let new = StoredValue::new(new);
    let draft =
        RwSignal::new(key.with_value(|k| storage_get(session_storage(), k).unwrap_or_default()));
    let files: RwSignal<Vec<Picked>> = RwSignal::new(Vec::new());
    let busy = RwSignal::new(false);
    let error = RwSignal::new(String::new());
    let field = NodeRef::<html::Textarea>::new();
    let chosen: RwSignal<Option<Settings>> = RwSignal::new(None);
    let place = RwSignal::new(Workspace::default());
    let state = pcs.state;
    let active = Memo::new(move |_| !is_new && state.with(|s| s.status.active()));

    let last_used = StoredValue::new(last_used());
    let settings = Memo::new(move |_| {
        let wanted = chosen
            .get()
            .or_else(|| {
                (!is_new)
                    .then(|| state.with(|s| s.settings.clone()))
                    .filter(|s| !s.model.is_empty())
            })
            .unwrap_or_else(|| last_used.get_value());
        match runner.get() {
            Some(runner) => usable(&runner.info, &wanted),
            None => Some(wanted).filter(|s| !s.model.is_empty()),
        }
    });
    let choose = move |change: &dyn Fn(&mut Settings)| {
        let mut next = settings.get_untracked().unwrap_or_default();
        change(&mut next);
        chosen.set(Some(next));
    };
    // Another device, or a sent message, changed the thread's settings.
    Effect::new(move |before: Option<Settings>| {
        let now = state.with(|s| s.settings.clone());
        if before.is_some_and(|b| b != now) && !is_new {
            chosen.set(None);
        }
        now
    });
    let provider = Memo::new(move |_| {
        let model = settings.get()?.model;
        runner.with(|r| {
            let info = &r.as_ref()?.info;
            models(info)
                .find(|(_, m)| m.id == model)
                .map(|(p, _)| p.to_owned())
        })
    });

    // Text.
    Effect::new(move |_| {
        let text = draft.get();
        key.with_value(|k| {
            if text.is_empty() {
                storage_remove(session_storage(), k);
            } else {
                let _ = storage_set(session_storage(), k, &text);
            }
        });
        if let Some(field) = field.get() {
            let rows: usize = text
                .split('\n')
                .map(|line| line.chars().count().div_ceil(75).max(1))
                .sum();
            field.set_rows(rows.clamp(if is_new { 3 } else { 2 }, 9) as u32);
        }
    });
    Effect::new(move |_| {
        if let Some(field) = field.get() {
            focus_prevent_scroll(&field);
        }
    });
    Effect::new(move |_| {
        if let Some(text) = incoming.get() {
            incoming.set(None);
            if !text.is_empty() {
                draft.set(text);
                if let Some(field) = field.get_untracked() {
                    focus_prevent_scroll(&field);
                }
            }
        }
    });

    // Files.
    let add = Callback::new(move |list: Vec<web_sys::File>| {
        error.set(String::new());
        for file in list {
            if files.with_untracked(Vec::len) >= MAX_ATTACHMENTS {
                error.set(format!("A message can have up to {MAX_ATTACHMENTS} files."));
                break;
            }
            if file.size() > MAX_ATTACHMENT_BYTES as f64 {
                error.set(format!("{} is larger than 20 MiB.", file.name()));
                continue;
            }
            let url = file
                .type_()
                .starts_with("image/")
                .then(|| web_sys::Url::create_object_url_with_blob(&file).ok())
                .flatten();
            files.update(|l| {
                l.push(Picked {
                    id: random_uuid(),
                    file: SendWrapper::new(file),
                    url,
                    stored: None,
                })
            });
        }
    });
    let forget = move |keep: &dyn Fn(&Picked) -> bool| {
        files.update(|list| {
            list.retain(|f| {
                let keep = keep(f);
                if !keep && let Some(url) = &f.url {
                    let _ = web_sys::Url::revoke_object_url(url);
                }
                keep
            })
        });
    };
    on_cleanup(move || {
        files.try_with_untracked(|list| {
            for url in list.iter().filter_map(|f| f.url.as_ref()) {
                let _ = web_sys::Url::revoke_object_url(url);
            }
        });
    });

    // Sending. A message keeps its ID until it arrived, so trying again never sends it twice.
    let message: StoredValue<Option<(String, String)>> = StoredValue::new(None);
    let thread: StoredValue<Option<String>> = StoredValue::new(None);
    let deliver = move |content: String, settings: Settings, queue: bool| async move {
        let mut created = None;
        if let Some(new) = new.get_value() {
            let id = thread.get_value().unwrap_or_else(random_uuid);
            thread.set_value(Some(id.clone()));
            let row: AgentThread = pcs.create_thread(&id, &new.project_id).await?;
            pcs.watch(Some(id));
            let place = place.get_untracked();
            if place.worktree {
                pcs.place(place).await?;
            }
            created = Some((new.on_created, row));
        }
        let mut attachments = Vec::new();
        for picked in files.get_untracked() {
            let stored = match picked.stored {
                Some(stored) => stored,
                None => {
                    let stored = pcs.upload(picked.file.take()).await?;
                    files.try_update(|l| {
                        if let Some(f) = l.iter_mut().find(|f| f.id == picked.id) {
                            f.stored = Some(stored.clone());
                        }
                    });
                    stored
                }
            };
            attachments.push(stored);
        }
        let id = match message.try_get_value().flatten() {
            Some((id, same)) if same == content => id,
            _ => random_uuid(),
        };
        message.try_set_value(Some((id.clone(), content.clone())));
        let queued = Queued {
            id,
            content,
            settings,
            attachments,
            origin: None,
            fresh: false,
        };
        pcs.send(queued, queue).await?;
        message.try_set_value(None);
        Ok::<_, Failure>(created)
    };
    // `text` is a message that is not in the field.
    let send = move |text: Option<String>, queue: bool| {
        let own = text.is_none();
        let mut content = text.unwrap_or_else(|| draft.get_untracked().trim().to_owned());
        if own {
            for chip in chips.get_untracked() {
                content = format!("{content}\n\n{}", chip.content);
            }
            content = content.trim().to_owned();
        }
        let empty = content.is_empty() && files.with_untracked(Vec::is_empty);
        if busy.get_untracked() || empty {
            return;
        }
        let Some(settings) = settings.get_untracked() else {
            error.set("No agent is ready on this PC.".into());
            return;
        };
        if content.len() > MAX_MESSAGE_BYTES {
            error.set("This message is too long. Attach the text as a file instead.".into());
            return;
        }
        busy.set(true);
        error.set(String::new());
        if let Ok(text) = serde_json::to_string(&Settings {
            plan: false,
            ..settings.clone()
        }) {
            let _ = storage_set(local_storage(), LAST_USED, &text);
        }
        spawn_local(async move {
            let answer = deliver(content, settings, queue).await;
            busy.try_set(false);
            match answer {
                Ok(created) => {
                    if own {
                        draft.try_set(String::new());
                        chips.try_set(Vec::new());
                    }
                    forget(&|_| false);
                    if let Some((on_created, row)) = created {
                        key.try_with_value(|k| storage_remove(session_storage(), k));
                        on_created.run(row);
                    }
                }
                Err(e) if e.code == "cancelled" => {}
                Err(e) => {
                    error.try_set(e.message);
                }
            }
            // The field was disabled while it was sent, and still is until the page follows
            // `busy`. On a phone the keyboard stays away.
            if let Some(field) = field.try_get_untracked().flatten()
                && !super::preview::media("(pointer: coarse)")
            {
                field.set_disabled(false);
                focus_prevent_scroll(&field);
            }
        });
    };
    let queue_first = move || active.get_untracked() && habits.follow_up.get_untracked() == "queue";
    if let Some(carry_out) = carry_out {
        Effect::new(move |_| {
            if carry_out.get() {
                carry_out.set(false);
                choose(&|s| s.plan = false);
                send(Some("Carry out the plan.".into()), false);
            }
        });
    }
    let act = move |change: QueueChange| {
        spawn_local(async move {
            if let Err(e) = pcs.change_queue(change).await
                && e.code != "cancelled"
            {
                error.try_set(e.message);
            }
        });
    };
    let stop = move || {
        spawn_local(async move {
            if let Err(e) = pcs.stop().await {
                error.try_set(e.message);
            }
        });
    };

    let on_key = move |e: web_sys::KeyboardEvent| {
        let inside = field.get_untracked().is_some_and(|f| is_focused(&f));
        if !inside || e.default_prevented() || !draft.with_untracked(String::is_empty) {
            return;
        }
        if e.key() == "Escape" && active.get_untracked() {
            e.prevent_default();
            stop();
        } else if e.key() == "ArrowUp" && e.alt_key() {
            let last = state.with_untracked(|s| s.queue.iter().rfind(|q| editable(q)).cloned());
            if let Some(last) = last {
                e.prevent_default();
                draft.set(last.content);
                act(QueueChange::Remove { id: last.id });
            }
        }
    };
    // What is typed or pasted with nothing else in use belongs in the message.
    if !side {
        listen(&document(), "keydown", false, move |e| {
            let Ok(e) = e.dyn_into::<web_sys::KeyboardEvent>() else {
                return;
            };
            let held = e.ctrl_key() || e.meta_key() || e.alt_key() || e.is_composing();
            let key = e.key();
            let typed = key.chars().count() == 1 && key != " ";
            if typed && !held && !e.default_prevented() && nothing_in_use() {
                // The character itself arrives once the field has the focus.
                if let Some(field) = field.try_get_untracked().flatten() {
                    focus_prevent_scroll(&field);
                }
            }
        });
        listen(&document(), "paste", false, move |e| {
            let Ok(e) = e.dyn_into::<web_sys::ClipboardEvent>() else {
                return;
            };
            let Some(data) = e.clipboard_data() else {
                return;
            };
            if e.default_prevented() || !nothing_in_use() {
                return;
            }
            let mut pasted = files_from_list(data.files(), false);
            pasted.extend(pasted.is_empty().then(|| long_text(&data)).flatten());
            let text = data.get_data("text/plain").unwrap_or_default();
            if !pasted.is_empty() {
                add.run(pasted);
            } else if !text.is_empty() {
                draft.update(|d| d.push_str(&text));
            } else {
                return;
            }
            e.prevent_default();
            if let Some(field) = field.try_get_untracked().flatten() {
                focus_prevent_scroll(&field);
            }
        });
    }

    // The agent's own commands, once a command is typed.
    let commands: RwSignal<Vec<AgentCommand>> = RwSignal::new(Vec::new());
    let typing = Memo::new(move |_| draft.with(|d| d.starts_with('/')));
    Effect::new(move |loaded: Option<Option<String>>| {
        let loaded = loaded.flatten();
        let provider = provider.get();
        if is_new || !typing.get() || !pcs.confirmed.get() || provider == loaded {
            return loaded;
        }
        if let Some(provider) = provider.clone() {
            commands.set(Vec::new());
            spawn_local(async move {
                let params = json!({ "provider": provider });
                if let Ok(found) = pcs.ask_thread::<Commands>("commands", params).await {
                    commands.try_set(found.items);
                }
            });
        }
        provider
    });

    let picker_models = picker_models(runner);
    let permission =
        Memo::new(move |_| settings.with(|s| s.as_ref().map(|s| s.permission).unwrap_or_default()));
    let planning = Memo::new(move |_| settings.with(|s| s.as_ref().is_some_and(|s| s.plan)));
    let empty = Memo::new(move |_| {
        draft.with(|d| d.trim().is_empty())
            && files.with(Vec::is_empty)
            && chips.with(Vec::is_empty)
    });
    let prompts = Signal::derive(move || {
        pcs.rows.with(|rows| {
            rows.iter()
                .filter(|r| r.kind == super::store::Kind::User && !is_new)
                .map(|r| {
                    r.entry.with_untracked(|e| match &e.body {
                        dar_agent_protocol::Body::User {
                            text, origin: None, ..
                        } => text.clone(),
                        _ => String::new(),
                    })
                })
                .filter(|t| !t.is_empty())
                .collect::<Vec<_>>()
        })
    });
    let placeholder = Signal::derive(move || {
        if planning.get() {
            "Describe what to plan"
        } else if active.get() {
            "Add to the running turn"
        } else if is_new {
            "Describe a task, @ for files, / for commands"
        } else {
            "Ask for anything, @ for files, / for commands"
        }
        .to_owned()
    });
    let hint = move || {
        let runner = runner.get();
        match runner {
            _ if busy.get() => "Sending\u{2026}".to_owned(),
            None if pcs.runners.with(Option::is_some) => {
                "This PC is not connected to Dar any more. Connect it again to go on.".into()
            }
            Some(r) if !r.online => {
                format!(
                    "{} is offline. Your message is sent when it is back.",
                    r.name
                )
            }
            Some(r) if models(&r.info).next().is_none() => {
                let why = r.info.providers.iter().map(|p| p.message.as_str());
                let why = why.filter(|m| !m.is_empty()).collect::<Vec<_>>().join(" ");
                format!("No agent is ready on {}. {why}", r.name)
            }
            _ => String::new(),
        }
    };

    view! {
        <form class="agent-composer-area pc-composer" on:keydown=on_key on:submit=move |e| {
            e.prevent_default();
            send(None, queue_first());
        }>
            {move || { let e = error.get(); (!e.is_empty()).then(|| view! { <p role="alert" class="error">{e}</p> }) }}
            {(!is_new).then(|| view! { <Waiting pcs=pcs draft=draft active=active act=Callback::new(act)/> })}
            {move || {
                let list = chips.get();
                (!list.is_empty()).then(|| view! {
                    <div class="agent-context-chips" aria-label="Attached context">
                        {list.into_iter().map(|chip| view! {
                            <span class="agent-context-chip" title=chip.content>
                                <Icon name="chat"/>
                                <span>{chip.label}</span>
                                <button type="button" aria-label="Remove context" on:click=move |_| chips.update(|l| l.retain(|c| c.id != chip.id))><Icon name="close"/></button>
                            </span>
                        }).collect_view()}
                    </div>
                })
            }}
            <div class="agent-composer" class:is-plan=planning
                on:dragover=move |e: web_sys::DragEvent| {
                    let files = e.data_transfer().is_some_and(|d| d.types().includes(&"Files".into(), 0));
                    if files {
                        e.prevent_default();
                        mark_drop(&e, true);
                    }
                }
                on:dragleave=move |e| mark_drop(&e, false)
                on:drop=move |e| {
                    mark_drop(&e, false);
                    let dropped = e.data_transfer().map(|d| files_from_list(d.files(), false)).unwrap_or_default();
                    if !dropped.is_empty() {
                        e.prevent_default();
                        add.run(dropped);
                    }
                }>
                {move || {
                    let list = files.get();
                    (!list.is_empty()).then(|| view! {
                        <ul class="agent-pictures" aria-label="Attached files">
                            {list.into_iter().map(|item| {
                                let name = item.file.name();
                                view! {
                                    <li class:pc-file=item.url.is_none()>
                                        {match item.url.clone() {
                                            Some(url) => view! { <img src=url alt=name.clone()/> }.into_any(),
                                            None => view! { <Icon name="file"/><span title=name.clone()>{name.clone()}</span> }.into_any(),
                                        }}
                                        <button type="button" class="icon-button" aria-label=format!("Remove {name}") on:click=move |_| forget(&|f| f.id != item.id)><Icon name="close"/></button>
                                    </li>
                                }
                            }).collect_view()}
                        </ul>
                    })
                }}
                <PromptInput
                    input_ref=field
                    id=if side { "agent-side-message" } else { "agent-message" }
                    value=draft
                    on_change=Callback::new(move |v| draft.set(v))
                    on_submit=Callback::new(move |()| send(None, queue_first()))
                    disabled=busy
                    placeholder=placeholder
                    send_key=habits.send_key
                    thread_id=Signal::derive(move || if is_new { String::new() } else { pcs.thread.get().unwrap_or_default() })
                    prompts=prompts
                    commands=own_commands
                    on_files=add
                    agent_commands=commands
                    any_file=true
                />
                <div class="agent-composer-controls">
                    <AttachButton on_files=add disabled=busy any_file=true/>
                    {move || if picker_models.with(Vec::is_empty) {
                        view! { <span class="agent-provider-state"><span class="agent-status-dot"/>"No agent ready"</span> }.into_any()
                    } else {
                        view! {
                            <ModelPicker
                                models=picker_models
                                value=Signal::derive(move || settings.get().unwrap_or_default().model)
                                on_change=Callback::new(move |id: String| choose(&|s| s.model = id.clone()))
                                effort=Signal::derive(move || settings.get().and_then(|s| s.effort).unwrap_or_default())
                                on_effort=Callback::new(move |v: String| choose(&|s| s.effort = Some(v.clone())))
                                disabled=busy
                                starred=habits.starred
                                on_toggle_star=habits.on_star
                            />
                        }.into_any()
                    }}
                    <PermissionMenu runner=runner value=permission on_change=Callback::new(move |p| choose(&|s| s.permission = p))/>
                    <button type="button" class="agent-plan-toggle" aria-pressed=move || planning.get().to_string()
                        title="Plan first: the agent proposes a plan and changes nothing"
                        on:click=move |_| choose(&|s| s.plan = !s.plan)>
                        <Icon name="list"/><span>"Plan"</span>
                    </button>
                    <span class="pc-space"/>
                    <ContextMeter
                        used=Signal::derive(move || (!is_new).then(|| state.with(|s| s.context.used as f64)))
                        window_size=Signal::derive(move || (!is_new).then(|| state.with(|s| s.context.window as f64)))
                    />
                    {move || (active.get() && !empty.get()).then(|| {
                        let queue = habits.follow_up.get() == "queue";
                        let label = if queue { "Join turn" } else { "Queue" };
                        let title = if queue { "Send it into the running turn" } else { "Send it after this turn" };
                        view! { <button type="button" class="agent-queue-button" title=title disabled=busy on:click=move |_| send(None, !queue)>{label}</button> }
                    })}
                    {move || if active.get() && empty.get() {
                        view! { <button type="button" class="agent-send agent-stop" aria-label="Stop" title="Stop" on:click=move |_| stop()><span aria-hidden="true"/></button> }.into_any()
                    } else {
                        let label = move || {
                            if !active.get() { "Send" } else if habits.follow_up.get() == "queue" { "Queue" } else { "Send into the running turn" }
                        };
                        view! {
                            <button class="agent-send" aria-label=label title=label disabled=move || busy.get() || empty.get() || settings.with(Option::is_none)><Icon name="send"/></button>
                        }.into_any()
                    }}
                </div>
            </div>
            {new.get_value().map(|new| view! { <Where pcs=pcs runner=runner folder=new.folder place=place/> })}
            <div class="agent-composer-hint" role="status">{hint}</div>
        </form>
    }
}

/// What the agent may do without asking, as far as the PC allows it.
#[component]
pub(super) fn PermissionMenu(
    #[prop(into)] runner: Signal<Option<Runner>>,
    #[prop(into)] value: Signal<Permission>,
    on_change: Callback<Permission>,
) -> impl IntoView {
    let highest = move || runner.with(|r| r.as_ref().map_or(Permission::Full, |r| r.info.highest));
    view! {
        <ActionMenu class="pc-permission" label=Signal::derive(move || format!("Permissions: {}", value.get().label()))
            actions=Callback::new(move |()| {
                Permission::ALL.into_iter().map(|p| {
                    let limited = p > highest();
                    MenuAction::new(p.label(), permission_icon(p))
                        .hint(if limited { "Not allowed by this PC" } else { p.hint() })
                        .current(value.get() == p)
                        .disabled(limited)
                        .run(move || on_change.run(p))
                }).collect()
            })>
            {move || view! { <Icon name=permission_icon(value.get())/> }}
            <span>{move || value.get().label()}</span>
        </ActionMenu>
    }
}

fn permission_icon(permission: Permission) -> &'static str {
    match permission {
        Permission::Supervised => "eye",
        Permission::Edits => "pencil",
        Permission::Workspace => "shield",
        Permission::Full => "unlock",
    }
}

fn mark_drop(event: &web_sys::DragEvent, on: bool) {
    let target = event.current_target();
    if let Some(el) = target.and_then(|t| t.dyn_into::<web_sys::Element>().ok()) {
        let _ = if on {
            el.set_attribute("data-drop", "true")
        } else {
            el.remove_attribute("data-drop")
        };
    }
}

fn is_focused(el: &web_sys::Element) -> bool {
    document().active_element().as_ref() == Some(el)
}

/// Whether no field, button, menu or dialog would take what is typed.
fn nothing_in_use() -> bool {
    let free = document().active_element().is_none_or(|el| {
        el.matches("body,main,article,section,button")
            .unwrap_or(false)
    });
    let open = document().query_selector("dialog[open],[data-editor-pane],[role=menu]");
    free && matches!(open, Ok(None))
}

/// Whether a message that waits can go back into the field.
fn editable(message: &Queued) -> bool {
    message.attachments.is_empty() && message.origin.is_none()
}

/// Messages that are sent after this turn.
#[component]
fn Waiting(
    pcs: Pcs,
    draft: RwSignal<String>,
    active: Memo<bool>,
    act: Callback<QueueChange>,
) -> impl IntoView {
    let queue = Memo::new(move |_| pcs.state.with(|s| s.queue.clone()));
    let held = Memo::new(move |_| pcs.state.with(|s| s.held));
    view! {
        {move || {
            let list = queue.get();
            (!list.is_empty()).then(|| view! {
                <div class="agent-queued-stack" role="group" aria-label="Queued messages">
                    {held.get().then(|| view! {
                        <div class="agent-queued pc-held">
                            <Icon name="pause"/>
                            <span>"These wait because the last turn did not finish."</span>
                            <button type="button" class="text-button" on:click=move |_| act.run(QueueChange::Resume)>"Continue"</button>
                        </div>
                    })}
                    {list.iter().enumerate().map(|(i, item)| {
                        let id = StoredValue::new(item.id.clone());
                        let text = StoredValue::new(item.content.clone());
                        let before = i.checked_sub(1).map(|i| list[i].id.clone());
                        let files = item.attachments.len();
                        let from = item.origin.as_ref().map(from_words);
                        let can_edit = editable(item);
                        view! {
                            <div class="agent-queued">
                                <Icon name="clock"/>
                                <span>
                                    {from.map(|from| view! { <strong>{from}</strong> })}
                                    <span>{item.content.clone()}</span>
                                    {(files > 0).then(|| view! { <small>{format!("+ {files} {}", if files == 1 { "file" } else { "files" })}</small> })}
                                </span>
                                {before.map(|before| view! {
                                    <button type="button" class="icon-button pc-up" aria-label="Send earlier" title="Send earlier"
                                        on:click=move |_| act.run(QueueChange::Move { id: id.get_value(), before: Some(before.clone()) })><Icon name="chevron"/></button>
                                })}
                                <button type="button" class="text-button" on:click=move |_| act.run(QueueChange::SendNow { id: id.get_value() })>
                                    {move || if active.get() { "Join turn" } else { "Send now" }}
                                </button>
                                {can_edit.then(|| view! {
                                    <button type="button" class="icon-button" aria-label="Edit" title="Edit" disabled=move || !draft.with(String::is_empty)
                                        on:click=move |_| {
                                            draft.set(text.get_value());
                                            act.run(QueueChange::Remove { id: id.get_value() });
                                        }><Icon name="pencil"/></button>
                                })}
                                <button type="button" class="icon-button" aria-label="Remove" title="Remove"
                                    on:click=move |_| act.run(QueueChange::Remove { id: id.get_value() })><Icon name="close"/></button>
                            </div>
                        }
                    }).collect_view()}
                </div>
            })
        }}
    }
}

/// A new thread works in the project's folder, or in its own worktree with its own branch.
#[component]
fn Where(
    pcs: Pcs,
    #[prop(into)] runner: Signal<Option<Runner>>,
    folder: String,
    place: RwSignal<Workspace>,
) -> impl IntoView {
    let repository: RwSignal<Option<Repository>> = RwSignal::new(None);
    let folder = StoredValue::new(folder);
    let runner_id =
        Memo::new(move |_| runner.with(|r| r.as_ref().filter(|r| r.online).map(|r| r.id.clone())));
    let load = move || {
        let Some(id) = runner_id.get_untracked() else {
            return;
        };
        if repository.with_untracked(Option::is_some) {
            return;
        }
        spawn_local(async move {
            let request = Request::Inspect {
                path: folder.get_value(),
            };
            if let Ok(found) = pcs.ask_runner::<Repository>(&id, request).await {
                repository.try_set(Some(found));
            }
        });
    };
    Effect::new(move |_| {
        if runner_id.get().is_some() && pcs.confirmed.get() {
            load();
        }
    });
    let no_git = move || repository.with(|r| r.as_ref().is_some_and(|r| !r.git));
    let own = Memo::new(move |_| place.with(|p| p.worktree));
    let base = move || {
        place
            .with(|p| p.base.clone())
            .or_else(|| repository.with(|r| r.as_ref().and_then(|r| r.branch.clone())))
            .unwrap_or_else(|| "current branch".into())
    };
    view! {
        <div class="pc-where">
            <span title=folder.get_value()><Icon name="folder"/><code>{folder.get_value()}</code></span>
            {move || (!no_git()).then(|| view! {
                <ActionMenu label="Where to work" on_open=Callback::new(move |()| load()) actions=Callback::new(move |()| vec![
                    MenuAction::new("This folder", "folder").hint("Works on your files as they are now")
                        .current(!own.get()).run(move || place.set(Workspace::default())),
                    MenuAction::new("Own worktree", "branch").hint("A separate copy with its own branch")
                        .current(own.get()).run(move || place.update(|p| p.worktree = true)),
                ])>
                    <span>{move || if own.get() { "Own worktree" } else { "This folder" }}</span><Icon name="chevron"/>
                </ActionMenu>
            })}
            {move || own.get().then(|| view! {
                <ActionMenu label="Start from branch" actions=Callback::new(move |()| {
                    let list = repository.get().unwrap_or_default().branches;
                    list.into_iter().map(|branch| {
                        let current = base() == branch;
                        let next = branch.clone();
                        MenuAction::new(branch, "branch").current(current)
                            .run(move || place.update(|p| p.base = Some(next.clone())))
                    }).collect()
                })>
                    <span>{move || format!("from {}", base())}</span><Icon name="chevron"/>
                </ActionMenu>
            })}
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dar_agent_protocol::ProviderInfo;

    #[test]
    fn settings_fit_the_pc() {
        let model = |id: &str, is_default| ModelInfo {
            id: id.into(),
            is_default,
            efforts: vec!["low".into(), "high".into()],
            default_effort: Some("high".into()),
            ..ModelInfo::default()
        };
        let mut info = RunnerInfo {
            highest: Permission::Edits,
            providers: vec![ProviderInfo {
                id: "claude".into(),
                ready: true,
                models: vec![model("a", false), model("b", true)],
                ..ProviderInfo::default()
            }],
            ..RunnerInfo::default()
        };
        let wanted = Settings {
            model: "gone".into(),
            effort: Some("max".into()),
            permission: Permission::Full,
            plan: true,
        };
        let fitting = usable(&info, &wanted).unwrap();
        assert_eq!(fitting.model, "b");
        assert_eq!(fitting.effort.as_deref(), Some("high"));
        assert_eq!(fitting.permission, Permission::Edits);
        assert!(fitting.plan);
        info.providers[0].ready = false;
        assert_eq!(usable(&info, &wanted), None);
    }
}
