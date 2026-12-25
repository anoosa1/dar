//! What agents ask of Dar: about threads, projects and schedules on their own PC.
//!
//! An agent never gets more access through another thread than its own thread has: what makes
//! another agent act needs a thread that may do as much.

use dar_agent_protocol::{Ask, How, Link, LinkKind, MAX_LINKS, NewThread, ScheduleItem, Spot};

use super::look::{list, search, status, threads};
use super::schedule::{Started, item, own_schedule, put, start};
use super::*;
use crate::agent::agent_operation;

/// How many threads may start each other, and how many of them may work at once.
const DEPTH: usize = 3;
const CHILDREN: usize = 8;
const MADE: usize = 20;
/// How many conversations wait to be told to one agent.
const MERGED: usize = 5;
pub(super) const SAID_BYTES: usize = 30 * 1024;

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

pub(super) fn message(id: String, content: String, settings: Settings, origin: Origin) -> Queued {
    Queued {
        id,
        content,
        settings,
        attachments: Vec::new(),
        origin: Some(origin),
        fresh: false,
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

fn plain_title(title: &str) -> Option<String> {
    let title = title.trim().chars().filter(|c| !c.is_control());
    let title: String = title.take(100).collect();
    (!title.is_empty()).then_some(title)
}

pub(super) fn new_thread(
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
    let thread = ctx.db.agent_threads().insert(AgentThread {
        id,
        owner_id: owner_id.into(),
        project_id: project_id.into(),
        title: plain_title(title).unwrap_or_else(|| NEW_TITLE.into()),
        revision: 1,
        created_at: at,
        modified_at: at,
    });
    open(ctx, thread)
}

/// Threads above this one, nearest first: those whose agents led to it.
fn above(ctx: &ReducerContext, thread_id: &str, made: bool) -> Vec<String> {
    let parent = |thread_id: &str| {
        let r = ctx
            .db
            .agent_pc_threads()
            .thread_id()
            .find(thread_id.to_owned())?;
        let state = parse::<ThreadState>(&r.document).ok()?;
        state.child_of.or(state.made_by.filter(|_| made))
    };
    let mut chain = Vec::new();
    let mut next = parent(thread_id);
    while let Some(id) = next.filter(|_| chain.len() < DEPTH + 1) {
        next = parent(&id);
        chain.push(id);
    }
    chain
}

/// Whether an agent with these settings may make one with those act.
fn may(own: &Settings, other: &Settings) -> bool {
    other.permission <= own.permission && (!own.plan || other.plan)
}

/// The agent that asks.
struct Caller<'a> {
    ctx: &'a ReducerContext,
    runner_id: &'a str,
    open: Open,
    own: Settings,
    /// Threads that became different, and those to be ended.
    changes: Vec<Value>,
    stop: Vec<String>,
    /// Preferences or projects became different.
    organized: bool,
}

/// Answers an agent. `changes` are threads that became different, `stop` those to be ended first.
pub(super) fn ask(ctx: &ReducerContext, p: Asked) -> Res<Value> {
    let open = runner_thread(ctx, &p.runner_id, &p.thread_id)?;
    let mut caller = Caller {
        ctx,
        runner_id: &p.runner_id,
        own: open.state.settings.clone(),
        open,
        changes: Vec::new(),
        stop: Vec::new(),
        organized: false,
    };
    let result = caller.answer(p.ask, p.next_at)?;
    Ok(json!({
        "result": result, "changes": caller.changes, "stop": caller.stop,
        "organized": caller.organized,
    }))
}

impl Caller<'_> {
    fn id(&self) -> &str {
        &self.open.row.thread_id
    }

    fn owner(&self) -> &str {
        &self.open.row.owner_id
    }

    fn origin(&self, quiet: bool) -> Origin {
        Origin::Agent {
            thread_id: self.id().to_owned(),
            title: self.open.thread.title.clone(),
            quiet,
        }
    }

    fn thread(&self, id: &str) -> Res<Open> {
        runner_thread(self.ctx, self.runner_id, id)
    }

    /// A thread whose agent this one may make act.
    fn lesser(&self, id: &str) -> Res<Open> {
        let thread = self.thread(id)?;
        if id != self.id() && !may(&self.own, &thread.state.settings) {
            return fail("forbidden");
        }
        Ok(thread)
    }

    /// Whether a thread works for this one, directly or not.
    fn below(&self, id: &str) -> bool {
        above(self.ctx, id, false).iter().any(|a| a == self.id())
    }

    fn project(&self, id: Option<&str>) -> Res<AgentProject> {
        let id = id.unwrap_or(&self.open.thread.project_id);
        let project = self.ctx.db.agent_projects().id().find(id.to_owned());
        project.filter(|p| self.has(p)).ok_or("notFound".into())
    }

    /// Whether a project is on the same PC, and of the same user.
    fn has(&self, project: &AgentProject) -> bool {
        project.owner_id == self.owner()
            && project.source_type == PC_SOURCE
            && split_source(&project.source_ref).is_some_and(|(r, _)| r == self.runner_id)
    }

    fn page(&self, operation: &str, document: Value) -> Res<Value> {
        let map = document.as_object().cloned().unwrap_or_default();
        agent_operation(self.ctx, self.owner(), operation, &map, &|_| false, "")
    }

    fn changed(&mut self, thread: &Open, entries: Vec<Entry>) {
        self.changes.push(thread.result(self.ctx, entries));
    }

    fn answer(&mut self, ask: Ask, next_at: Option<f64>) -> Res<Value> {
        let ctx = self.ctx;
        match ask {
            Ask::Start(wanted) => self.start(wanted),
            Ask::Send {
                thread_id,
                message_id,
                content,
                how,
                fresh,
            } => self.send(&thread_id, message_id, content, how, fresh),
            Ask::News {
                message_id,
                content,
                origin,
            } => {
                let message = message(message_id, content, self.own.clone(), origin);
                check_message(&message)?;
                let change = self.open.hear(ctx, message);
                self.changes.push(change);
                Ok(json!({}))
            }
            Ask::Threads(wanted) => {
                if let Some(id) = &wanted.project_id {
                    self.project(Some(id))?;
                }
                Ok(list(ctx, self.runner_id, &self.open.thread, wanted))
            }
            Ask::Read(reading) => self.thread(&reading.thread_id)?.read(ctx, &reading),
            Ask::Status { thread_id } => Ok(self.thread(&thread_id)?.how(ctx)),
            Ask::Hear { thread_id } => {
                let mut target = self.thread(&thread_id)?;
                let hears = target.state.status.active() && self.below(&thread_id);
                let known = target.state.asked.iter().any(|a| a.thread_id == self.id());
                if hears && !known {
                    let waits = target.state.sending.last();
                    target.state.asked.push(dar_agent_protocol::Asked {
                        message_id: waits.map(|m| m.id.clone()).unwrap_or_default(),
                        thread_id: self.id().to_owned(),
                    });
                    target.save(ctx);
                }
                Ok(json!({ "hears": hears }))
            }
            Ask::Stop { thread_id } => self.stop(&thread_id),
            Ask::Rename { thread_id, title } => {
                let title = plain_title(&title).ok_or("invalidInput")?;
                let mut thread = self.thread(thread_id.as_deref().unwrap_or(self.id()))?;
                thread.thread.title = title;
                ctx.db.agent_threads().id().update(thread.thread.clone());
                self.changed(&thread, Vec::new());
                Ok(thread.view(ctx))
            }
            Ask::Organize {
                thread_id,
                action,
                until,
            } => {
                let mut thread = self.thread(&thread_id)?;
                thread.organize(ctx, action, until)?;
                self.organized = true;
                self.changed(&thread, Vec::new());
                let mut view = thread.view(ctx);
                view["settlesAfterTurn"] = json!(thread.state.settles);
                Ok(view)
            }
            Ask::Configure {
                thread_id,
                model,
                effort,
            } => {
                let changes = model.is_some() || effort.is_some();
                let mut thread = match changes {
                    true => self.lesser(&thread_id)?,
                    false => self.thread(&thread_id)?,
                };
                if changes {
                    let old = thread.state.settings.clone();
                    let settings = chosen(&old, model.unwrap_or_default(), effort);
                    if !settings.valid() {
                        return fail("invalidInput");
                    }
                    thread.state.settings = settings;
                    thread.save(ctx);
                    self.changed(&thread, Vec::new());
                }
                Ok(thread.view(ctx))
            }
            Ask::Search {
                query,
                project_id,
                limit,
            } => {
                if let Some(id) = &project_id {
                    self.project(Some(id))?;
                }
                let project = project_id.as_deref();
                search(ctx, self.runner_id, self.owner(), &query, project, limit)
            }
            Ask::Queue { thread_id, change } => self.queue(&thread_id, change),
            Ask::Questions { thread_id } => {
                let thread = self.thread(&thread_id)?;
                let rows = ctx.db.agent_entries().by_thread_sequence();
                let open = rows.filter(thread_id.as_str()).filter(|e| e.open);
                let items: Vec<Value> = open
                    .filter_map(|e| parse::<Entry>(&e.document).ok())
                    .filter(|e| e.status == EntryStatus::Waiting)
                    .filter_map(|e| match e.body {
                        Body::Question { questions, .. } if questions.iter().all(|q| !q.secret) => {
                            Some(json!({ "requestId": e.id, "questions": questions }))
                        }
                        _ => None,
                    })
                    .collect();
                let answers = may(&self.own, &thread.state.settings);
                Ok(json!({ "threadId": thread_id, "items": items, "mayAnswer": answers }))
            }
            Ask::Fork {
                thread_id,
                new_id,
                sequence,
                title,
            } => {
                valid_id(&new_id)?;
                let source = self.thread(&thread_id)?;
                if ctx.db.agent_threads().id().find(new_id.clone()).is_none() {
                    let sequence = sequence.unwrap_or(source.row.sequence);
                    let sequence = sequence.min(source.row.sequence);
                    let fork = json!({ "threadId": thread_id, "id": new_id, "sequence": sequence });
                    self.page("forkThread", fork)?;
                }
                let mut fork = self.thread(&new_id)?;
                if let Some(title) = title.as_deref().and_then(plain_title) {
                    fork.thread.title = title;
                    ctx.db.agent_threads().id().update(fork.thread.clone());
                }
                fork.state.made_by = Some(self.id().to_owned());
                fork.save(ctx);
                self.changed(&fork, Vec::new());
                Ok(fork.view(ctx))
            }
            Ask::Merge {
                thread_id,
                target_id,
                sequence,
            } => {
                let source = self.thread(&thread_id)?;
                let mut target = self.lesser(&target_id)?;
                if thread_id == target_id {
                    return fail("invalidInput");
                }
                // What is on its way was put together without this.
                if !target.state.sending.is_empty() {
                    return fail("conflict");
                }
                target.state.merged.retain(|m| m.thread_id != thread_id);
                if target.state.merged.len() >= MERGED {
                    return fail("quotaExceeded");
                }
                target.state.merged.push(SideOf {
                    thread_id,
                    sequence: sequence.unwrap_or(source.row.sequence),
                });
                target.save(ctx);
                self.changed(&target, Vec::new());
                Ok(target.view(ctx))
            }
            Ask::Projects {} => {
                let mut items: Vec<Value> = ctx
                    .db
                    .agent_projects()
                    .owner_id()
                    .filter(self.owner())
                    .filter(|p| self.has(p))
                    .map(|p| self.shown(&p))
                    .collect();
                let name = |v: &Value| crate::text_of(v.get("name"));
                items.sort_by(|a, b| crate::locale_compare(&name(a), &name(b)));
                Ok(json!({ "items": items, "currentProjectId": self.open.thread.project_id }))
            }
            Ask::PutProject { id, name, folder } => self.put_project(id, &name, folder),
            Ask::RemoveProject { id, force } => self.remove_project(&id, force),
            Ask::Schedules { project_id } => {
                if let Some(id) = &project_id {
                    self.project(Some(id))?;
                }
                let items: Vec<ScheduleItem> = ctx
                    .db
                    .agent_schedules()
                    .owner_id()
                    .filter(self.owner())
                    .filter(|s| match &project_id {
                        Some(id) => s.project_id == *id,
                        None => self.project(Some(&s.project_id)).is_ok(),
                    })
                    .filter_map(|s| item(&s).ok())
                    .collect();
                Ok(json!({ "items": items }))
            }
            Ask::AddSchedule {
                id,
                project_id,
                mut schedule,
            } => {
                let project = self.project(project_id.as_deref())?;
                if let Some(old) = ctx.db.agent_schedules().id().find(id.clone()) {
                    self.schedule(&old.id)?;
                }
                let Settings { model, effort, .. } = schedule.settings.clone();
                schedule.settings = chosen(&self.own, model, effort);
                if let Some(thread) = &schedule.thread_id {
                    self.lesser(thread)?;
                }
                let added = put(ctx, self.owner(), id, &project.id, schedule, next_at)?;
                Ok(json!(added))
            }
            Ask::RemoveSchedule { id } => {
                let row = self.schedule(&id)?;
                ctx.db.agent_schedules().id().delete(row.id);
                Ok(json!({}))
            }
            Ask::RunSchedule { id } => {
                let row = self.schedule(&id)?;
                let run = Started {
                    id: row.id,
                    due: None,
                    next_at: None,
                };
                let change = start(ctx, Some(self.owner()), run)?;
                let result = json!({ "threadId": change["threadId"], "title": change["title"] });
                if !change.is_null() {
                    self.changes.push(change);
                }
                Ok(result)
            }
            Ask::Link { thread_id, links } => {
                let mut thread = self.thread(&thread_id)?;
                for link in links {
                    if !link.valid() {
                        return fail("invalidInput");
                    }
                    let known = &mut thread.state.links;
                    match known.iter().position(|l| l.url == link.url) {
                        Some(at) => known[at] = renewed(&known[at], link),
                        None if known.len() >= MAX_LINKS => return fail("quotaExceeded"),
                        None => known.push(link),
                    }
                }
                thread.save(ctx);
                self.changed(&thread, Vec::new());
                Ok(json!({ "links": thread.state.links }))
            }
            Ask::Unlink { thread_id, urls } => {
                let mut thread = self.thread(&thread_id)?;
                thread.state.links.retain(|l| !urls.contains(&l.url));
                thread.save(ctx);
                self.changed(&thread, Vec::new());
                Ok(json!({ "links": thread.state.links }))
            }
        }
    }

    fn start(&mut self, wanted: NewThread) -> Res<Value> {
        let ctx = self.ctx;
        valid_id(&wanted.thread_id)?;
        // The same request again: the first answer was lost.
        if let Ok(known) = self.thread(&wanted.thread_id) {
            let by = known
                .state
                .child_of
                .as_ref()
                .or(known.state.made_by.as_ref());
            return match by.is_some_and(|by| by == self.id()) {
                true => Ok(known.view(ctx)),
                false => fail("conflict"),
            };
        }
        if above(ctx, self.id(), true).len() >= DEPTH {
            return fail("quotaExceeded");
        }
        let working = |top: bool| {
            let all = threads(ctx, self.runner_id);
            let own = all.iter().filter(|(_, s)| {
                let by = if top { &s.made_by } else { &s.child_of };
                by.as_deref() == Some(self.id()) && s.status.active()
            });
            own.count()
        };
        if working(wanted.top) >= if wanted.top { MADE } else { CHILDREN } {
            return fail("quotaExceeded");
        }
        let settings = Settings {
            permission: wanted.permission.unwrap_or(self.own.permission),
            plan: wanted.plan.unwrap_or(self.own.plan),
            ..chosen(&self.own, wanted.model, wanted.effort)
        };
        if !may(&self.own, &settings) {
            return fail("forbidden");
        }
        if !settings.valid() {
            return fail("invalidInput");
        }
        let project = self.project(wanted.project_id.as_deref())?;
        let same_project = project.id == self.open.thread.project_id;
        let own_place = &self.open.state.workspace;
        let workspace = match wanted.spot {
            Spot::Here if same_project => own_place.clone(),
            Spot::Here | Spot::Project => Workspace::default(),
            Spot::Worktree { base } => Workspace {
                worktree: true,
                base: base.filter(|b| b.len() <= 250).or_else(|| {
                    let own = own_place.branch.clone();
                    own.filter(|_| same_project && !wanted.top)
                }),
                ..Workspace::default()
            },
            Spot::Existing { path, branch } => Workspace {
                worktree: true,
                path: Some(path),
                branch,
                ..Workspace::default()
            },
        };
        let first = (!wanted.content.trim().is_empty()).then(|| {
            let origin = self.origin(wanted.quiet || wanted.top);
            message(wanted.message_id, wanted.content, settings.clone(), origin)
        });
        if let Some(first) = &first {
            check_message(first)?;
        }
        let title = wanted.title.unwrap_or_else(|| {
            let words = first.as_ref().map_or("", |f| f.content.as_str());
            let words: Vec<&str> = words.split_whitespace().collect();
            words.join(" ").chars().take(50).collect()
        });
        let owner = self.owner().to_owned();
        let mut thread = new_thread(ctx, wanted.thread_id, &owner, &project.id, &title)?;
        let own = Some(self.id().to_owned());
        match wanted.top {
            true => thread.state.made_by = own,
            false => thread.state.child_of = own,
        }
        thread.state.workspace = workspace;
        thread.state.settings = settings;
        let entries = match first {
            Some(first) => vec![thread.say(ctx, first, false)],
            None => Vec::new(),
        };
        thread.save(ctx);
        self.changed(&thread, entries);
        Ok(thread.view(ctx))
    }

    fn send(
        &mut self,
        thread_id: &str,
        message_id: String,
        content: String,
        how: How,
        fresh: bool,
    ) -> Res<Value> {
        let ctx = self.ctx;
        if thread_id == self.id() {
            return fail("invalidInput");
        }
        let mut target = self.lesser(thread_id)?;
        let active = target.state.status.active();
        let entries = ctx.db.agent_entries();
        let known = entries.id().find(message_id.clone()).is_some()
            || target.state.queue.iter().any(|q| q.id == message_id);
        if known {
            return Ok(json!({ "delivery": "started", "messageId": message_id }));
        }
        let quiet = !self.below(thread_id);
        let settings = target.state.settings.clone();
        let mut message = message(message_id.clone(), content, settings, self.origin(quiet));
        message.fresh = fresh;
        check_message(&message)?;
        let delivery = match how {
            _ if !active => "started",
            How::Restart => "restarted",
            How::Queue => "queued",
            How::Auto | How::Steer if fresh => "queued",
            How::Auto | How::Steer => "steered",
        };
        let entries = if delivery == "queued" {
            if target.state.queue.len() >= MAX_QUEUE {
                return fail("quotaExceeded");
            }
            target.state.queue.push(message);
            Vec::new()
        } else {
            if delivery == "restarted" {
                self.stop.push(thread_id.to_owned());
            }
            vec![target.say(ctx, message, delivery == "steered")]
        };
        target.save(ctx);
        self.changed(&target, entries);
        Ok(json!({
            "delivery": delivery, "messageId": message_id, "title": target.thread.title,
            "status": status(&target.state), "hears": !quiet,
        }))
    }

    /// Ends the turn of a thread and of those that work for it.
    fn stop(&mut self, thread_id: &str) -> Res<Value> {
        let ctx = self.ctx;
        let thread = self.thread(thread_id)?;
        let mine = self.below(thread_id);
        let over = above(ctx, self.id(), true).iter().any(|a| a == thread_id);
        if thread_id == self.id() || over || !mine && !may(&self.own, &thread.state.settings) {
            return fail("forbidden");
        }
        for (other, state) in threads(ctx, self.runner_id) {
            let ends = other.id == thread_id
                || above(ctx, &other.id, false).iter().any(|a| a == thread_id);
            if ends && state.status.active() {
                self.stop.push(other.id);
            }
        }
        Ok(thread.how(ctx))
    }

    fn queue(&mut self, thread_id: &str, change: Option<QueueChange>) -> Res<Value> {
        let ctx = self.ctx;
        let mut thread = self.thread(thread_id)?;
        if let Some(change) = change {
            if !may(&self.own, &thread.state.settings) {
                return fail("forbidden");
            }
            // New words would run with the access that the old ones were given.
            if let QueueChange::Edit { id, .. } = &change {
                let origin = self.origin(true);
                let own = &self.own;
                let mut queue = thread.state.queue.iter_mut();
                let item = queue.find(|q| q.id == *id).ok_or("notFound")?;
                if !may(own, &item.settings) {
                    return fail("forbidden");
                }
                item.origin = Some(origin);
            }
            let entries = thread.change_queue(ctx, change)?;
            self.changed(&thread, entries);
        }
        Ok(json!({
            "threadId": thread_id, "status": status(&thread.state), "held": thread.state.held,
            "items": thread.state.queue.iter().map(|q| json!({
                "messageId": q.id, "text": q.content, "model": q.settings.model,
                "attachments": q.attachments.len(),
                "createdBy": if q.origin.is_none() { "user" } else { "system" },
            })).collect::<Vec<_>>(),
        }))
    }

    fn shown(&self, project: &AgentProject) -> Value {
        let threads = self.ctx.db.agent_threads();
        json!({
            "projectId": project.id, "name": project.name,
            "folder": split_source(&project.source_ref).map(|(_, folder)| folder),
            "threads": threads.project_id().filter(project.id.as_str()).count(),
            "createdAt": project.created_at,
        })
    }

    fn put_project(&mut self, id: String, name: &str, folder: Option<String>) -> Res<Value> {
        let ctx = self.ctx;
        let name = plain_title(name).ok_or("invalidInput")?;
        let projects = ctx.db.agent_projects();
        if projects.id().find(id.clone()).is_some() {
            let old = self.project(Some(&id))?;
            let new = projects.id().update(AgentProject { name, ..old });
            self.organized = true;
            return Ok(self.shown(&new));
        }
        let source = format!("{}:{}", self.runner_id, folder.ok_or("notFound")?);
        // A known folder keeps its project.
        let known = projects
            .owner_id()
            .filter(self.owner())
            .find(|p| p.source_type == PC_SOURCE && p.source_ref == source);
        if let Some(known) = known {
            return Ok(self.shown(&known));
        }
        self.page(
            "createProject",
            json!({ "id": id, "name": name, "sourceType": PC_SOURCE, "sourceRef": source }),
        )?;
        self.organized = true;
        Ok(self.shown(&self.project(Some(&id))?))
    }

    fn remove_project(&mut self, id: &str, force: bool) -> Res<Value> {
        let ctx = self.ctx;
        let project = self.project(Some(id))?;
        if project.id == self.open.thread.project_id {
            return fail("forbidden");
        }
        let threads: Vec<AgentThread> = ctx.db.agent_threads().project_id().filter(id).collect();
        if !threads.is_empty() && !force {
            return fail("conflict");
        }
        // One that works keeps all of them: an error takes everything back.
        for thread in &threads {
            self.page("deleteThread", json!({ "threadId": thread.id }))?;
        }
        let schedules = ctx.db.agent_schedules();
        for schedule in schedules.owner_id().filter(self.owner()) {
            if schedule.project_id == id {
                schedules.id().delete(schedule.id);
            }
        }
        ctx.db.agent_projects().id().delete(project.id);
        self.organized = true;
        Ok(json!({ "projectId": id, "deletedThreads": threads.len() }))
    }

    /// A schedule on this PC that may do no more than this thread.
    fn schedule(&self, id: &str) -> Res<AgentSchedule> {
        let row = own_schedule(self.ctx, self.owner(), id)?;
        self.project(Some(&row.project_id))?;
        if !may(&self.own, &item(&row)?.schedule.settings) {
            return fail("forbidden");
        }
        Ok(row)
    }
}

/// A link as it is now. A new look may not know everything the old one did.
fn renewed(old: &Link, new: Link) -> Link {
    let keep = |new: String, old: &String| if new.is_empty() { old.clone() } else { new };
    Link {
        kind: match new.kind {
            LinkKind::PullRequest => LinkKind::PullRequest,
            LinkKind::Issue => old.kind,
        },
        title: keep(new.title, &old.title),
        state: keep(new.state, &old.state),
        url: new.url,
    }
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
}
