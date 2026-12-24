//! The user's PCs: the settings section, connecting one, and the password sheet.

use dar_agent_protocol::{ProviderInfo, Request, Runner};
use leptos::prelude::*;
use leptos::task::spawn_local;
use serde::Deserialize;
use serde_json::Value;

use super::store::{PairingInfo, Pcs};
use crate::agent::pages::StyledMeterBar;
use crate::agent::workspace::write_clipboard;
use crate::dates::local_date_time;
use crate::icons::Icon;
use crate::ui::{ActionMenu, Dialog, MenuAction, window};

/// Asks for the password once per session, whenever a request needs it.
#[component]
pub fn PasswordSheet(pcs: Pcs) -> impl IntoView {
    let password = RwSignal::new(String::new());
    let busy = RwSignal::new(false);
    let error = RwSignal::new(String::new());
    let submit = move |event: web_sys::SubmitEvent| {
        event.prevent_default();
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        error.set(String::new());
        spawn_local(async move {
            match pcs.confirm(&password.get_untracked()).await {
                Ok(()) => {}
                Err(e) if e.code == "invalidCredentials" => {
                    error.try_set("This password is not right.".into());
                }
                Err(e) => {
                    error.try_set(e.message);
                }
            }
            password.try_set(String::new());
            busy.try_set(false);
        });
    };
    view! {
        {move || pcs.asking.get().then(|| view! {
            <Dialog title="Work on your PCs" on_close=Callback::new(move |()| pcs.dismiss())>
                <form class="agent-git-form pc-sheet" on:submit=submit>
                    <p>"Agents run as you on your PCs. Type your Dar password to go on in this browser."</p>
                    <label>"Password"<input type="password" autofocus required autocomplete="current-password" prop:value=password
                        on:input=move |e| password.set(event_target_value(&e))/></label>
                    {move || { let e = error.get(); (!e.is_empty()).then(|| view! { <p role="alert" class="error">{e}</p> }) }}
                    <div class="dialog-actions">
                        <button type="button" class="secondary-button" on:click=move |_| pcs.dismiss()>"Cancel"</button>
                        <button class="primary-button" disabled=move || busy.get() || password.with(String::is_empty)>
                            {move || if busy.get() { "Checking\u{2026}" } else { "Continue" }}
                        </button>
                    </div>
                </form>
            </Dialog>
        })}
    }
}

/// Connects the PC that shows `code`.
#[component]
pub fn PairSheet(pcs: Pcs, code: String, on_close: Callback<Option<Runner>>) -> impl IntoView {
    let info: RwSignal<Option<PairingInfo>> = RwSignal::new(None);
    let name = RwSignal::new(String::new());
    let error = RwSignal::new(String::new());
    let busy = RwSignal::new(false);
    let code = StoredValue::new(code);
    spawn_local(async move {
        match pcs.pairing(&code.get_value()).await {
            Ok(found) => {
                name.try_set(found.name.clone());
                info.try_set(Some(found));
            }
            Err(e) if e.code == "notFound" => {
                error.try_set(
                    "This code does not work any more. Run dar-runner connect again.".into(),
                );
            }
            Err(e) => {
                error.try_set(e.message);
            }
        }
    });
    let submit = move |event: web_sys::SubmitEvent| {
        event.prevent_default();
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        error.set(String::new());
        spawn_local(async move {
            match pcs
                .pair(&code.get_value(), name.get_untracked().trim())
                .await
            {
                Ok(runner) => on_close.run(Some(runner)),
                Err(e) => {
                    if e.code != "cancelled" {
                        error.try_set(e.message);
                    }
                    busy.try_set(false);
                }
            }
        });
    };
    view! {
        <Dialog title="Connect a PC" on_close=Callback::new(move |()| on_close.run(None))>
            <form class="agent-git-form pc-sheet" on:submit=submit>
                {move || match info.get() {
                    None if error.with(String::is_empty) => view! { <p role="status">"Looking for the PC\u{2026}"</p> }.into_any(),
                    None => ().into_any(),
                    Some(found) => view! {
                        <p>
                            <strong>{found.hostname}</strong>
                            {if found.known { " wants to connect again." } else { " wants to connect to your Dar." }}
                            " Agents that you start here can then work in its folders as you. Only go on when the PC shows this code:"
                        </p>
                        <p class="pc-code">{code.with_value(|c| pretty(c))}</p>
                        <label>"Name"<input required maxlength="80" prop:value=name on:input=move |e| name.set(event_target_value(&e))/></label>
                    }.into_any(),
                }}
                {move || { let e = error.get(); (!e.is_empty()).then(|| view! { <p role="alert" class="error">{e}</p> }) }}
                <div class="dialog-actions">
                    <button type="button" class="secondary-button" on:click=move |_| on_close.run(None)>"Cancel"</button>
                    <button class="primary-button" disabled=move || busy.get() || info.with(Option::is_none) || name.with(|n| n.trim().is_empty())>
                        {move || if busy.get() { "Connecting\u{2026}" } else { "Connect" }}
                    </button>
                </div>
            </form>
        </Dialog>
    }
}

/// "2.1.341 · 5 models".
fn about(provider: &ProviderInfo) -> String {
    let models = match provider.models.len() {
        1 => "1 model".to_owned(),
        n => format!("{n} models"),
    };
    if provider.version.is_empty() {
        models
    } else {
        format!("{} \u{b7} {models}", provider.version)
    }
}

/// `ABCD-2345`, as the PC shows it.
fn pretty(code: &str) -> String {
    let code: String = code
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect::<String>()
        .to_uppercase();
    match code.split_at_checked(4) {
        Some((a, b)) if !b.is_empty() => format!("{a}-{b}"),
        _ => code,
    }
}

/// How to connect a PC: the command, and the code it shows.
#[component]
pub fn AddPc(on_code: Callback<String>) -> impl IntoView {
    let code = RwSignal::new(String::new());
    let copied = RwSignal::new(false);
    let origin = window().location().origin().unwrap_or_default();
    let command = StoredValue::new(format!("dar-runner connect {origin}"));
    let ready = move || code.with(|c| c.chars().filter(char::is_ascii_alphanumeric).count() == 8);
    let go = move || {
        if ready() {
            on_code.run(code.get_untracked());
        }
    };
    // No form: it also stands inside the one that adds a project.
    view! {
        <div class="pc-add">
            <p>"Run this on the PC, then open the address it shows or type its code here."</p>
            <div class="pc-shell">
                <code>{command.get_value()}</code>
                <button type="button" class="icon-button" aria-label="Copy command" title="Copy" on:click=move |_| spawn_local(async move {
                    if write_clipboard(&command.get_value()).await.is_ok() {
                        copied.try_set(true);
                        crate::sleep(1500).await;
                        copied.try_set(false);
                    }
                })>{move || view! { <Icon name=if copied.get() { "check" } else { "copy" }/> }}</button>
            </div>
            <div class="pc-code-row">
                <input aria-label="Code" placeholder="ABCD-2345" maxlength="12" autocomplete="off" autocapitalize="characters" spellcheck="false"
                    prop:value=code on:input=move |e| code.set(event_target_value(&e))
                    on:keydown=move |e| if e.key() == "Enter" { e.prevent_default(); go(); }/>
                <button type="button" class="primary-button" disabled=move || !ready() on:click=move |_| go()>"Connect"</button>
            </div>
        </div>
    }
}

/// "PCs" in Agent settings.
#[component]
pub fn PcSettings(pcs: Pcs, on_code: Callback<String>) -> impl IntoView {
    let ids = Memo::new(move |_| {
        pcs.runners.with(|list| {
            list.iter()
                .flatten()
                .map(|r| r.id.clone())
                .collect::<Vec<_>>()
        })
    });
    view! {
        <div class="agent-settings-stack">
            <For each=move || ids.get() key=|id| id.clone() let:id>
                <PcCard pcs=pcs id=id/>
            </For>
            <section class="agent-settings-card">
                <h3>{move || if ids.with(Vec::is_empty) { "Connect your PC" } else { "Connect another PC" }}</h3>
                <AddPc on_code=on_code/>
            </section>
            <p class="muted small">"Agents work as you in the folders of a PC, with your own Claude Code and Codex. What a PC allows is set on the PC itself, in ~/.config/dar-runner/policy.json."</p>
        </div>
    }
}

#[derive(Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Limits {
    available: bool,
    plan: Option<String>,
    windows: Vec<LimitWindow>,
    message: Option<String>,
}

#[derive(Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct LimitWindow {
    label: String,
    used_percent: f64,
    resets_at: Option<f64>,
}

#[component]
fn PcCard(pcs: Pcs, id: String) -> impl IntoView {
    let id = StoredValue::new(id);
    let runner = Memo::new(move |before: Option<&Option<Runner>>| {
        id.with_value(|id| pcs.runner(id))
            .or_else(|| before.cloned().flatten())
    });
    let naming = RwSignal::new(None::<String>);
    let removing = RwSignal::new(false);
    let busy = RwSignal::new("");
    let error = RwSignal::new(String::new());
    let limits: RwSignal<Option<Vec<(&'static str, Limits)>>> = RwSignal::new(None);
    let online = Memo::new(move |_| runner.with(|r| r.as_ref().is_some_and(|r| r.online)));
    let done = move |result: super::store::Result<()>| {
        busy.try_set("");
        if let Err(e) = result
            && e.code != "cancelled"
        {
            error.try_set(e.message);
        }
    };
    let refresh = move || {
        busy.set("Looking again\u{2026}");
        error.set(String::new());
        spawn_local(async move {
            let id = id.get_value();
            let answer = pcs.ask_runner::<Value>(&id, Request::Refresh {}).await;
            done(answer.map(|_| ()));
        });
    };
    let usage = move || {
        busy.set("Asking the agents\u{2026}");
        error.set(String::new());
        spawn_local(async move {
            let id = id.get_value();
            let answer = pcs.ask_runner::<Value>(&id, Request::Limits {}).await;
            done(answer.map(|answer| {
                let names = [("claude", "Claude Code"), ("codex", "Codex")];
                let found = names.into_iter().filter_map(|(key, name)| {
                    let value = answer.get(key).filter(|v| !v.is_null())?;
                    Some((name, serde_json::from_value(value.clone()).ok()?))
                });
                limits.try_set(Some(found.collect()));
            }));
        });
    };
    let rename = move |event: web_sys::SubmitEvent| {
        event.prevent_default();
        let Some(name) = naming.get_untracked() else {
            return;
        };
        naming.set(None);
        spawn_local(async move { done(pcs.rename_runner(&id.get_value(), name.trim()).await) });
    };
    let remove = move |_| {
        busy.set("Removing\u{2026}");
        spawn_local(async move { done(pcs.remove_runner(&id.get_value()).await) });
    };
    move || {
        let pc = runner.get()?;
        let info = pc.info;
        let name = StoredValue::new(pc.name);
        let seen = local_date_time(
            pc.seen_at,
            &[("dateStyle", "medium"), ("timeStyle", "short")],
        );
        Some(view! {
            <section class="agent-settings-card pc-card" aria-label=name.get_value()>
                <div class="agent-provider-card-head">
                    <span class=if pc.online { "agent-connected" } else { "agent-status-dot" }/>
                    {move || match naming.get() {
                        None => view! { <h3>{name.get_value()}</h3> }.into_any(),
                        Some(_) => view! {
                            <form class="pc-rename" on:submit=rename>
                                <input autofocus required maxlength="80" aria-label="Name" prop:value=move || naming.get().unwrap_or_default()
                                    on:input=move |e| naming.set(Some(event_target_value(&e)))/>
                                <button class="secondary-button">"Save"</button>
                            </form>
                        }.into_any(),
                    }}
                    <span class="agent-provider-badge">{if pc.online { "Online" } else { "Offline" }}</span>
                    <ActionMenu label="PC actions" actions=Callback::new(move |()| vec![
                        MenuAction::new("Usage limits", "chart").disabled(!online.get()).run(usage),
                        MenuAction::new("Look for agents again", "refresh").disabled(!online.get()).run(refresh),
                        MenuAction::new("Rename", "pencil").run(move || naming.set(Some(name.get_value()))),
                        MenuAction::new("Remove\u{2026}", "trash").danger().separator().run(move || removing.set(true)),
                    ])><Icon name="more"/></ActionMenu>
                </div>
                <p class="muted small">
                    {info.hostname}" \u{b7} dar-runner "{info.version}
                    {(!pc.online).then(|| format!(" \u{b7} last seen {seen}"))}
                </p>
                <ul class="agent-settings-models">
                    {info.providers.into_iter().map(|p| view! {
                        <li>
                            <strong>{p.name.clone()}</strong>
                            <small>{if p.ready { "Ready" } else { "Not ready" }}</small>
                            <span>{if p.ready { about(&p) } else { p.message }}</span>
                        </li>
                    }).collect_view()}
                </ul>
                <p class="muted small">{format!("Folders: {}. Most freedom: {}.", info.folders.join(", "), info.highest.label())}</p>
                {move || limits.get().map(|list| view! {
                    <div class="agent-meter-list">
                        {list.into_iter().map(|(name, l)| {
                            if !l.available {
                                let why = l.message.unwrap_or_else(|| "Usage limits are not available.".into());
                                return view! { <p class="muted small">{format!("{name}: {why}")}</p> }.into_any();
                            }
                            view! {
                                {l.windows.into_iter().map(|w| {
                                    let sub = w.resets_at.map(|at| format!("Resets {}", local_date_time(at, &[("weekday", "short"), ("hour", "numeric"), ("minute", "2-digit")]))).unwrap_or_default();
                                    view! { <StyledMeterBar label=w.label percent=w.used_percent subtitle=sub/> }
                                }).collect_view()}
                                {l.plan.map(|plan| view! { <p class="muted small">{format!("{name} plan: {plan}")}</p> })}
                            }.into_any()
                        }).collect_view()}
                    </div>
                })}
                {move || removing.get().then(|| view! {
                    <div class="pc-confirm" role="group" aria-label="Remove this PC">
                        <span>"Dar forgets this PC and it cannot connect any more. Its threads stay readable."</span>
                        <button type="button" class="secondary-button" on:click=move |_| removing.set(false)>"Cancel"</button>
                        <button type="button" class="danger-button" disabled=move || !busy.get().is_empty() on:click=remove>"Remove"</button>
                    </div>
                })}
                {move || (!busy.get().is_empty()).then(|| view! { <p class="muted small" role="status">{busy.get()}</p> })}
                {move || { let e = error.get(); (!e.is_empty()).then(|| view! { <p class="error" role="alert">{e}</p> }) }}
            </section>
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_code_looks_like_on_the_pc() {
        assert_eq!(pretty("abcd2345"), "ABCD-2345");
        assert_eq!(pretty("abcd-2345"), "ABCD-2345");
        assert_eq!(pretty("abc"), "ABC");
    }
}
