//! Prompts that start by themselves in projects on the user's PCs.

use dar_agent_protocol::{MIN_MINUTES, Permission, Runner, Schedule, ScheduleItem, Settings, When};
use leptos::prelude::*;
use leptos::task::spawn_local;

use super::composer::{PermissionMenu, last_used, picker_models, usable};
use super::project::source;
use super::store::{Pcs, Result};
use crate::agent::surfaces::AgentScheduleEntry;
use crate::agent::workspace::{
    AgentProject, AgentThread, ModelPicker, local_datetime, parse_datetime_local, use_now,
};
use crate::dates::local_date_time;
use crate::icons::Icon;
use crate::random_uuid;
use crate::ui::{Dialog, Select};
use crate::workspace::browser_timezone;

const DAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
const REFRESH_MS: u32 = 20_000;

fn moment(at: f64) -> String {
    local_date_time(
        at,
        &[
            ("weekday", "short"),
            ("month", "short"),
            ("day", "numeric"),
            ("hour", "numeric"),
            ("minute", "2-digit"),
        ],
    )
}

fn clock(minute: u16) -> String {
    format!("{:02}:{:02}", minute / 60, minute % 60)
}

/// "Weekdays at 09:00". `here` is the time zone of this browser.
fn words(schedule: &Schedule, here: &str) -> String {
    match &schedule.when {
        When::Never => "Only when you start it".into(),
        When::Once { at } => format!("Once, {}", moment(*at)),
        When::Every { minutes } => match (minutes, minutes % 1440, minutes % 60) {
            (1440, ..) => "Every day".into(),
            (n, 0, _) => format!("Every {} days", n / 1440),
            (60, ..) => "Every hour".into(),
            (n, _, 0) => format!("Every {} hours", n / 60),
            (n, ..) => format!("Every {n} minutes"),
        },
        When::Daily { minute, days } => {
            let mut days = days.clone();
            days.sort_unstable();
            let on = match days.as_slice() {
                [] | [0, 1, 2, 3, 4, 5, 6] => "Every day".to_owned(),
                [0, 1, 2, 3, 4] => "Weekdays".into(),
                [5, 6] => "Weekends".into(),
                some => {
                    let names = some
                        .iter()
                        .filter_map(|d| DAYS.get(usize::from(*d)).copied());
                    names.collect::<Vec<_>>().join(", ")
                }
            };
            let zone = if schedule.zone == here {
                String::new()
            } else {
                format!(" ({})", schedule.zone.replace('_', " "))
            };
            format!("{on} at {}{zone}", clock(*minute))
        }
    }
}

/// The cadences that could be chosen before prompts started by themselves.
fn from_before(cadence: &str) -> When {
    let daily = |days: &[u8]| When::Daily {
        minute: 9 * 60,
        days: days.to_vec(),
    };
    match cadence {
        "Daily at 09:00" => daily(&[]),
        "Weekdays at 09:00" => daily(&[0, 1, 2, 3, 4]),
        "Weekly on Monday" => daily(&[0]),
        "Every 6 hours" => When::Every { minutes: 360 },
        _ => When::Never,
    }
}

fn pc_of(pcs: Pcs, projects: &[AgentProject], id: &str) -> Option<Runner> {
    let project = projects.iter().find(|p| p.id == id)?;
    pcs.runner(source(&project.source_ref)?.0)
}

/// What the form holds, and which schedule it changes.
#[derive(Clone, PartialEq)]
struct Draft {
    id: String,
    project_id: String,
    schedule: Schedule,
    new: bool,
    /// The prompt from before that this one replaces.
    old: Option<String>,
}

#[component]
pub fn AutomationsPage(
    pcs: Pcs,
    /// Projects on PCs.
    #[prop(into)]
    projects: Signal<Vec<AgentProject>>,
    #[prop(into)] threads: Signal<Vec<AgentThread>>,
    /// The project that is open, for a new one.
    #[prop(into)]
    current: Signal<String>,
    /// Prompts from before they could start by themselves.
    #[prop(into)]
    saved: Signal<Vec<AgentScheduleEntry>>,
    on_saved: Callback<Vec<AgentScheduleEntry>>,
    /// Shows a thread.
    on_open: Callback<String>,
    on_pcs: Callback<()>,
    on_back: Callback<()>,
) -> impl IntoView {
    let list: RwSignal<Option<Vec<ScheduleItem>>> = RwSignal::new(None);
    let error = RwSignal::new(String::new());
    let busy = RwSignal::new(false);
    let draft: RwSignal<Option<Draft>> = RwSignal::new(None);
    let removing: RwSignal<Option<ScheduleItem>> = RwSignal::new(None);
    let here = StoredValue::new(browser_timezone());

    let load = move || {
        spawn_local(async move {
            match pcs.schedules().await {
                Ok(items) => {
                    list.try_set(Some(items));
                }
                Err(e) => {
                    error.try_set(e.message);
                }
            }
        });
    };
    // Runs and agents change them too.
    let tick = use_now(Signal::from(true), REFRESH_MS);
    Effect::new(move |_| {
        tick.track();
        load();
    });
    let act = move |work: std::pin::Pin<Box<dyn Future<Output = Result<()>>>>| {
        busy.set(true);
        error.set(String::new());
        spawn_local(async move {
            if let Err(e) = work.await
                && e.code != "cancelled"
            {
                error.try_set(e.message);
            }
            busy.try_set(false);
            load();
        });
    };

    let start = move || {
        let project = projects.with_untracked(|list| {
            let open = current.get_untracked();
            let found = list.iter().find(|p| p.id == open).or(list.first());
            found.map(|p| p.id.clone())
        });
        let Some(project_id) = project else { return };
        draft.set(Some(Draft {
            id: random_uuid(),
            project_id,
            new: true,
            old: None,
            schedule: Schedule {
                settings: last_used(),
                when: from_before("Daily at 09:00"),
                zone: here.get_value(),
                enabled: true,
                ..Schedule::default()
            },
        }));
    };
    let forget = move |id: &str| {
        let mut rest = saved.get_untracked();
        rest.retain(|s| s.id != id);
        on_saved.run(rest);
    };
    let none = Memo::new(move |_| projects.with(Vec::is_empty));

    view! {
        <section class="agent-page" aria-label="Automations">
            <header class="agent-page-head">
                <button type="button" class="icon-button" aria-label="Back to threads" on:click=move |_| on_back.run(())><Icon name="back"/></button>
                <div>
                    <h1>"Automations"</h1>
                    <p>"Prompts that start by themselves in a project on one of your PCs."</p>
                </div>
                <button type="button" class="primary-button" disabled=move || none.get() || draft.with(Option::is_some) on:click=move |_| start()>
                    <Icon name="plus"/>"New automation"
                </button>
            </header>
            <div class="agent-page-scroll">
                {move || { let e = error.get(); (!e.is_empty()).then(|| view! { <p class="error" role="alert">{e}</p> }) }}
                {move || draft.get().map(|d| {
                    let old = d.old.clone();
                    view! {
                        <Form pcs=pcs projects=projects threads=threads draft=d
                            on_close=Callback::new(move |()| draft.set(None))
                            on_done=Callback::new(move |()| {
                                if let Some(old) = &old { forget(old); }
                                draft.set(None);
                                load();
                            })/>
                    }
                })}
                {move || none.get().then(|| view! {
                    <div class="agent-review-empty">
                        <Icon name="clock"/>
                        <h3>"No project on a PC"</h3>
                        <p>"Automations work in the folders of your PCs. Connect one, then add a project from it."</p>
                        <button type="button" class="primary-button" on:click=move |_| on_pcs.run(())>"PCs"</button>
                    </div>
                })}
                {move || list.with(Option::is_none).then(|| view! { <p class="muted" role="status">"Loading\u{2026}"</p> })}
                {move || (!none.get() && draft.with(Option::is_none) && list.with(|l| l.as_ref().is_some_and(Vec::is_empty))).then(|| view! {
                    <div class="agent-review-empty">
                        <Icon name="clock"/>
                        <h3>"No automations yet"</h3>
                        <p>"Let an agent look at failing tests every morning, or go on with something in an hour. Agents can add them too, when you ask."</p>
                    </div>
                })}
                {move || list.with(|l| l.as_ref().is_some_and(|l| !l.is_empty())).then(|| view! {
                    <div class="agent-pr-grid">
                        <For each=move || list.get().unwrap_or_default() key=|s| serde_json::to_string(s).unwrap_or_default() let:item>
                            {
                                let (words, next) = (words(&item.schedule, &here.get_value()), item.next_at);
                                let project = item.project_id.clone();
                                let place = move || projects.with(|list| {
                                    let name = list.iter().find(|p| p.id == project).map(|p| p.name.clone()).unwrap_or_default();
                                    match pc_of(pcs, list, &project) {
                                        Some(pc) => format!("{name} on {}", pc.name),
                                        None => name,
                                    }
                                });
                                let (id, paused) = (item.id.clone(), !item.schedule.enabled);
                                // One that ran at its only time is over, not paused.
                                let over = paused && matches!(item.schedule.when, When::Once { at } if at <= js_sys::Date::now());
                                let last = item.schedule.last_thread.clone().zip(item.schedule.last_at);
                                let item = StoredValue::new(item);
                                let edit = move |_| {
                                    let item = item.get_value();
                                    draft.set(Some(Draft { id: item.id, project_id: item.project_id, schedule: item.schedule, new: false, old: None }));
                                };
                                let pause = move |_| {
                                    let mut item = item.get_value();
                                    item.schedule.enabled = !item.schedule.enabled;
                                    act(Box::pin(async move { pcs.put_schedule(&item.id, &item.project_id, &item.schedule).await }));
                                };
                                view! {
                                    <article class="agent-page-card agent-auto-card" class:is-paused=paused aria-label=item.with_value(|i| i.schedule.title.clone())>
                                        <div class="agent-pr-head">
                                            <span class="agent-plan-pill">{words}</span>
                                            <span class="agent-pr-repo">{place}</span>
                                        </div>
                                        <h3>{item.with_value(|i| i.schedule.title.clone())}</h3>
                                        <p class="muted small pc-auto-prompt">{item.with_value(|i| i.schedule.prompt.clone())}</p>
                                        <p class="small pc-auto-times">
                                            <span>{match next {
                                                Some(at) => format!("Next: {}", moment(at)),
                                                None if over => "Done".into(),
                                                None if paused => "Paused".into(),
                                                None => "Starts when you say so".into(),
                                            }}</span>
                                            {last.map(|(thread, at)| view! {
                                                <button type="button" class="text-button" on:click=move |_| on_open.run(thread.clone())>{format!("Last: {}", moment(at))}</button>
                                            })}
                                        </p>
                                        <div class="agent-pr-actions">
                                            <button type="button" class="secondary-button" disabled=busy on:click=move |_| {
                                                let id = id.clone();
                                                act(Box::pin(async move {
                                                    let thread = pcs.start_schedule(&id).await?;
                                                    on_open.try_run(thread);
                                                    Ok(())
                                                }));
                                            }><Icon name="play"/>"Run now"</button>
                                            {(!over && next.is_some() | paused).then(|| view! {
                                                <button type="button" class="secondary-button" disabled=busy on:click=pause>{if paused { "Resume" } else { "Pause" }}</button>
                                            })}
                                            <button type="button" class="icon-button" aria-label="Edit" title="Edit" on:click=edit><Icon name="pencil"/></button>
                                            <button type="button" class="icon-button" aria-label="Delete" title="Delete" on:click=move |_| removing.set(Some(item.get_value()))><Icon name="trash"/></button>
                                        </div>
                                    </article>
                                }
                            }
                        </For>
                    </div>
                })}
                {move || (!none.get() && saved.with(|s| !s.is_empty())).then(|| view! {
                    <section class="agent-page-card" aria-label="Saved prompts">
                        <h2>"Saved prompts"</h2>
                        <p class="muted small">"You saved these before prompts could start by themselves. Make an automation of the ones you still want."</p>
                        <ul class="pc-auto-saved">
                            {saved.get().into_iter().map(|s| {
                                let (id, title) = (s.id.clone(), s.title.clone());
                                view! {
                                    <li>
                                        <span>{title}" "<small class="muted">{s.cadence.clone()}</small></span>
                                        <button type="button" class="text-button" on:click=move |_| {
                                            start();
                                            draft.update(|d| if let Some(d) = d {
                                                d.old = Some(s.id.clone());
                                                d.schedule.title = s.title.clone();
                                                d.schedule.prompt = s.prompt.clone();
                                                d.schedule.when = from_before(&s.cadence);
                                                if projects.with_untracked(|l| l.iter().any(|p| p.id == s.project_id)) {
                                                    d.project_id = s.project_id.clone();
                                                }
                                            });
                                        }>"Use"</button>
                                        <button type="button" class="icon-button" aria-label="Delete saved prompt" title="Delete" on:click=move |_| forget(&id)><Icon name="trash"/></button>
                                    </li>
                                }
                            }).collect_view()}
                        </ul>
                    </section>
                })}
            </div>
            {move || removing.get().map(|item| {
                let id = StoredValue::new(item.id);
                let title = StoredValue::new(item.schedule.title);
                view! {
                    <Dialog title="Delete automation" on_close=Callback::new(move |()| removing.set(None))>
                        <div class="agent-delete">
                            <p>"Delete "<strong>{title.get_value()}</strong>"? The threads it started stay."</p>
                            <div class="dialog-actions">
                                <button class="secondary-button" on:click=move |_| removing.set(None)>"Cancel"</button>
                                <button class="primary-button danger" on:click=move |_| {
                                    let id = id.get_value();
                                    removing.set(None);
                                    act(Box::pin(async move { pcs.remove_schedule(&id).await }));
                                }>"Delete automation"</button>
                            </div>
                        </div>
                    </Dialog>
                }
            })}
        </section>
    }
}

fn pair(value: &str, label: &str) -> (String, String) {
    (value.to_owned(), label.to_owned())
}

#[component]
fn Form(
    pcs: Pcs,
    projects: Signal<Vec<AgentProject>>,
    threads: Signal<Vec<AgentThread>>,
    draft: Draft,
    on_close: Callback<()>,
    on_done: Callback<()>,
) -> impl IntoView {
    let title = RwSignal::new(draft.schedule.title.clone());
    let prompt = RwSignal::new(draft.schedule.prompt.clone());
    let project = RwSignal::new(draft.project_id.clone());
    let settings = RwSignal::new(draft.schedule.settings.clone());
    let place = RwSignal::new(match (&draft.schedule.thread_id, draft.schedule.worktree) {
        (Some(id), _) => id.clone(),
        (None, true) => "worktree".into(),
        (None, false) => "new".into(),
    });
    // When.
    let kind = RwSignal::new(
        match draft.schedule.when {
            When::Never => "never",
            When::Once { .. } => "once",
            When::Every { .. } => "every",
            When::Daily { .. } => "daily",
        }
        .to_owned(),
    );
    let at = RwSignal::new(match draft.schedule.when {
        When::Once { at } => local_datetime(at),
        _ => local_datetime(js_sys::Date::now() + 3_600_000.0),
    });
    let (n, each) = match draft.schedule.when {
        When::Every { minutes } if minutes % 1440 == 0 => (minutes / 1440, "1440"),
        When::Every { minutes } if minutes % 60 == 0 => (minutes / 60, "60"),
        When::Every { minutes } => (minutes, "1"),
        _ => (6, "60"),
    };
    let count = RwSignal::new(n.to_string());
    let unit = RwSignal::new(each.to_owned());
    let (minute, on) = match &draft.schedule.when {
        When::Daily { minute, days } => (*minute, days.clone()),
        _ => (9 * 60, Vec::new()),
    };
    let time = RwSignal::new(clock(minute));
    let days = RwSignal::new(on);
    let zone = StoredValue::new(draft.schedule.zone.clone());
    let new = draft.new;
    let draft = StoredValue::new(draft);
    let error = RwSignal::new(String::new());
    let busy = RwSignal::new(false);

    let runner = Memo::new(move |_| projects.with(|list| pc_of(pcs, list, &project.get())));
    // What this PC can do of what was chosen.
    let chosen = Memo::new(move |_| {
        settings.with(|s| match runner.get() {
            Some(r) => usable(&r.info, s).unwrap_or_else(|| s.clone()),
            None => s.clone(),
        })
    });
    let choose = move |change: &dyn Fn(&mut Settings)| {
        let mut next = chosen.get_untracked();
        change(&mut next);
        settings.set(next);
    };
    let when = move || match kind.get().as_str() {
        "once" => {
            let at = parse_datetime_local(&at.get());
            at.is_finite().then_some(When::Once { at })
        }
        "every" => {
            let minutes = count.get().trim().parse::<u32>().ok()?;
            let minutes = minutes.checked_mul(unit.get().parse().ok()?)?;
            Some(When::Every { minutes })
        }
        "daily" => {
            let time = time.get();
            let (h, m) = time.split_once(':')?;
            let minute = h.parse::<u16>().ok()? * 60 + m.get(..2)?.parse::<u16>().ok()?;
            Some(When::Daily {
                minute,
                days: days.get(),
            })
        }
        _ => Some(When::Never),
    };
    let submit = move |e: web_sys::SubmitEvent| {
        e.prevent_default();
        let Some(when) = untrack(when) else {
            error.set("Choose when it starts.".into());
            return;
        };
        if matches!(when, When::Every { minutes } if minutes < MIN_MINUTES) {
            error.set(format!("It can start at most every {MIN_MINUTES} minutes."));
            return;
        }
        let chosen = chosen.get_untracked();
        if chosen.model.is_empty() {
            error.set("Choose a model.".into());
            return;
        }
        let place = place.get_untracked();
        let old = draft.get_value();
        let moved = old.schedule.when != when;
        let schedule = Schedule {
            title: title.get_untracked().trim().to_owned(),
            prompt: prompt.get_untracked().trim().to_owned(),
            settings: chosen,
            // A single time that passed was switched off; a new one is meant to happen.
            enabled: old.schedule.enabled || moved,
            when,
            worktree: place == "worktree",
            thread_id: (place != "worktree" && place != "new").then_some(place),
            ..old.schedule
        };
        if schedule.title.is_empty() || schedule.prompt.is_empty() {
            error.set("It needs a title and a prompt.".into());
            return;
        }
        busy.set(true);
        error.set(String::new());
        spawn_local(async move {
            let project = project.get_untracked();
            match pcs.put_schedule(&old.id, &project, &schedule).await {
                Ok(()) => {
                    on_done.try_run(());
                }
                Err(e) => {
                    error.try_set(e.message);
                    busy.try_set(false);
                }
            }
        });
    };
    let project_options = projects.with_untracked(|list| {
        let named = list.iter().map(|p| (p.id.clone(), p.name.clone()));
        named.collect::<Vec<_>>()
    });
    // Where it goes on must be in the same project.
    let places = Memo::new(move |_| {
        let project = project.get();
        let mut options = vec![
            pair("new", "In a new thread each time"),
            pair("worktree", "In a new thread with its own worktree"),
        ];
        threads.with(|list| {
            let own = list.iter().filter(|t| t.project_id == project);
            options.extend(
                own.take(30)
                    .map(|t| (t.id.clone(), format!("In \u{201c}{}\u{201d}", t.title))),
            );
        });
        if options
            .iter()
            .all(|(id, _)| place.with_untracked(|p| p != id))
        {
            place.set("new".into());
        }
        options
    });
    let models = picker_models(runner.into());

    view! {
        <form class="agent-page-card agent-auto-form pc-auto-form" on:submit=submit>
            <h2>{if new { "New automation" } else { "Edit automation" }}</h2>
            <div class="agent-auto-row">
                <label>"Title"
                    <input type="text" required maxlength="100" autofocus placeholder="Morning check"
                        prop:value=title on:input=move |e| title.set(event_target_value(&e))/>
                </label>
                <label>"Project"<Select options=project_options value=project aria_label="Project"/></label>
                <label>"Where"{move || view! { <Select options=places.get() value=place aria_label="Where"/> }}</label>
            </div>
            <label>"Prompt"
                <textarea rows="4" required maxlength="20000" placeholder="Run the tests. If some fail, find out why and fix them."
                    prop:value=prompt on:input=move |e| prompt.set(event_target_value(&e))/>
            </label>
            <div class="pc-auto-when">
                <label>"When"
                    <Select value=kind aria_label="When" options=vec![
                        pair("daily", "At a time of the day"), pair("every", "Again and again"),
                        pair("once", "Once"), pair("never", "Only when I start it"),
                    ]/>
                </label>
                {move || match kind.get().as_str() {
                    "once" => view! {
                        <label>"At"<input type="datetime-local" required prop:value=at on:input=move |e| at.set(event_target_value(&e))/></label>
                    }.into_any(),
                    "every" => view! {
                        <label>"Every"
                            <input type="number" min="1" max="999" required prop:value=count on:input=move |e| count.set(event_target_value(&e))/>
                        </label>
                        <label>"Unit"<Select value=unit aria_label="Unit" options=vec![pair("1", "minutes"), pair("60", "hours"), pair("1440", "days")]/></label>
                    }.into_any(),
                    "daily" => view! {
                        <label>"At"<input type="time" required prop:value=time on:input=move |e| time.set(event_target_value(&e))/></label>
                        <div class="pc-auto-days" role="group" aria-label="Days">
                            {DAYS.into_iter().zip(0u8..).map(|(name, day)| view! {
                                <button type="button" aria-pressed=move || days.with(|d| d.is_empty() || d.contains(&day)).to_string()
                                    on:click=move |_| days.update(|d| {
                                        // None chosen means all of them.
                                        if d.is_empty() { d.extend(0..7); }
                                        if d.contains(&day) { d.retain(|o| *o != day) } else { d.push(day) }
                                        d.sort_unstable();
                                        if d.len() == 7 { d.clear(); }
                                    })>{name}</button>
                            }).collect_view()}
                        </div>
                    }.into_any(),
                    _ => ().into_any(),
                }}
            </div>
            <div class="agent-composer-controls pc-auto-agent">
                {move || if models.with(Vec::is_empty) {
                    view! { <span class="agent-provider-state"><span class="agent-status-dot"/>"No agent ready on this PC"</span> }.into_any()
                } else {
                    view! {
                        <ModelPicker
                            models=models
                            value=Signal::derive(move || chosen.get().model)
                            on_change=Callback::new(move |id: String| choose(&|s| s.model = id.clone()))
                            effort=Signal::derive(move || chosen.get().effort.unwrap_or_default())
                            on_effort=Callback::new(move |v: String| choose(&|s| s.effort = Some(v.clone())))
                            disabled=busy
                        />
                    }.into_any()
                }}
                <PermissionMenu runner=runner value=Signal::derive(move || chosen.with(|s| s.permission))
                    on_change=Callback::new(move |p: Permission| choose(&|s| s.permission = p))/>
            </div>
            <p class="muted small">{move || {
                let mut hint = String::new();
                if kind.get() == "daily" {
                    hint = format!("Time zone: {}. ", zone.get_value().replace('_', " "));
                }
                hint + match chosen.with(|s| s.permission) {
                    Permission::Full => "It works without asking you anything. If the PC is off then, it starts when the PC is back.",
                    _ => "What needs your approval waits until you answer. If the PC is off then, it starts when the PC is back.",
                }
            }}</p>
            {move || { let e = error.get(); (!e.is_empty()).then(|| view! { <p class="error" role="alert">{e}</p> }) }}
            <div class="dialog-actions">
                <button type="button" class="secondary-button" on:click=move |_| on_close.run(())>"Cancel"</button>
                <button class="primary-button" disabled=busy>{move || if busy.get() { "Saving\u{2026}" } else { "Save" }}</button>
            </div>
        </form>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_told_in_words() {
        let of = |when: When| {
            let schedule = Schedule {
                when,
                zone: "Europe/Berlin".into(),
                ..Schedule::default()
            };
            words(&schedule, "Europe/Berlin")
        };
        let daily = |days: &[u8]| When::Daily {
            minute: 545,
            days: days.to_vec(),
        };
        assert_eq!(of(daily(&[])), "Every day at 09:05");
        assert_eq!(of(daily(&[4, 3, 2, 1, 0])), "Weekdays at 09:05");
        assert_eq!(of(daily(&[0, 6])), "Mon, Sun at 09:05");
        assert_eq!(of(When::Every { minutes: 90 }), "Every 90 minutes");
        assert_eq!(of(When::Every { minutes: 360 }), "Every 6 hours");
        assert_eq!(of(When::Every { minutes: 2880 }), "Every 2 days");
        let schedule = Schedule {
            when: daily(&[]),
            zone: "America/New_York".into(),
            ..Schedule::default()
        };
        assert_eq!(
            words(&schedule, "UTC"),
            "Every day at 09:05 (America/New York)"
        );
    }
}
