//! Prompts that start by themselves. Pages and agents change the same ones.

use dar_agent_protocol::{MAX_SCHEDULES, Origin, Schedule, ScheduleItem};

use super::ask::{message, new_thread};
use super::*;

pub(super) fn item(row: &AgentSchedule) -> Res<ScheduleItem> {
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

pub(super) fn own_schedule(ctx: &ReducerContext, user_id: &str, id: &str) -> Res<AgentSchedule> {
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
    pub id: String,
    /// The time this run is for: another one means it already ran.
    pub due: Option<f64>,
    pub next_at: Option<f64>,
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
