//! Agent threads whose project is on a PC. The PC's runner does the work and reports entries
//! and states; this module orders them, decides what is sent next, and keeps the history.
//!
//! A message waits in one of two places. `queue` holds those for later turns. `sending` holds
//! those already in the conversation that the runner has not confirmed: they are sent again when
//! it reconnects, and the runner ignores the ones it knows.

mod app;
mod ask;
mod look;
mod marks;
mod schedule;

use dar_agent_protocol::{
    Asked, Body, Entry, EntryStatus, MAX_ATTACHMENTS, MAX_ENTRY_BYTES, MAX_MESSAGE_BYTES,
    MAX_QUEUE, Message, Organize, Origin, Outcome, PC_SOURCE, Permission, Provider, QueueChange,
    Queued, RunnerInfo, RunnerState, SendRequest, Session, Settings, SideOf, ThreadState,
    ThreadStatus, Workspace, is_id,
};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use spacetimedb::{ProcedureContext, ReducerContext, Table};

use crate::app_settings::app_enabled;
use crate::tables::*;
use crate::{Res, fail, now, row};

/// Titles that the first message replaces.
const NEW_TITLE: &str = "New thread";
pub const SIDE_TITLE: &str = "Side chat";
/// Told to the agent of a side chat after what was said in the main thread.
const SIDE_NOTE: &str = "[This is a side chat beside that conversation. Another agent may be \
    working in the same folder at the same time. Answer the user here, and change files only \
    when they ask for it.]";
const RUNNERS: usize = 16;
const PAGE: u32 = 100;
/// The most an agent is told about what it missed.
const MISSED_BYTES: usize = 120 * 1024;

fn parse<T: DeserializeOwned>(document: &str) -> Res<T> {
    serde_json::from_str(document).map_err(|_| "invalidInput".to_owned())
}

fn encode<T: serde::Serialize>(value: &T) -> String {
    crate::stringify(&row(value))
}

fn valid_id(id: &str) -> Res<()> {
    if is_id(id) {
        Ok(())
    } else {
        fail("invalidInput")
    }
}

/// A PC project's `sourceRef` is `<runner id>:<absolute path>`.
pub fn split_source(source_ref: &str) -> Option<(&str, &str)> {
    let (runner, path) = source_ref.split_once(':')?;
    (is_id(runner)
        && path.starts_with('/')
        && path.len() <= 2000
        && !path.chars().any(char::is_control)
        && !path.split('/').any(|part| part == ".." || part == "."))
    .then_some((runner, path))
}

/// Checks a new PC project: its runner must be the owner's.
pub fn check_source(ctx: &ReducerContext, user_id: &str, source_ref: &str) -> Res<()> {
    let Some((runner, _)) = split_source(source_ref) else {
        return fail("invalidInput");
    };
    own_runner(ctx, user_id, runner).map(|_| ())
}

fn own_runner(ctx: &ReducerContext, user_id: &str, id: &str) -> Res<AgentRunner> {
    ctx.db
        .agent_runners()
        .id()
        .find(id.to_owned())
        .filter(|r| r.owner_id == user_id)
        .ok_or_else(|| "notFound".to_owned())
}

/// The passwords with which a PC reaches repositories in Dar: one of them, or all.
fn repository_passwords(
    ctx: &ReducerContext,
    user_id: &str,
    folder_id: Option<&str>,
    runner_id: &str,
) -> Vec<AppPassword> {
    let mut found: Vec<AppPassword> = ctx.db.app_passwords().user_id().filter(user_id).collect();
    found.retain(|p| {
        !p.revoked
            && crate::scopes::repository_of(&p.scope).is_some_and(|(folder, runner)| {
                runner == runner_id && folder_id.is_none_or(|id| id == folder)
            })
    });
    found
}

fn runner_json(r: &AgentRunner) -> Value {
    json!({
        "id": r.id, "name": r.name, "online": false, "createdAt": r.created_at, "seenAt": r.seen_at,
        "info": serde_json::from_str::<Value>(&r.document).unwrap_or(json!({})),
    })
}

/// A PC thread with everything its operations need.
struct Open {
    thread: AgentThread,
    row: AgentPcThread,
    state: ThreadState,
    folder: String,
    /// Entries from this number on were removed.
    removed: Option<u32>,
}

/// Opens a thread; its state is created the first time, with the runner of its project.
fn open(ctx: &ReducerContext, thread: AgentThread) -> Res<Open> {
    let project = ctx
        .db
        .agent_projects()
        .id()
        .find(thread.project_id.clone())
        .filter(|p| p.source_type == PC_SOURCE)
        .ok_or("notFound")?;
    let (runner_id, folder) = split_source(&project.source_ref).ok_or("notFound")?;
    let row = match ctx
        .db
        .agent_pc_threads()
        .thread_id()
        .find(thread.id.clone())
    {
        Some(row) => row,
        None => ctx.db.agent_pc_threads().insert(AgentPcThread {
            thread_id: thread.id.clone(),
            owner_id: thread.owner_id.clone(),
            runner_id: runner_id.to_owned(),
            sequence: 0,
            document: encode(&ThreadState::default()),
        }),
    };
    let state = parse(&row.document)?;
    Ok(Open {
        folder: folder.to_owned(),
        thread,
        row,
        state,
        removed: None,
    })
}

fn own_thread(ctx: &ReducerContext, user_id: &str, id: &str) -> Res<Open> {
    let thread = ctx
        .db
        .agent_threads()
        .id()
        .find(id.to_owned())
        .filter(|t| t.owner_id == user_id)
        .ok_or("notFound")?;
    open(ctx, thread)
}

impl Open {
    fn save(&mut self, ctx: &ReducerContext) {
        self.row.document = encode(&self.state);
        ctx.db
            .agent_pc_threads()
            .thread_id()
            .update(self.row.clone());
    }

    /// Something happened that makes the thread unread and moves it up the list.
    fn touch(&mut self, ctx: &ReducerContext) {
        self.thread.revision += 1;
        self.thread.modified_at = now(ctx);
        ctx.db.agent_threads().id().update(self.thread.clone());
    }

    fn insert(&mut self, ctx: &ReducerContext, mut entry: Entry) -> Entry {
        self.row.sequence += 1;
        entry.sequence = self.row.sequence;
        ctx.db.agent_entries().insert(AgentEntry {
            id: entry.id.clone(),
            owner_id: self.row.owner_id.clone(),
            thread_id: self.row.thread_id.clone(),
            sequence: entry.sequence,
            open: entry.status.open(),
            document: encode(&entry),
        });
        entry
    }

    /// Puts a message in the conversation and on its way to the runner.
    fn say(&mut self, ctx: &ReducerContext, message: Queued, steered: bool) -> Entry {
        if self.row.sequence == 0 && [NEW_TITLE, SIDE_TITLE].contains(&self.thread.title.as_str()) {
            let words: Vec<&str> = message.content.split_whitespace().collect();
            let title: String = words.join(" ").chars().take(50).collect();
            if !title.is_empty() {
                self.thread.title = title;
            }
        }
        let at = now(ctx);
        let entry = self.insert(
            ctx,
            Entry {
                id: message.id.clone(),
                turn_id: message.id.clone(),
                parent: None,
                sequence: 0,
                status: EntryStatus::Completed,
                body: Body::User {
                    text: message.content.clone(),
                    attachments: message.attachments.clone(),
                    steered,
                    origin: message.origin.clone(),
                },
                created_at: at,
                modified_at: at,
            },
        );
        if !self.state.status.active() {
            self.state.status = ThreadStatus::Queued;
            self.state.outcome = None;
        }
        self.state.settings = message.settings.clone();
        if message.fresh {
            self.state.sessions.clear();
            self.state.context = Default::default();
            self.state.fresh_after = entry.sequence - 1;
        }
        if message.origin.is_none() {
            self.state.settles = false;
        }
        if let Some(Origin::Agent {
            thread_id,
            quiet: false,
            ..
        }) = &message.origin
        {
            self.state.asked.push(Asked {
                message_id: message.id.clone(),
                thread_id: thread_id.clone(),
            });
        }
        self.state.sending.push(message);
        self.touch(ctx);
        entry
    }

    /// Starts the next waiting message when the thread is free and nothing holds the queue.
    fn advance(&mut self, ctx: &ReducerContext) -> Option<Entry> {
        if self.state.status.active() || self.state.held || self.state.queue.is_empty() {
            return None;
        }
        let next = self.state.queue.remove(0);
        Some(self.say(ctx, next, false))
    }

    fn change_queue(&mut self, ctx: &ReducerContext, change: QueueChange) -> Res<Vec<Entry>> {
        let position = |queue: &[Queued], id: &str| queue.iter().position(|q| q.id == id);
        let queue = &mut self.state.queue;
        let mut entries = Vec::new();
        match change {
            QueueChange::Remove { id } => queue.retain(|q| q.id != id),
            QueueChange::Move { id, before } => {
                let from = position(queue, &id).ok_or("notFound")?;
                let item = queue.remove(from);
                let to = before.and_then(|b| position(queue, &b));
                queue.insert(to.unwrap_or(queue.len()), item);
            }
            QueueChange::Edit { id, content } => {
                let at = position(queue, &id).ok_or("notFound")?;
                queue[at].content = content;
                check_message(&queue[at])?;
            }
            QueueChange::SendNow { id } => {
                let from = position(queue, &id).ok_or("notFound")?;
                let mut item = queue.remove(from);
                let active = self.state.status.active();
                // What joins a turn cannot start a new conversation.
                item.fresh &= !active;
                entries.push(self.say(ctx, item, active));
            }
            QueueChange::Resume => {
                self.state.held = false;
                entries.extend(self.advance(ctx));
            }
        }
        if self.state.queue.is_empty() {
            self.state.held = false;
        }
        self.save(ctx);
        Ok(entries)
    }

    /// Nothing works on the open entries any more.
    fn close_entries(&mut self, ctx: &ReducerContext) -> Res<Vec<Entry>> {
        let rows: Vec<AgentEntry> = ctx
            .db
            .agent_entries()
            .by_thread_sequence()
            .filter(self.row.thread_id.as_str())
            .filter(|e| e.open)
            .collect();
        let mut closed = Vec::new();
        for r in rows {
            let mut entry: Entry = parse(&r.document)?;
            entry.status = EntryStatus::Cancelled;
            entry.modified_at = now(ctx);
            ctx.db.agent_entries().id().update(AgentEntry {
                open: false,
                document: encode(&entry),
                ..r
            });
            closed.push(entry);
        }
        Ok(closed)
    }

    /// Removes a message and everything after it. An agent that knows any of it starts a new
    /// conversation, which is told what was said before.
    fn cut(&mut self, ctx: &ReducerContext, message_id: &str) -> Res<()> {
        if self.state.status.active() {
            return fail("conflict");
        }
        let from = ctx
            .db
            .agent_entries()
            .id()
            .find(message_id.to_owned())
            .filter(|e| e.thread_id == self.row.thread_id)
            .filter(|e| {
                parse::<Entry>(&e.document).is_ok_and(|e| matches!(e.body, Body::User { .. }))
            })
            .ok_or("notFound")?
            .sequence;
        let gone: Vec<AgentEntry> = ctx
            .db
            .agent_entries()
            .by_thread_sequence()
            .filter((self.row.thread_id.as_str(), from..))
            .collect();
        for entry in gone {
            ctx.db.agent_entries().id().delete(entry.id);
        }
        self.row.sequence = from - 1;
        self.state.sessions.retain(|_, s| s.sequence < from);
        self.state.context = Default::default();
        self.removed = Some(from);
        Ok(())
    }

    /// The provider that works in this thread knows everything up to this entry.
    fn seen(&mut self, sequence: u32) {
        let provider = Provider::of(&self.state.settings.model).id();
        if let Some(session) = self.state.sessions.get_mut(provider) {
            session.sequence = session.sequence.max(sequence);
        }
    }

    /// What was said that the provider's session does not know, oldest first.
    fn missed(&self, ctx: &ReducerContext, session: Option<&Session>, before: u32) -> String {
        let fresh_after = self.state.fresh_after;
        let after = session.map_or(0, |s| s.sequence).max(fresh_after);
        let mut parts = Vec::new();
        if let Some(side) = &self.state.side_of
            && session.is_none()
            && fresh_after == 0
        {
            let end = side.sequence.saturating_add(1);
            parts.push(said(ctx, &side.thread_id, 0, end, MISSED_BYTES));
            parts.push(SIDE_NOTE.to_owned());
        }
        parts.push(said(ctx, &self.row.thread_id, after, before, MISSED_BYTES));
        for other in &self.state.merged {
            let Some(thread) = ctx.db.agent_threads().id().find(other.thread_id.clone()) else {
                continue;
            };
            let end = other.sequence.saturating_add(1);
            let share = MISSED_BYTES / self.state.merged.len();
            let words = said(ctx, &other.thread_id, 0, end, share);
            parts.push(format!(
                "[What was said in the thread \u{201c}{}\u{201d} ({}), which now belongs to this \
                 conversation:]\n\n{words}\n\n[End of that thread.]",
                thread.title, thread.id
            ));
        }
        parts.retain(|p| !p.is_empty());
        parts.join("\n\n")
    }

    /// Everything the runner has not confirmed, ready to be sent.
    fn deliveries(&self, ctx: &ReducerContext) -> Vec<Message> {
        self.state
            .sending
            .iter()
            .map(|m| {
                let session = self
                    .state
                    .sessions
                    .get(Provider::of(&m.settings.model).id())
                    .filter(|_| !m.fresh);
                let sequence = ctx
                    .db
                    .agent_entries()
                    .id()
                    .find(m.id.clone())
                    .map_or(self.row.sequence, |e| e.sequence);
                Message {
                    thread_id: self.row.thread_id.clone(),
                    id: m.id.clone(),
                    folder: self.folder.clone(),
                    content: match &m.origin {
                        Some(origin) => format!("{}\n\n{}", origin.heading(), m.content),
                        None => m.content.clone(),
                    },
                    settings: m.settings.clone(),
                    attachments: m.attachments.clone(),
                    workspace: self.state.workspace.clone(),
                    session: session.map(|s| s.id.clone()),
                    missed: self.missed(ctx, session, sequence),
                }
            })
            .collect()
    }

    /// What pages and the runtime hear after a change.
    fn result(&self, ctx: &ReducerContext, entries: Vec<Entry>) -> Value {
        json!({
            "threadId": self.row.thread_id,
            "ownerId": self.row.owner_id,
            "runnerId": self.row.runner_id,
            "projectId": self.thread.project_id,
            "folder": self.folder,
            "revision": self.thread.revision,
            "title": self.thread.title,
            "modifiedAt": self.thread.modified_at,
            "state": self.state,
            "entries": entries,
            "removed": self.removed,
            "deliver": self.deliveries(ctx),
        })
    }

    /// Whether another thread works in this one's worktree.
    fn shares_worktree(&self, ctx: &ReducerContext) -> bool {
        let path = self.state.workspace.path.as_deref();
        path.is_some()
            && ctx
                .db
                .agent_pc_threads()
                .runner_id()
                .filter(self.row.runner_id.as_str())
                .filter(|r| r.thread_id != self.row.thread_id)
                .filter_map(|r| parse::<ThreadState>(&r.document).ok())
                .any(|state| state.workspace.path.as_deref() == path)
    }
}

/// The messages of a thread between two entries, oldest first.
fn said(ctx: &ReducerContext, thread_id: &str, after: u32, before: u32, max: usize) -> String {
    let mut rows: Vec<AgentEntry> = ctx
        .db
        .agent_entries()
        .by_thread_sequence()
        .filter((thread_id, after + 1..before.max(after + 1)))
        .collect();
    rows.sort_by_key(|r| std::cmp::Reverse(r.sequence));
    let mut parts = Vec::new();
    let mut bytes = 0;
    for r in rows {
        let Ok(entry) = parse::<Entry>(&r.document) else {
            continue;
        };
        let line = match entry.body {
            Body::User { text, .. } => format!("User:\n{text}"),
            Body::Text { text } if entry.parent.is_none() => format!("Assistant:\n{text}"),
            Body::Plan { text } => format!("Assistant proposed this plan:\n{text}"),
            _ => continue,
        };
        bytes += line.len();
        if bytes > max {
            parts.push("[Earlier messages were left out.]".to_owned());
            break;
        }
        parts.push(line);
    }
    parts.reverse();
    parts.join("\n\n")
}

/// Pages load the document of an entry on its own, when they show it.
fn lighten(entry: &mut Entry) {
    if let Body::Page { html, .. } = &mut entry.body {
        html.clear();
    }
}

fn check_message(message: &Queued) -> Res<()> {
    valid_id(&message.id)?;
    if message.content.len() > MAX_MESSAGE_BYTES {
        return fail("operationTooLarge");
    }
    if message.content.trim().is_empty()
        || message.content.contains('\0')
        || !message.settings.valid()
        || message.attachments.len() > MAX_ATTACHMENTS
        || !message.attachments.iter().all(|a| a.valid())
    {
        return fail("invalidInput");
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AddRunner {
    id: String,
    name: String,
    digest: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LendRepository {
    id: String,
    runner_id: String,
    folder_id: String,
    digest: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LentRepository {
    id: String,
    runner_id: String,
    folder_id: String,
    arrived: bool,
}

#[derive(Deserialize)]
struct RenameRunner {
    id: String,
    name: String,
}

#[derive(Deserialize)]
struct Id {
    id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ThreadId {
    thread_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entries {
    thread_id: String,
    before: Option<u32>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Send {
    thread_id: String,
    #[serde(flatten)]
    request: SendRequest,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChangeQueue {
    thread_id: String,
    change: QueueChange,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Configure {
    thread_id: String,
    settings: Option<Settings>,
    workspace: Option<Workspace>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Waiting {
    thread_id: String,
    entry_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PutSchedule {
    id: String,
    project_id: String,
    schedule: dar_agent_protocol::Schedule,
    next_at: Option<f64>,
}

fn runner_name(name: &str) -> Res<String> {
    let name = name.trim();
    if name.is_empty() || name.len() > 100 || name.chars().any(char::is_control) {
        return fail("invalidInput");
    }
    Ok(name.to_owned())
}

/// What a signed-in page may do.
pub fn page_operation(
    ctx: &ReducerContext,
    user_id: &str,
    operation: &str,
    document: &str,
) -> Res<Value> {
    if !app_enabled(ctx, "agent") {
        return fail("notFound");
    }
    match operation {
        "runners" => {
            let mut list: Vec<AgentRunner> =
                ctx.db.agent_runners().owner_id().filter(user_id).collect();
            list.sort_by(|a, b| crate::locale_compare(&a.name, &b.name));
            Ok(json!({ "items": list.iter().map(runner_json).collect::<Vec<_>>() }))
        }
        "addRunner" => {
            let p: AddRunner = parse(document)?;
            valid_id(&p.id)?;
            let name = runner_name(&p.name)?;
            if p.digest.len() != 64 || !p.digest.bytes().all(|b| b.is_ascii_hexdigit()) {
                return fail("invalidInput");
            }
            let at = now(ctx);
            // The same PC connecting again keeps its projects.
            let created = match ctx.db.agent_runners().id().find(p.id.clone()) {
                Some(old) if old.owner_id != user_id => return fail("conflict"),
                Some(old) => ctx.db.agent_runners().id().update(AgentRunner {
                    name,
                    digest: p.digest,
                    ..old
                }),
                None => {
                    if ctx.db.agent_runners().owner_id().filter(user_id).count() >= RUNNERS {
                        return fail("quotaExceeded");
                    }
                    ctx.db.agent_runners().insert(AgentRunner {
                        id: p.id,
                        owner_id: user_id.into(),
                        name,
                        digest: p.digest,
                        document: encode(&RunnerInfo::default()),
                        created_at: at,
                        seen_at: at,
                    })
                }
            };
            Ok(runner_json(&created))
        }
        "renameRunner" => {
            let p: RenameRunner = parse(document)?;
            let old = own_runner(ctx, user_id, &p.id)?;
            let updated = ctx.db.agent_runners().id().update(AgentRunner {
                name: runner_name(&p.name)?,
                ..old
            });
            Ok(runner_json(&updated))
        }
        "removeRunner" => {
            // Its threads stay readable; adding the same PC again brings them back to life.
            let p: Id = parse(document)?;
            let old = own_runner(ctx, user_id, &p.id)?;
            let changed = interrupt(ctx, &old.id, &[], "This PC was removed from Dar.")?;
            for password in repository_passwords(ctx, user_id, None, &old.id) {
                crate::auth::revoke_app_password(ctx, password);
            }
            ctx.db.agent_runners().id().delete(old.id.clone());
            Ok(json!({ "id": old.id, "threads": changed }))
        }
        // A repository in Dar that a PC gets to clone and push. The password that worked before
        // is replaced only once the PC has the new one.
        "lendRepository" => {
            let p: LendRepository = parse(document)?;
            valid_id(&p.id)?;
            let runner = own_runner(ctx, user_id, &p.runner_id)?;
            let info: RunnerInfo = parse(&runner.document)?;
            if !info.repositories {
                return fail("invalidInput");
            }
            let folder = ctx.db.file_entries().id().find(p.folder_id.clone());
            let folder = folder.filter(|f| {
                crate::files::access(ctx, f, user_id, crate::files::Unlock::Nobody).is_some()
                    && ctx.db.file_repos().id().find(f.id.clone()).is_some()
            });
            let folder = folder.ok_or("notFound")?;
            let scope = crate::scopes::repository_scope(&folder.id, &runner.id);
            let label: String = format!("{} on {}", folder.name, runner.name);
            let label: String = label.chars().take(50).collect();
            crate::auth::insert_app_password(ctx, user_id, &p.id, &p.digest, &label, &scope)?;
            Ok(json!({ "name": folder.name }))
        }
        "lentRepository" => {
            let p: LentRepository = parse(document)?;
            let runner = own_runner(ctx, user_id, &p.runner_id)?;
            for password in repository_passwords(ctx, user_id, Some(&p.folder_id), &runner.id) {
                if (password.id == p.id) != p.arrived {
                    crate::auth::revoke_app_password(ctx, password);
                }
            }
            Ok(json!({}))
        }
        "open" => {
            let p: ThreadId = parse(document)?;
            let thread = own_thread(ctx, user_id, &p.thread_id)?;
            let mut result = thread.result(ctx, Vec::new());
            result["shared"] = json!(thread.shares_worktree(ctx));
            Ok(result)
        }
        "entries" => {
            let p: Entries = parse(document)?;
            let thread = own_thread(ctx, user_id, &p.thread_id)?;
            let end = p.before.unwrap_or(u32::MAX).min(thread.row.sequence + 1);
            let start = end.saturating_sub(PAGE).max(1);
            let items: Vec<Value> = ctx
                .db
                .agent_entries()
                .by_thread_sequence()
                .filter((thread.row.thread_id.as_str(), start..end))
                .map(|e| match parse::<Entry>(&e.document) {
                    Ok(mut entry) => {
                        lighten(&mut entry);
                        json!(entry)
                    }
                    Err(_) => Value::Null,
                })
                .collect();
            let mut result = thread.result(ctx, Vec::new());
            result["entries"] = json!(items);
            result["nextBefore"] = if start > 1 { json!(start) } else { Value::Null };
            result["deliver"] = json!([]);
            Ok(result)
        }
        // The document of a page that an agent showed.
        "shown" => {
            let p: Waiting = parse(document)?;
            let thread = own_thread(ctx, user_id, &p.thread_id)?;
            let row = ctx.db.agent_entries().id().find(p.entry_id);
            let row = row.filter(|e| e.thread_id == thread.row.thread_id);
            match parse::<Entry>(&row.ok_or("notFound")?.document)?.body {
                Body::Page { html, .. } => Ok(json!({ "html": html })),
                _ => fail("notFound"),
            }
        }
        "send" => {
            let p: Send = parse(document)?;
            check_message(&p.request.message)?;
            let mut thread = own_thread(ctx, user_id, &p.thread_id)?;
            own_runner(ctx, user_id, &thread.row.runner_id)?;
            let mut message = p.request.message;
            // Only Dar itself says who else wrote one.
            message.origin = None;
            // The same message again: the first answer was lost.
            if let Some(old) = ctx.db.agent_entries().id().find(message.id.clone()) {
                if old.thread_id != thread.row.thread_id {
                    return fail("conflict");
                }
                return Ok(thread.result(ctx, Vec::new()));
            }
            if thread.state.queue.iter().any(|q| q.id == message.id) {
                return Ok(thread.result(ctx, Vec::new()));
            }
            if let Some(old) = &p.request.replaces {
                thread.cut(ctx, old)?;
            }
            let active = thread.state.status.active();
            if active && p.request.queue {
                if thread.state.queue.len() >= MAX_QUEUE {
                    return fail("quotaExceeded");
                }
                thread.state.queue.push(message);
                thread.save(ctx);
                return Ok(thread.result(ctx, Vec::new()));
            }
            let entry = thread.say(ctx, message, active);
            thread.save(ctx);
            Ok(thread.result(ctx, vec![entry]))
        }
        "queue" => {
            let p: ChangeQueue = parse(document)?;
            let mut thread = own_thread(ctx, user_id, &p.thread_id)?;
            let entries = thread.change_queue(ctx, p.change)?;
            Ok(thread.result(ctx, entries))
        }
        "configure" => {
            let p: Configure = parse(document)?;
            let mut thread = own_thread(ctx, user_id, &p.thread_id)?;
            if let Some(settings) = p.settings {
                if !settings.valid() {
                    return fail("invalidInput");
                }
                thread.state.settings = settings;
            }
            if let Some(workspace) = p.workspace {
                // Where a thread works is settled by its first message.
                if thread.row.sequence > 0 {
                    return fail("conflict");
                }
                thread.state.workspace = Workspace {
                    worktree: workspace.worktree,
                    base: workspace.base.filter(|b| !b.is_empty() && b.len() <= 250),
                    path: None,
                    branch: None,
                };
            }
            thread.save(ctx);
            Ok(thread.result(ctx, Vec::new()))
        }
        "waiting" => {
            let p: Waiting = parse(document)?;
            let thread = own_thread(ctx, user_id, &p.thread_id)?;
            ctx.db
                .agent_entries()
                .id()
                .find(p.entry_id)
                .filter(|e| e.thread_id == thread.row.thread_id && e.open)
                .ok_or("conflict")?;
            Ok(thread.result(ctx, Vec::new()))
        }
        // Stops a thread whose PC is away: what was not delivered is withdrawn.
        "withdraw" => {
            let p: ThreadId = parse(document)?;
            let mut thread = own_thread(ctx, user_id, &p.thread_id)?;
            if !thread.state.status.active() {
                return Ok(thread.result(ctx, Vec::new()));
            }
            let entries = thread.close_entries(ctx)?;
            thread.state.sending.clear();
            thread.state.status = ThreadStatus::Idle;
            thread.state.outcome = Some(Outcome::Cancelled);
            thread.state.held = !thread.state.queue.is_empty();
            thread.touch(ctx);
            let also = thread.answer(ctx);
            let mut result = thread.result(ctx, entries);
            result["also"] = json!(also);
            Ok(result)
        }
        "schedules" => Ok(json!({ "items": schedule::schedules(ctx, user_id) })),
        "putSchedule" => {
            let p: PutSchedule = parse(document)?;
            let item = schedule::put(ctx, user_id, p.id, &p.project_id, p.schedule, p.next_at)?;
            Ok(json!(item))
        }
        "removeSchedule" => {
            let p: Id = parse(document)?;
            schedule::remove(ctx, user_id, &p.id)
        }
        "startSchedule" => schedule::start(ctx, Some(user_id), parse(document)?),
        _ => fail("invalidInput"),
    }
}

/// Ends the open threads of a runner that it does not work on any more.
fn interrupt(
    ctx: &ReducerContext,
    runner_id: &str,
    active: &[String],
    why: &str,
) -> Res<Vec<Value>> {
    let rows: Vec<AgentPcThread> = ctx
        .db
        .agent_pc_threads()
        .runner_id()
        .filter(runner_id)
        .collect();
    let mut changed = Vec::new();
    for r in rows {
        let Some(thread) = ctx.db.agent_threads().id().find(r.thread_id.clone()) else {
            continue;
        };
        let Ok(mut thread) = open(ctx, thread) else {
            continue;
        };
        let running = matches!(
            thread.state.status,
            ThreadStatus::Running | ThreadStatus::Waiting
        );
        if !running || active.contains(&thread.row.thread_id) {
            continue;
        }
        let at = now(ctx);
        let mut entries = thread.close_entries(ctx)?;
        let id = crate::unused_uuid(ctx);
        entries.push(thread.insert(
            ctx,
            Entry {
                id: id.clone(),
                turn_id: id,
                parent: None,
                sequence: 0,
                status: EntryStatus::Failed,
                body: Body::Notice { text: why.into() },
                created_at: at,
                modified_at: at,
            },
        ));
        thread.state.outcome = Some(Outcome::Interrupted);
        thread.state.status = if thread.state.sending.is_empty() {
            ThreadStatus::Idle
        } else {
            ThreadStatus::Queued
        };
        thread.state.held = !thread.state.queue.is_empty();
        thread.seen(thread.row.sequence);
        thread.touch(ctx);
        let also = thread.answer(ctx);
        let mut result = thread.result(ctx, entries);
        result["before"] = json!(ThreadStatus::Running);
        result["also"] = json!(also);
        changed.push(result);
    }
    Ok(changed)
}

#[derive(Deserialize)]
struct Digest {
    digest: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Hello {
    runner_id: String,
    info: RunnerInfo,
    active: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Info {
    runner_id: String,
    info: Option<RunnerInfo>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RunnerThread {
    runner_id: String,
    thread_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Accepted {
    runner_id: String,
    thread_id: String,
    message_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Report {
    runner_id: String,
    thread_id: String,
    #[serde(default)]
    entries: Vec<Entry>,
    state: Option<RunnerState>,
}

fn runner_thread(ctx: &ReducerContext, runner_id: &str, thread_id: &str) -> Res<Open> {
    let thread = ctx
        .db
        .agent_threads()
        .id()
        .find(thread_id.to_owned())
        .ok_or("notFound")?;
    let thread = open(ctx, thread)?;
    if thread.row.runner_id != runner_id {
        return fail("notFound");
    }
    Ok(thread)
}

/// What a connected runner reports. The runtime has checked its token with `connect`.
pub fn runner_operation(ctx: &ReducerContext, operation: &str, document: &str) -> Res<Value> {
    match operation {
        "connect" => {
            let p: Digest = parse(document)?;
            let runner = ctx
                .db
                .agent_runners()
                .digest()
                .find(p.digest)
                .ok_or("unauthenticated")?;
            let enabled = ctx
                .db
                .accounts()
                .id()
                .find(runner.owner_id.clone())
                .is_some_and(|a| a.enabled);
            if !enabled || !app_enabled(ctx, "agent") {
                return fail("forbidden");
            }
            Ok(json!({ "runnerId": runner.id, "ownerId": runner.owner_id }))
        }
        "hello" => {
            let p: Hello = parse(document)?;
            let runner = ctx
                .db
                .agent_runners()
                .id()
                .find(p.runner_id.clone())
                .ok_or("notFound")?;
            let updated = ctx.db.agent_runners().id().update(AgentRunner {
                document: encode(&p.info),
                seen_at: now(ctx),
                ..runner
            });
            let changed = interrupt(
                ctx,
                &p.runner_id,
                &p.active,
                "The agent stopped, because the PC or its runner restarted.",
            )?;
            // The user stopped these while the PC was away.
            let stop: Vec<&String> = p
                .active
                .iter()
                .filter(|id| {
                    runner_thread(ctx, &p.runner_id, id).is_ok_and(|t| {
                        t.state.status == ThreadStatus::Idle
                            && t.state.outcome == Some(Outcome::Cancelled)
                    })
                })
                .collect();
            let waiting: Vec<Message> = ctx
                .db
                .agent_pc_threads()
                .runner_id()
                .filter(p.runner_id.as_str())
                .filter_map(|r| ctx.db.agent_threads().id().find(r.thread_id))
                .filter_map(|t| open(ctx, t).ok())
                .flat_map(|t| t.deliveries(ctx))
                .collect();
            Ok(
                json!({ "runner": runner_json(&updated), "threads": changed, "deliver": waiting, "stop": stop }),
            )
        }
        "thread" => {
            let p: RunnerThread = parse(document)?;
            Ok(runner_thread(ctx, &p.runner_id, &p.thread_id)?.result(ctx, Vec::new()))
        }
        // Without new information: the runner disconnected.
        "info" => {
            let p: Info = parse(document)?;
            let runner = ctx
                .db
                .agent_runners()
                .id()
                .find(p.runner_id)
                .ok_or("notFound")?;
            let updated = ctx.db.agent_runners().id().update(AgentRunner {
                document: p.info.map_or(runner.document.clone(), |i| encode(&i)),
                seen_at: now(ctx),
                ..runner
            });
            Ok(runner_json(&updated))
        }
        "accepted" => {
            let p: Accepted = parse(document)?;
            let mut thread = runner_thread(ctx, &p.runner_id, &p.thread_id)?;
            let waited = thread.state.sending.len();
            thread.state.sending.retain(|m| m.id != p.message_id);
            if thread.state.sending.len() < waited {
                thread.state.merged.clear();
            }
            if let Some(entry) = ctx.db.agent_entries().id().find(p.message_id) {
                thread.seen(entry.sequence);
            }
            if thread.state.status == ThreadStatus::Queued && thread.state.sending.is_empty() {
                thread.state.status = ThreadStatus::Running;
            }
            thread.save(ctx);
            let mut result = thread.result(ctx, Vec::new());
            result["deliver"] = json!([]);
            Ok(result)
        }
        "report" => {
            let p: Report = parse(document)?;
            let mut thread = runner_thread(ctx, &p.runner_id, &p.thread_id)?;
            let mut stored = Vec::new();
            for mut entry in p.entries {
                valid_id(&entry.id)?;
                let size = row(&entry).to_string().len();
                if size > MAX_ENTRY_BYTES || matches!(entry.body, Body::User { .. }) {
                    return fail("invalidInput");
                }
                match ctx.db.agent_entries().id().find(entry.id.clone()) {
                    Some(old) if old.thread_id != thread.row.thread_id => {
                        return fail("conflict");
                    }
                    Some(old) => {
                        entry.sequence = old.sequence;
                        ctx.db.agent_entries().id().update(AgentEntry {
                            open: entry.status.open(),
                            document: encode(&entry),
                            ..old
                        });
                        stored.push(entry);
                    }
                    None => {
                        let entry = thread.insert(ctx, entry);
                        thread.seen(entry.sequence);
                        stored.push(entry);
                    }
                }
                if let Some(entry) = stored.last_mut() {
                    lighten(entry);
                }
            }
            let mut deliver = false;
            let mut also = Vec::new();
            let mut organized = false;
            let status = p.state.is_some().then_some(thread.state.status);
            if let Some(report) = p.state {
                let before = thread.state.status;
                if let Some(context) = report.context {
                    thread.state.context = context;
                }
                if let Some(workspace) = report.workspace {
                    thread.state.workspace = workspace;
                }
                for (provider, id) in report.sessions {
                    // An empty name: the conversation is gone from the PC, so the next message
                    // carries everything that was said.
                    if id.is_empty() {
                        thread.state.sessions.remove(&provider);
                        continue;
                    }
                    let sequence = thread.row.sequence;
                    match thread.state.sessions.get_mut(&provider) {
                        Some(session) if session.id == id => {}
                        // A new conversation started with everything said so far.
                        _ => {
                            let session = Session { id, sequence };
                            thread.state.sessions.insert(provider, session);
                        }
                    }
                }
                if report.status == ThreadStatus::Idle {
                    thread.state.outcome = report.outcome.or(thread.state.outcome);
                    thread.seen(thread.row.sequence);
                    if before.active() {
                        also = thread.answer(ctx);
                    }
                    if thread.state.sending.is_empty() {
                        thread.state.status = ThreadStatus::Idle;
                        thread.state.held = !thread.state.queue.is_empty()
                            && thread.state.outcome != Some(Outcome::Completed);
                        let next = thread.advance(ctx);
                        deliver = next.is_some();
                        stored.extend(next);
                    } else {
                        thread.state.status = ThreadStatus::Queued;
                    }
                    if before.active() {
                        thread.touch(ctx);
                    }
                    if thread.state.settles && thread.state.status == ThreadStatus::Idle {
                        thread.state.settles = false;
                        organized = thread.state.outcome == Some(Outcome::Completed)
                            && thread.organize(ctx, Organize::Settle, None).is_ok();
                    }
                } else {
                    thread.state.status = report.status;
                    if report.status == ThreadStatus::Waiting && before != ThreadStatus::Waiting {
                        thread.touch(ctx);
                    }
                }
            }
            thread.save(ctx);
            let mut result = thread.result(ctx, stored);
            result["before"] = json!(status);
            result["also"] = json!(also);
            result["organized"] = json!(organized);
            if !deliver {
                result["deliver"] = json!([]);
            }
            Ok(result)
        }
        "ask" => ask::ask(ctx, parse(document)?),
        "due" => Ok(schedule::due(ctx)),
        "startSchedule" => schedule::start(ctx, None, parse(document)?),
        _ => match operation.strip_prefix("app/") {
            Some(operation) => app::operation(ctx, operation, document),
            None => fail("invalidInput"),
        },
    }
}

/// What the thread list shows about a thread on a PC.
pub struct ListStatus {
    pub run_status: String,
    /// It waits for the user.
    pub waiting: bool,
    pub side_of: Option<String>,
    pub child_of: Option<String>,
    pub links: Vec<dar_agent_protocol::Link>,
}

pub fn list_status(ctx: &ReducerContext, thread_id: &str) -> Option<ListStatus> {
    let r = ctx
        .db
        .agent_pc_threads()
        .thread_id()
        .find(thread_id.to_owned())?;
    let state: ThreadState = serde_json::from_str(&r.document).ok()?;
    let status = match state.status {
        ThreadStatus::Idle => state.outcome.map(|o| o.id()).unwrap_or_default(),
        ThreadStatus::Waiting => "running",
        other => other.id(),
    };
    Some(ListStatus {
        run_status: status.to_owned(),
        waiting: state.status == ThreadStatus::Waiting,
        side_of: state.side_of.map(|s| s.thread_id),
        child_of: state.child_of,
        links: state.links,
    })
}

/// Makes a side chat: a thread in the same place that knows what was said in another up to now,
/// and asks before it changes anything.
pub fn side_chat(ctx: &ReducerContext, from: &str, to: &AgentThread) -> Res<()> {
    let source = ctx
        .db
        .agent_threads()
        .id()
        .find(from.to_owned())
        .ok_or("notFound")?;
    let source = open(ctx, source)?;
    let mut target = open(ctx, to.clone())?;
    target.state.settings = source.state.settings.clone();
    target.state.settings.permission = Permission::Supervised;
    target.state.settings.plan = false;
    // A thread without a worktree yet would make another one for itself.
    if source.state.workspace.path.is_some() {
        target.state.workspace = source.state.workspace.clone();
    }
    target.state.side_of = Some(SideOf {
        thread_id: from.to_owned(),
        sequence: source.row.sequence,
    });
    target.save(ctx);
    Ok(())
}

/// Copies a conversation up to an entry into a thread that works in the same place.
pub fn fork(ctx: &ReducerContext, from: &str, to: &AgentThread, sequence: u32) -> Res<()> {
    let source = ctx
        .db
        .agent_threads()
        .id()
        .find(from.to_owned())
        .ok_or("notFound")?;
    let source = open(ctx, source)?;
    let mut target = open(ctx, to.clone())?;
    target.state.settings = source.state.settings.clone();
    target.state.workspace = source.state.workspace.clone();
    let rows: Vec<AgentEntry> = ctx
        .db
        .agent_entries()
        .by_thread_sequence()
        .filter((from, ..=sequence))
        .collect();
    let mut ids = std::collections::HashMap::new();
    for r in rows {
        let mut entry: Entry = parse(&r.document)?;
        let id = crate::unused_uuid(ctx);
        ids.insert(std::mem::replace(&mut entry.id, id.clone()), id);
        entry.parent = entry.parent.and_then(|p| ids.get(&p).cloned());
        if entry.status.open() {
            entry.status = EntryStatus::Cancelled;
        }
        // The checkpoint belongs to the original thread.
        if let Body::Turn { changed, .. } = &mut entry.body {
            changed.checkpoint = false;
        }
        target.insert(ctx, entry);
    }
    target.save(ctx);
    Ok(())
}

/// Removes a thread's PC data, unless an agent works in it.
pub fn delete_thread(ctx: &ReducerContext, thread_id: &str) -> Res<()> {
    let Some(r) = ctx
        .db
        .agent_pc_threads()
        .thread_id()
        .find(thread_id.to_owned())
    else {
        return Ok(());
    };
    if parse::<ThreadState>(&r.document)?.status.active() {
        return fail("conflict");
    }
    for e in ctx
        .db
        .agent_entries()
        .by_thread_sequence()
        .filter(thread_id)
        .collect::<Vec<_>>()
    {
        ctx.db.agent_entries().id().delete(e.id);
    }
    ctx.db.agent_pc_threads().thread_id().delete(r.thread_id);
    Ok(())
}

pub fn delete_account(ctx: &ReducerContext, user_id: &str) {
    for r in ctx
        .db
        .agent_schedules()
        .owner_id()
        .filter(user_id)
        .collect::<Vec<_>>()
    {
        ctx.db.agent_schedules().id().delete(r.id);
    }
    for r in ctx
        .db
        .agent_entries()
        .owner_id()
        .filter(user_id)
        .collect::<Vec<_>>()
    {
        ctx.db.agent_entries().id().delete(r.id);
    }
    for r in ctx
        .db
        .agent_pc_threads()
        .owner_id()
        .filter(user_id)
        .collect::<Vec<_>>()
    {
        ctx.db.agent_pc_threads().thread_id().delete(r.thread_id);
    }
    for r in ctx
        .db
        .agent_runners()
        .owner_id()
        .filter(user_id)
        .collect::<Vec<_>>()
    {
        ctx.db.agent_runners().id().delete(r.id);
    }
}

pub fn snapshot(ctx: &ReducerContext) -> Value {
    json!({
        // Without the token's digest: a removed PC must not come back with an old backup.
        "runners": ctx.db.agent_runners().iter().map(|r| {
            let mut v = row(&r);
            v.as_object_mut().expect("row").remove("digest");
            v
        }).collect::<Vec<_>>(),
        "threads": ctx.db.agent_pc_threads().iter().map(|r| row(&r)).collect::<Vec<_>>(),
        "entries": ctx.db.agent_entries().iter().map(|r| row(&r)).collect::<Vec<_>>(),
        "schedules": ctx.db.agent_schedules().iter().map(|r| row(&r)).collect::<Vec<_>>(),
    })
}

/// Older backups have no PC data. A restored PC must be added again before it can connect.
pub fn restore(ctx: &ReducerContext, value: Option<&Value>) -> Res<()> {
    let Some(value) = value else { return Ok(()) };
    let rows = |name: &str| value[name].as_array().cloned().unwrap_or_default();
    let owner = |id: &str| ctx.db.accounts().id().find(id.to_owned()).is_some();
    for mut v in rows("runners") {
        v["digest"] = json!(format!("restored:{}", crate::text_of(v.get("id"))));
        let r: AgentRunner = serde_json::from_value(v).map_err(|_| "invalidInput".to_owned())?;
        valid_id(&r.id)?;
        runner_name(&r.name)?;
        parse::<RunnerInfo>(&r.document)?;
        if !owner(&r.owner_id) || !r.created_at.is_finite() || !r.seen_at.is_finite() {
            return fail("invalidInput");
        }
        ctx.db.agent_runners().insert(r);
    }
    for v in rows("threads") {
        let mut r: AgentPcThread =
            serde_json::from_value(v).map_err(|_| "invalidInput".to_owned())?;
        let parent = ctx.db.agent_threads().id().find(r.thread_id.clone());
        if parent.is_none_or(|t| t.owner_id != r.owner_id) {
            return fail("invalidInput");
        }
        // Nothing runs after a restore, and a message is not sent twice.
        let mut state: ThreadState = parse(&r.document)?;
        if state.status.active() {
            state.status = ThreadStatus::Idle;
            state.outcome = Some(Outcome::Interrupted);
        }
        state.sending.clear();
        state.asked.clear();
        state.settles = false;
        state.held = !state.queue.is_empty();
        r.document = encode(&state);
        ctx.db.agent_pc_threads().insert(r);
    }
    for v in rows("entries") {
        let mut r: AgentEntry = serde_json::from_value(v).map_err(|_| "invalidInput".to_owned())?;
        valid_id(&r.id)?;
        let mut entry: Entry = parse(&r.document)?;
        let parent = ctx
            .db
            .agent_pc_threads()
            .thread_id()
            .find(r.thread_id.clone());
        if parent.is_none_or(|t| t.owner_id != r.owner_id || r.sequence > t.sequence)
            || r.sequence == 0
            || entry.id != r.id
            || entry.sequence != r.sequence
        {
            return fail("invalidInput");
        }
        if entry.status.open() {
            entry.status = EntryStatus::Cancelled;
            r.document = encode(&entry);
            r.open = false;
        }
        ctx.db.agent_entries().insert(r);
    }
    for v in rows("schedules") {
        schedule::restore_schedule(ctx, v)?;
    }
    Ok(())
}

#[allow(non_snake_case)]
#[spacetimedb::procedure]
pub fn service_agent_pc(
    ctx: &mut ProcedureContext,
    sessionId: String,
    operation: String,
    document: String,
) -> String {
    crate::run_json(ctx, |tx| {
        crate::service(tx)?;
        let user = crate::from_session(tx, &sessionId)?;
        if tx
            .db
            .app_passwords()
            .session_id()
            .find(sessionId.clone())
            .is_some()
        {
            return fail("forbidden");
        }
        page_operation(tx, &user.id, &operation, &document)
    })
}

#[spacetimedb::procedure]
pub fn service_agent_runner(
    ctx: &mut ProcedureContext,
    operation: String,
    document: String,
) -> String {
    crate::run_json(ctx, |tx| {
        crate::service(tx)?;
        runner_operation(tx, &operation, &document)
    })
}
