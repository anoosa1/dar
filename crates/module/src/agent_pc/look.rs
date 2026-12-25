//! What agents see of threads: how they are, what was said, and where something was said.

use dar_agent_protocol::{Reading, Wanted, head};

use super::marks::Marks;
use super::*;

const LISTED: u32 = 100;
const ITEMS: u32 = 100;
const ITEM_CHARS: u32 = 20_000;
/// The most one answer says.
const ANSWER_BYTES: usize = 100 * 1024;
const RUNS: usize = 10;
/// The most a search looks through.
const SEARCHED_BYTES: usize = 48 * 1024 * 1024;
const FOUND: u32 = 50;

pub(super) fn status(state: &ThreadState) -> &'static str {
    match state.status {
        ThreadStatus::Idle => state.outcome.map_or("idle", |o| o.id()),
        other => other.id(),
    }
}

/// Threads of the same runner, the last used first.
pub(super) fn threads(ctx: &ReducerContext, runner_id: &str) -> Vec<(AgentThread, ThreadState)> {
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

/// A thread as agents see it. The runner adds what only it knows.
pub(super) fn view(
    ctx: &ReducerContext,
    marks: &Marks,
    thread: &AgentThread,
    state: &ThreadState,
) -> Value {
    let project = ctx.db.agent_projects().id().find(thread.project_id.clone());
    let snoozed = marks.snoozed(&thread.id, now(ctx));
    let relation = match (&state.child_of, &state.side_of) {
        (Some(_), _) => Some("subagent"),
        (_, Some(_)) => Some("side_chat"),
        _ => None,
    };
    let above = state.child_of.as_deref();
    let above = above.or(state.side_of.as_ref().map(|s| s.thread_id.as_str()));
    json!({
        "threadId": thread.id,
        "projectId": thread.project_id,
        "project": project.map(|p| p.name),
        "title": thread.title,
        "status": status(state),
        "model": state.settings.model,
        "effort": state.settings.effort,
        "runtimeMode": state.settings.permission.id(),
        "interactionMode": if state.settings.plan { "plan" } else { "default" },
        "branch": state.workspace.branch,
        "worktreePath": state.workspace.path,
        "parentThreadId": above,
        "relationshipToParent": relation,
        "madeByThreadId": state.made_by,
        "links": state.links,
        "pinned": marks.pinned(&thread.id),
        "archived": marks.archived(&thread.id),
        "settled": marks.settled(&thread.id, thread.revision),
        "snoozed": snoozed.is_some(),
        "snoozedUntil": snoozed,
        "waitingForInput": state.status == ThreadStatus::Waiting,
        "queuedMessages": state.queue.len(),
        "createdAt": thread.created_at,
        "updatedAt": thread.modified_at,
    })
}

pub(super) fn list(ctx: &ReducerContext, runner_id: &str, own: &AgentThread, w: Wanted) -> Value {
    let marks = Marks::of(ctx, &own.owner_id);
    let project = match w.all_projects {
        true => None,
        false => Some(w.project_id.as_deref().unwrap_or(&own.project_id)),
    };
    let words = w.title_contains.to_lowercase();
    let at = now(ctx);
    let found: Vec<_> = threads(ctx, runner_id)
        .into_iter()
        .filter(|(t, s)| {
            project.is_none_or(|p| p == t.project_id)
                && (w.include_subagents || s.child_of.is_none())
                && (w.statuses.is_empty() || w.statuses.iter().any(|x| x == status(s)))
                && t.title.to_lowercase().contains(&words)
                && w.settled
                    .is_none_or(|x| x == marks.settled(&t.id, t.revision))
                && w.snoozed
                    .is_none_or(|x| x == marks.snoozed(&t.id, at).is_some())
        })
        .collect();
    let limit = if w.limit == 0 {
        40
    } else {
        w.limit.min(LISTED)
    };
    let next = w.cursor.saturating_add(limit);
    let items: Vec<Value> = found
        .iter()
        .skip(w.cursor as usize)
        .take(limit as usize)
        .map(|(t, s)| view(ctx, &marks, t, s))
        .collect();
    json!({
        "projectId": project,
        "currentThreadId": own.id,
        "threads": items,
        "nextCursor": ((next as usize) < found.len()).then_some(next),
        "total": found.len(),
    })
}

/// The text after some bytes, cut to a length, and where the rest starts.
fn part(text: &str, offset: usize, max: usize) -> (&str, Option<usize>) {
    let start = offset.min(text.len());
    let start = (start..=text.len())
        .find(|i| text.is_char_boundary(*i))
        .unwrap_or(text.len());
    let shown = head(&text[start..], max);
    let end = start + shown.len();
    (shown, (end < text.len()).then_some(end))
}

fn item(entry: &Entry, offset: usize, max: usize) -> Value {
    let words = entry.body.words();
    let (text, next) = part(&words, offset, max);
    let sender = match &entry.body {
        Body::User {
            origin: Some(Origin::Agent { thread_id, .. } | Origin::Result { thread_id, .. }),
            ..
        } => Some(thread_id),
        _ => None,
    };
    let by = match &entry.body {
        Body::User { origin: None, .. } => "user",
        Body::User { .. } => "system",
        _ => "agent",
    };
    json!({
        "position": entry.sequence, "itemId": entry.id, "runId": entry.turn_id,
        "type": entry.body.kind(), "status": entry.status, "createdBy": by,
        "senderThreadId": sender, "subagent": entry.parent.is_some(),
        "text": text, "textTruncated": next.is_some(), "nextTextOffset": next,
        "updatedAt": entry.modified_at,
    })
}

/// What is said, not how it came about.
fn spoken(entry: &Entry) -> bool {
    match entry.body {
        Body::User { .. } | Body::Plan { .. } => true,
        Body::Text { .. } => entry.parent.is_none(),
        _ => false,
    }
}

impl Open {
    pub(super) fn view(&self, ctx: &ReducerContext) -> Value {
        let marks = Marks::of(ctx, &self.row.owner_id);
        let mut view = view(ctx, &marks, &self.thread, &self.state);
        view["itemCount"] = json!(self.row.sequence);
        view["folder"] = json!(self.folder);
        view
    }

    /// Entries from the last to the first.
    fn backwards(&self, ctx: &ReducerContext, before: u32) -> impl Iterator<Item = Entry> {
        let mut rows: Vec<AgentEntry> = ctx
            .db
            .agent_entries()
            .by_thread_sequence()
            .filter((self.row.thread_id.as_str(), 0..before))
            .collect();
        rows.sort_by_key(|r| std::cmp::Reverse(r.sequence));
        rows.into_iter()
            .filter_map(|r| parse::<Entry>(&r.document).ok())
    }

    /// The last turns, the newest first, with the one that goes on.
    fn runs(&self, ctx: &ReducerContext) -> Vec<Value> {
        let mut runs: Vec<Value> = Vec::new();
        let mut started = std::collections::HashMap::new();
        for entry in self.backwards(ctx, u32::MAX) {
            match &entry.body {
                Body::Turn {
                    model, duration_ms, ..
                } if runs.len() < RUNS => {
                    let status = match entry.status {
                        EntryStatus::Completed => "completed",
                        EntryStatus::Cancelled => "cancelled",
                        _ => "failed",
                    };
                    runs.push(json!({
                        "runId": entry.turn_id, "status": status, "model": model,
                        "startedAt": entry.created_at - *duration_ms as f64,
                        "completedAt": entry.created_at,
                    }));
                }
                Body::Turn { .. } => break,
                Body::User { steered: false, .. } => {
                    started.entry(entry.id).or_insert(entry.created_at);
                }
                _ => {}
            }
        }
        if self.state.status.active() {
            // The first message that no ended turn answers.
            let answered = |id: &str| runs.iter().any(|r| r["runId"] == id);
            let open = started
                .iter()
                .filter(|(id, _)| !answered(id))
                .max_by(|a, b| a.1.total_cmp(b.1));
            if let Some((id, at)) = open {
                runs.insert(
                    0,
                    json!({
                        "runId": id, "status": status(&self.state),
                        "model": self.state.settings.model, "startedAt": at, "completedAt": null,
                    }),
                );
            }
        }
        runs
    }

    /// How the thread is, what it waits for, and the last thing its agent said.
    pub(super) fn how(&self, ctx: &ReducerContext) -> Value {
        let id = self.row.thread_id.as_str();
        let working = threads(ctx, &self.row.runner_id)
            .iter()
            .filter(|(_, s)| s.child_of.as_deref() == Some(id) && s.status.active())
            .count();
        let waiting: Vec<Entry> = ctx
            .db
            .agent_entries()
            .by_thread_sequence()
            .filter(id)
            .filter(|e| e.open)
            .filter_map(|e| parse::<Entry>(&e.document).ok())
            .filter(|e| e.status == EntryStatus::Waiting)
            .collect();
        let of = |kind: &str| -> Vec<&str> {
            let some = waiting.iter().filter(|e| e.body.kind() == kind);
            some.map(|e| e.id.as_str()).collect()
        };
        let mut how = self.view(ctx);
        how["recentRuns"] = json!(self.runs(ctx));
        how["pendingQuestionRequestIds"] = json!(of("question"));
        how["pendingApprovalRequestIds"] = json!(of("approval"));
        how["workingChildren"] = json!(working);
        how["held"] = json!(self.state.held);
        how["summary"] = match self.state.status.active() || self.state.outcome.is_none() {
            true => Value::Null,
            false => json!(self.ending(ctx)),
        };
        how
    }

    /// The last thing the agent said in the turn that ended, and what went wrong.
    pub(super) fn ending(&self, ctx: &ReducerContext) -> String {
        let mut turns = 0;
        let mut error = String::new();
        let mut last = String::new();
        for entry in self.backwards(ctx, u32::MAX) {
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
        match head(text.trim(), super::ask::SAID_BYTES) {
            "" => "It ended without an answer.".into(),
            text => text.into(),
        }
    }

    pub(super) fn read(&self, ctx: &ReducerContext, p: &Reading) -> Res<Value> {
        let max = if p.max_chars == 0 { 4000 } else { p.max_chars };
        let max = max.min(ITEM_CHARS) as usize;
        if let Some(id) = &p.item_id {
            let row = ctx.db.agent_entries().id().find(id.clone());
            let row = row.filter(|e| e.thread_id == self.row.thread_id);
            let entry: Entry = parse(&row.ok_or("notFound")?.document)?;
            let max = max.max(ITEM_CHARS as usize);
            return Ok(json!({
                "thread": self.how(ctx),
                "items": [item(&entry, p.text_offset as usize, max)],
                "nextPosition": null, "hasMore": false, "earlierPosition": null,
            }));
        }
        let limit = if p.limit == 0 { 40 } else { p.limit.min(ITEMS) } as usize;
        let end = self.row.sequence + 1;
        let before = p.before.unwrap_or(end).min(end);
        let fits = |e: &Entry| p.activity || spoken(e);
        let forward = p.after.is_some();
        let after = u32::try_from(p.after.unwrap_or(0).max(0)).unwrap_or(u32::MAX);
        let mut entries: Vec<Entry> = self
            .backwards(ctx, before)
            .take_while(|e| e.sequence > after)
            .filter(fits)
            .collect();
        if forward {
            entries.reverse();
        }
        let mut items = Vec::new();
        let mut bytes = 0;
        for entry in &entries {
            let shown = item(entry, 0, max);
            bytes += shown.to_string().len();
            if items.len() == limit || bytes > ANSWER_BYTES && !items.is_empty() {
                break;
            }
            items.push(shown);
        }
        let more = items.len() < entries.len();
        if !forward {
            items.reverse();
        }
        let position = |item: Option<&Value>| item.map(|i| i["position"].clone());
        // Forward the rest is newer, backwards it is older.
        let earlier = match forward {
            true => None,
            false => position(items.first()).filter(|_| more),
        };
        Ok(json!({
            "thread": self.how(ctx),
            "nextPosition": position(items.last()),
            "hasMore": forward && more,
            "earlierPosition": earlier,
            "items": items,
        }))
    }
}

/// Finds words in titles and in what was said, in the threads used last first.
pub(super) fn search(
    ctx: &ReducerContext,
    runner_id: &str,
    owner_id: &str,
    query: &str,
    project_id: Option<&str>,
    limit: u32,
) -> Res<Value> {
    let words = query.trim().to_lowercase();
    if words.is_empty() || words.len() > 200 {
        return fail("invalidInput");
    }
    let limit = if limit == 0 { 20 } else { limit.min(FOUND) } as usize;
    let marks = Marks::of(ctx, owner_id);
    // Entries are stored as JSON, where a few characters look different.
    let quoted = json!(words).to_string();
    let quoted = &quoted[1..quoted.len() - 1];
    let mut hits: Vec<Value> = Vec::new();
    let mut bytes = 0;
    let mut whole = true;
    for (thread, state) in threads(ctx, runner_id) {
        if project_id.is_some_and(|p| p != thread.project_id) {
            continue;
        }
        if hits.len() == limit || bytes > SEARCHED_BYTES {
            whole = false;
            break;
        }
        let mut found = Vec::new();
        let rows = ctx
            .db
            .agent_entries()
            .by_thread_sequence()
            .filter(thread.id.as_str());
        for row in rows {
            bytes += row.document.len();
            if !row.document.to_lowercase().contains(quoted) {
                continue;
            }
            let Some(entry) = parse::<Entry>(&row.document).ok().filter(spoken) else {
                continue;
            };
            let text = entry.body.words();
            if let Some(at) = text.to_lowercase().find(&words) {
                let (snippet, _) = part(&text, at.saturating_sub(120), 320);
                found.push(json!({
                    "position": entry.sequence, "itemId": entry.id, "type": entry.body.kind(),
                    "snippet": snippet, "updatedAt": entry.modified_at,
                }));
            }
        }
        if found.is_empty() && !thread.title.to_lowercase().contains(&words) {
            continue;
        }
        let matches = found.len();
        // The newest say best what a thread came to.
        found.drain(..matches.saturating_sub(3));
        let mut hit = view(ctx, &marks, &thread, &state);
        hit["matches"] = json!(found);
        hit["matchCount"] = json!(matches);
        hits.push(hit);
    }
    Ok(json!({ "threads": hits, "complete": whole }))
}
