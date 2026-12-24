//! What agents ask of Dar: other threads, and schedules. Pages use the same schedules.

use dar_agent_protocol::{Ask, MAX_SCHEDULES, Origin, Schedule, ScheduleItem, head};

use super::*;

/// How many threads may start each other, and how many of them may work at once.
const DEPTH: usize = 3;
const CHILDREN: usize = 8;
const LISTED: usize = 40;
const READ_BYTES: usize = 30 * 1024;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Asked {
    runner_id: String,
    thread_id: String,
    ask: Ask,
    /// When a new schedule starts first.
    #[serde(default)]
    next_at: Option<f64>,
}

fn message(id: String, content: String, settings: Settings, origin: Origin) -> Queued {
    Queued {
        id,
        content,
        settings,
        attachments: Vec::new(),
        origin: Some(origin),
    }
}

/// The model an agent named, or its own.
fn chosen(own: &Settings, model: String, effort: Option<String>) -> Settings {
    if model.is_empty() || model == own.model {
        Settings {
            effort: effort.or_else(|| own.effort.clone()),
            ..own.clone()
        }
    } else {
        Settings {
            model,
            effort,
            ..own.clone()
        }
    }
}

fn new_thread(
    ctx: &ReducerContext,
    id: String,
    owner_id: &str,
    project_id: &str,
    title: &str,
) -> Res<Open> {
    if ctx.db.agent_threads().id().find(id.clone()).is_some() {
        return fail("conflict");
    }
    if ctx.db.agent_threads().owner_id().filter(owner_id).count() >= crate::agent::THREADS {
        return fail("quotaExceeded");
    }
    let at = now(ctx);
    let title: String = title
        .chars()
        .filter(|c| !c.is_control())
        .take(100)
        .collect();
    let thread = ctx.db.agent_threads().insert(AgentThread {
        id,
        owner_id: owner_id.into(),
        project_id: project_id.into(),
        title: match title.trim() {
            "" => NEW_TITLE.into(),
            title => title.into(),
        },
        revision: 1,
        created_at: at,
        modified_at: at,
    });
    open(ctx, thread)
}

/// Threads of the same runner, the last used first.
fn threads(ctx: &ReducerContext, runner_id: &str) -> Vec<(AgentThread, ThreadState)> {
    let mut list: Vec<_> = ctx
        .db
        .agent_pc_threads()
        .runner_id()
        .filter(runner_id)
        .filter_map(|r| {
            let thread = ctx.db.agent_threads().id().find(r.thread_id)?;
            Some((thread, parse::<ThreadState>(&r.document).ok()?))
        })
        .collect();
    list.sort_by(|a, b| b.0.modified_at.total_cmp(&a.0.modified_at));
    list
}

fn parent(ctx: &ReducerContext, thread_id: &str) -> Option<String> {
    let r = ctx
        .db
        .agent_pc_threads()
        .thread_id()
        .find(thread_id.to_owned())?;
    parse::<ThreadState>(&r.document).ok()?.child_of
}

/// Threads above this one, nearest first.
fn above(ctx: &ReducerContext, thread_id: &str) -> Vec<String> {
    let mut chain = Vec::new();
    let mut next = parent(ctx, thread_id);
    while let Some(id) = next.filter(|_| chain.len() < DEPTH + 1) {
        next = parent(ctx, &id);
        chain.push(id);
    }
    chain
}

fn status(state: &ThreadState) -> &'static str {
    match state.status {
        ThreadStatus::Idle => state.outcome.map_or("idle", |o| o.id()),
        other => other.id(),
    }
}

/// Answers an agent. `changes` are threads that became different, `stop` those to be ended.
pub(super) fn ask(ctx: &ReducerContext, p: Asked) -> Res<Value> {
    let mut caller = runner_thread(ctx, &p.runner_id, &p.thread_id)?;
    let own = caller.state.settings.clone();
    let from = |caller: &Open| Origin::Agent {
        thread_id: caller.row.thread_id.clone(),
        title: caller.thread.title.clone(),
    };
    let mut changes = Vec::new();
    let mut stop = Vec::new();
    let result = match p.ask {
        Ask::Start {
            thread_id,
            message_id,
            title,
            content,
            model,
            effort,
            plan,
            worktree,
        } => {
            valid_id(&thread_id)?;
            if above(ctx, &p.thread_id).len() >= DEPTH {
                return fail("quotaExceeded");
            }
            let working = threads(ctx, &p.runner_id)
                .iter()
                .filter(|(_, s)| s.child_of.as_deref() == Some(&p.thread_id) && s.status.active())
                .count();
            if working >= CHILDREN {
                return fail("quotaExceeded");
            }
            let settings = Settings {
                permission: own.permission,
                plan: own.plan || plan,
                ..chosen(&own, model, effort)
            };
            let first = message(message_id, content, settings, from(&caller));
            check_message(&first)?;
            let title = title.unwrap_or_else(|| {
                let words: Vec<&str> = first.content.split_whitespace().collect();
                words.join(" ").chars().take(50).collect()
            });
            let (owner, project) = (&caller.thread.owner_id, &caller.thread.project_id);
            let mut child = new_thread(ctx, thread_id, owner, project, &title)?;
            child.state.child_of = Some(p.thread_id.clone());
            child.state.workspace = if worktree {
                Workspace {
                    worktree: true,
                    base: caller.state.workspace.branch.clone(),
                    ..Workspace::default()
                }
            } else {
                caller.state.workspace.clone()
            };
            let entry = child.say(ctx, first, false);
            child.save(ctx);
            changes.push(child.result(ctx, vec![entry]));
            json!({ "threadId": child.row.thread_id, "title": child.thread.title })
        }
        Ask::Send {
            thread_id,
            message_id,
            content,
        } => {
            if thread_id == p.thread_id {
                return fail("invalidInput");
            }
            let mut target = runner_thread(ctx, &p.runner_id, &thread_id)?;
            // It would act for a thread that may do less.
            if target.state.settings.permission > own.permission
                || own.plan && !target.state.settings.plan
            {
                return fail("forbidden");
            }
            let settings = target.state.settings.clone();
            let message = message(message_id, content, settings, from(&caller));
            check_message(&message)?;
            let active = target.state.status.active();
            let entry = target.say(ctx, message, active);
            target.save(ctx);
            changes.push(target.result(ctx, vec![entry]));
            json!({ "joined": active, "title": target.thread.title })
        }
        Ask::News {
            message_id,
            content,
            origin,
        } => {
            let message = message(message_id, content, own, origin);
            check_message(&message)?;
            changes.push(caller.hear(ctx, message));
            json!({})
        }
        Ask::Threads {} => {
            let items: Vec<Value> = threads(ctx, &p.runner_id)
                .into_iter()
                .take(LISTED)
                .map(|(t, s)| {
                    let project = ctx.db.agent_projects().id().find(t.project_id);
                    json!({
                        "id": t.id, "title": t.title, "status": status(&s), "model": s.settings.model,
                        "project": project.map(|p| p.name), "startedBy": s.child_of,
                        "branch": s.workspace.branch, "modifiedAt": t.modified_at,
                    })
                })
                .collect();
            json!({ "items": items })
        }
        Ask::Read { thread_id } => {
            let thread = runner_thread(ctx, &p.runner_id, &thread_id)?;
            json!({
                "title": thread.thread.title, "status": status(&thread.state),
                "messages": said(ctx, &thread_id, 0, u32::MAX, READ_BYTES),
            })
        }
        Ask::Stop { thread_id } => {
            let thread = runner_thread(ctx, &p.runner_id, &thread_id)?;
            if !above(ctx, &thread_id).contains(&p.thread_id) {
                return fail("forbidden");
            }
            if thread.state.status.active() {
                stop.push(thread_id);
            }
            json!({ "status": status(&thread.state) })
        }
        Ask::Rename { title } => {
            let title: String = title
                .trim()
                .chars()
                .filter(|c| !c.is_control())
                .take(100)
                .collect();
            if title.is_empty() {
                return fail("invalidInput");
            }
            caller.thread.title = title;
            caller.touch(ctx);
            changes.push(caller.result(ctx, Vec::new()));
            json!({})
        }
        Ask::Schedules {} => {
            let project = caller.thread.project_id.as_str();
            let items: Vec<ScheduleItem> = ctx
                .db
                .agent_schedules()
                .owner_id()
                .filter(caller.thread.owner_id.as_str())
                .filter(|s| s.project_id == project)
                .filter_map(|s| item(&s).ok())
                .collect();
            json!({ "items": items })
        }
        Ask::AddSchedule { id, mut schedule } => {
            let Settings { model, effort, .. } = schedule.settings.clone();
            schedule.settings = Settings {
                permission: own.permission,
                plan: own.plan,
                ..chosen(&own, model, effort)
            };
            if schedule
                .thread_id
                .as_ref()
                .is_some_and(|t| *t != p.thread_id)
            {
                return fail("forbidden");
            }
            let owner = caller.thread.owner_id.clone();
            let project = caller.thread.project_id.clone();
            json!(put(ctx, &owner, id, &project, schedule, p.next_at)?)
        }
        Ask::RemoveSchedule { id } => {
            let row = own_schedule(ctx, &caller.thread.owner_id, &id)?;
            if row.project_id != caller.thread.project_id {
                return fail("notFound");
            }
            ctx.db.agent_schedules().id().delete(id);
            json!({})
        }
    };
    Ok(json!({ "result": result, "changes": changes, "stop": stop }))
}

impl Open {
    /// Takes a message that nobody waits to see answered: it joins the turn or starts one, but
    /// after a stop it waits for the user.
    fn hear(&mut self, ctx: &ReducerContext, message: Queued) -> Value {
        let active = self.state.status.active();
        let stopped = !active && self.state.outcome == Some(Outcome::Cancelled);
        let entries = if stopped || self.state.held {
            if self.state.queue.len() < MAX_QUEUE {
                self.state.queue.push(message);
            }
            self.state.held = true;
            Vec::new()
        } else {
            vec![self.say(ctx, message, active)]
        };
        self.save(ctx);
        self.result(ctx, entries)
    }

    /// The turn ended. Agents that asked for it hear how; answers what became of their threads.
    pub(super) fn answer(&mut self, ctx: &ReducerContext) -> Vec<Value> {
        let sending = &self.state.sending;
        let (later, done): (Vec<_>, Vec<_>) = std::mem::take(&mut self.state.asked)
            .into_iter()
            .partition(|a| sending.iter().any(|m| m.id == a.message_id));
        self.state.asked = later;
        self.save(ctx);
        let mut askers: Vec<String> = done.into_iter().map(|a| a.thread_id).collect();
        askers.sort();
        askers.dedup();
        if askers.is_empty() {
            return Vec::new();
        }
        let content = self.ending(ctx);
        askers
            .iter()
            .filter_map(|id| {
                let mut asker = runner_thread(ctx, &self.row.runner_id, id).ok()?;
                let origin = Origin::Result {
                    thread_id: self.row.thread_id.clone(),
                    title: self.thread.title.clone(),
                };
                let settings = asker.state.settings.clone();
                let id = crate::unused_uuid(ctx);
                Some(asker.hear(ctx, message(id, content.clone(), settings, origin)))
            })
            .collect()
    }

    /// The last thing the agent said in the turn that ended, and what went wrong.
    fn ending(&self, ctx: &ReducerContext) -> String {
        let mut rows: Vec<AgentEntry> = ctx
            .db
            .agent_entries()
            .by_thread_sequence()
            .filter((self.row.thread_id.as_str(), ..=self.row.sequence))
            .collect();
        rows.sort_by_key(|r| std::cmp::Reverse(r.sequence));
        let mut turns = 0;
        let mut error = String::new();
        let mut last = String::new();
        for r in rows {
            let Ok(entry) = parse::<Entry>(&r.document) else {
                continue;
            };
            match entry.body {
                Body::Turn { error: e, .. } => {
                    turns += 1;
                    if turns == 2 {
                        break;
                    }
                    error = e;
                }
                Body::Text { text } | Body::Plan { text } if entry.parent.is_none() => {
                    last = text;
                    break;
                }
                _ => {}
            }
        }
        let how = match self.state.outcome {
            Some(Outcome::Completed) => String::new(),
            Some(Outcome::Cancelled) => "It was stopped.".into(),
            Some(Outcome::Interrupted) => "It was interrupted, because the PC restarted.".into(),
            _ => format!("It failed. {error}"),
        };
        let text = format!("{}\n\n{last}", how.trim());
        match head(text.trim(), READ_BYTES) {
            "" => "It ended without an answer.".into(),
            text => text.into(),
        }
    }
}

fn item(row: &AgentSchedule) -> Res<ScheduleItem> {
    Ok(ScheduleItem {
        id: row.id.clone(),
        project_id: row.project_id.clone(),
        next_at: (row.next_at > 0.0).then_some(row.next_at),
        schedule: parse(&row.document)?,
    })
}

pub(super) fn schedules(ctx: &ReducerContext, user_id: &str) -> Vec<ScheduleItem> {
    let mut list: Vec<AgentSchedule> = ctx
        .db
        .agent_schedules()
        .owner_id()
        .filter(user_id)
        .collect();
    list.sort_by(|a, b| a.created_at.total_cmp(&b.created_at));
    list.iter().filter_map(|s| item(s).ok()).collect()
}

fn own_schedule(ctx: &ReducerContext, user_id: &str, id: &str) -> Res<AgentSchedule> {
    ctx.db
        .agent_schedules()
        .id()
        .find(id.to_owned())
        .filter(|s| s.owner_id == user_id)
        .ok_or_else(|| "notFound".to_owned())
}

/// Adds or changes a schedule. The runtime knows time zones, so it says when it starts next.
pub(super) fn put(
    ctx: &ReducerContext,
    user_id: &str,
    id: String,
    project_id: &str,
    mut schedule: Schedule,
    next_at: Option<f64>,
) -> Res<ScheduleItem> {
    valid_id(&id)?;
    let next_at = next_at.unwrap_or(0.0);
    if !schedule.valid() || !next_at.is_finite() || next_at < 0.0 {
        return fail("invalidInput");
    }
    ctx.db
        .agent_projects()
        .id()
        .find(project_id.to_owned())
        .filter(|p| p.owner_id == user_id && p.source_type == PC_SOURCE)
        .ok_or("notFound")?;
    if let Some(thread) = &schedule.thread_id
        && own_thread(ctx, user_id, thread)?.thread.project_id != project_id
    {
        return fail("invalidInput");
    }
    let at = now(ctx);
    let old = ctx.db.agent_schedules().id().find(id.clone());
    if let Some(old) = &old {
        if old.owner_id != user_id {
            return fail("conflict");
        }
        let known: Schedule = parse(&old.document)?;
        schedule.last_at = known.last_at;
        schedule.last_thread = known.last_thread;
    } else {
        schedule.last_at = None;
        schedule.last_thread = None;
        let count = ctx.db.agent_schedules().owner_id().filter(user_id).count();
        if count >= MAX_SCHEDULES {
            return fail("quotaExceeded");
        }
    }
    let row = AgentSchedule {
        id,
        owner_id: user_id.into(),
        project_id: project_id.into(),
        document: encode(&schedule),
        next_at: if schedule.enabled { next_at } else { 0.0 },
        created_at: old.as_ref().map_or(at, |o| o.created_at),
        modified_at: at,
    };
    let result = item(&row)?;
    match old {
        Some(_) => ctx.db.agent_schedules().id().update(row),
        None => ctx.db.agent_schedules().insert(row),
    };
    Ok(result)
}

pub(super) fn remove(ctx: &ReducerContext, user_id: &str, id: &str) -> Res<Value> {
    let row = own_schedule(ctx, user_id, id)?;
    ctx.db.agent_schedules().id().delete(row.id.clone());
    Ok(json!({ "id": row.id }))
}

/// Schedules whose time has come.
pub(super) fn due(ctx: &ReducerContext) -> Value {
    let at = now(ctx);
    let items: Vec<ScheduleItem> = ctx
        .db
        .agent_schedules()
        .iter()
        .filter(|s| s.next_at > 0.0 && s.next_at <= at)
        .filter_map(|s| item(&s).ok())
        .collect();
    json!({ "items": items })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Started {
    id: String,
    /// The time this run is for: another one means it already ran.
    due: Option<f64>,
    next_at: Option<f64>,
}

/// Starts a schedule: at its time, or now because the user wants it.
pub(super) fn start(ctx: &ReducerContext, user_id: Option<&str>, p: Started) -> Res<Value> {
    let mut row = ctx
        .db
        .agent_schedules()
        .id()
        .find(p.id)
        .filter(|s| user_id.is_none_or(|u| u == s.owner_id))
        .ok_or("notFound")?;
    let mut schedule: Schedule = parse(&row.document)?;
    if let Some(due) = p.due {
        if row.next_at != due {
            return Ok(Value::Null);
        }
        row.next_at = p.next_at.unwrap_or(0.0);
        if matches!(schedule.when, dar_agent_protocol::When::Once { .. }) {
            schedule.enabled = false;
        }
    }
    let enabled = ctx
        .db
        .accounts()
        .id()
        .find(row.owner_id.clone())
        .is_some_and(|a| a.enabled);
    // The PC was away for longer: one run is enough when it comes back.
    let waits = p.due.is_some()
        && schedule
            .last_thread
            .as_ref()
            .and_then(|id| own_thread(ctx, &row.owner_id, id).ok())
            .is_some_and(|t| t.state.status == ThreadStatus::Queued);
    let result = if enabled && app_enabled(ctx, "agent") && !waits {
        run(ctx, &row, &mut schedule)
    } else {
        Ok(Value::Null)
    };
    // Also when it cannot run: it must not be tried again at once, and not at all without its
    // thread.
    if result.as_ref().is_err_and(|e| e == "notFound") {
        schedule.enabled = false;
        row.next_at = 0.0;
    }
    row.document = encode(&schedule);
    ctx.db.agent_schedules().id().update(row);
    match result {
        Err(_) if p.due.is_some() => Ok(Value::Null),
        other => other,
    }
}

fn run(ctx: &ReducerContext, row: &AgentSchedule, schedule: &mut Schedule) -> Res<Value> {
    let mut thread = match &schedule.thread_id {
        Some(id) => own_thread(ctx, &row.owner_id, id)?,
        None => {
            let id = crate::unused_uuid(ctx);
            let project = ctx.db.agent_projects().id().find(row.project_id.clone());
            project.ok_or("notFound")?;
            let mut thread = new_thread(ctx, id, &row.owner_id, &row.project_id, &schedule.title)?;
            thread.state.workspace.worktree = schedule.worktree;
            thread
        }
    };
    let origin = Origin::Schedule {
        id: row.id.clone(),
        title: schedule.title.clone(),
    };
    let message = message(
        crate::unused_uuid(ctx),
        schedule.prompt.clone(),
        schedule.settings.clone(),
        origin,
    );
    schedule.last_at = Some(now(ctx));
    schedule.last_thread = Some(thread.row.thread_id.clone());
    let entries = if thread.state.status.active() {
        if thread.state.queue.len() >= MAX_QUEUE {
            return fail("quotaExceeded");
        }
        thread.state.queue.push(message);
        Vec::new()
    } else {
        vec![thread.say(ctx, message, false)]
    };
    thread.save(ctx);
    Ok(thread.result(ctx, entries))
}

pub(super) fn restore_schedule(ctx: &ReducerContext, value: Value) -> Res<()> {
    let row: AgentSchedule = serde_json::from_value(value).map_err(|_| "invalidInput")?;
    valid_id(&row.id)?;
    let schedule: Schedule = parse(&row.document)?;
    let project = ctx.db.agent_projects().id().find(row.project_id.clone());
    if !schedule.valid()
        || project.is_none_or(|p| p.owner_id != row.owner_id)
        || ![row.next_at, row.created_at, row.modified_at]
            .iter()
            .all(|n| n.is_finite())
    {
        return fail("invalidInput");
    }
    ctx.db.agent_schedules().insert(row);
    Ok(())
}
