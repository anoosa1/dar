//! One agent thread: its program, its turn, and what Dar hears about it.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use dar_agent_protocol::{
    ApprovalKind, Ask, Body, Changed, Context, Decision, Entry, EntryStatus, MAX_ENTRY_BYTES,
    MAX_TEXT_BYTES, Message, Origin, Outcome, Permission, Place, Provider, Question, Reply,
    RunnerState, Settings, ThreadChange, ThreadStatus, Workspace, head, is_id, tail,
};
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;

use crate::acp::Acp;
use crate::claude::{self, Claude, Launch};
use crate::codex::{self, Codex};
use crate::dialect::{Dialect, Event, Image, Out, Say, one_line};
use crate::host::Host;
use crate::program::Program;
use crate::state::{Result, failure, now_ms, read_json, uuid, write_private};

/// How long a program without work stays ready for the next message.
const IDLE: Duration = Duration::from_secs(15 * 60);
/// How long an agent may take to end a turn that the user stopped.
const STOPPING: Duration = Duration::from_secs(10);
/// How long to wait for the agent to go on with messages it has taken.
const NEXT: Duration = Duration::from_secs(10);
const KNOWN: usize = 100;
/// Larger images are named by their path only.
const MAX_IMAGE: usize = 5 * 1024 * 1024;

pub enum Order {
    Send(Box<Message>),
    Reply(String, Reply),
    Stop,
    /// Say again how the thread is.
    Report,
    AskSecret(Box<SecretWanted>),
    /// Nobody waits any more for the secrets asked for in this entry.
    Unask(String),
    /// Puts a value the agent has in a file, and out of the conversation.
    Keep(String, oneshot::Sender<PathBuf>),
    AskLeave(Box<Leave>),
    /// Something for the user to see, which the agent made with a tool.
    Show(Body),
    Wait(Wait),
    About(oneshot::Sender<About>),
    Move(Box<Move>),
}

/// The agent wants to do something that the user decides about, unless it has full access.
pub struct Leave {
    pub what: ApprovalKind,
    pub title: String,
    pub detail: String,
    /// Decides about everything with the same key, for this turn or longer: its name.
    pub same: Option<String>,
    pub answer: oneshot::Sender<()>,
}

/// Values only the user has. The answers are the files that hold them, by the name of the
/// field; there is none when they were not given.
pub struct SecretWanted {
    pub entry_id: String,
    pub questions: Vec<Question>,
    pub answer: oneshot::Sender<BTreeMap<String, PathBuf>>,
}

/// The agent's turn ends, but the thread works until these commands in the background end.
pub struct Wait {
    pub tasks: Vec<String>,
    pub waiting: bool,
    pub needs_user: bool,
    /// The tasks among them that run.
    pub answer: oneshot::Sender<Vec<String>>,
}

/// What the tools need to know about the thread whose agent uses them.
#[derive(Clone, Debug)]
pub struct About {
    pub turn: Option<String>,
    pub settings: Settings,
    /// The project's folder, and where the agent works.
    pub folder: String,
    pub work: PathBuf,
    pub workspace: Workspace,
}

/// From the next turn on the thread works in another place, with a new conversation that is
/// told everything.
pub struct Move {
    pub workspace: Workspace,
    pub then: Option<String>,
    pub answer: oneshot::Sender<()>,
}

/// The threads of this PC.
#[derive(Clone, Default)]
pub struct Threads(Arc<Mutex<HashMap<String, Known>>>);

struct Known {
    orders: mpsc::UnboundedSender<Order>,
    active: Arc<Mutex<bool>>,
}

impl Threads {
    pub fn order(&self, host: &Arc<Host>, thread_id: &str, order: Order) {
        let mut threads = self.0.lock().expect("threads");
        if !threads.contains_key(thread_id) {
            // Only a message starts a thread; anything else is about one that is over.
            if !matches!(order, Order::Send(_)) {
                return;
            }
            let (orders, wanted) = mpsc::unbounded_channel();
            let active = Arc::new(Mutex::new(false));
            let actor = Actor::new(host.clone(), thread_id, active.clone());
            tokio::spawn(actor.run(wanted));
            threads.insert(thread_id.to_owned(), Known { orders, active });
        }
        let _ = threads[thread_id].orders.send(order);
    }

    pub fn active(&self) -> HashSet<String> {
        let threads = self.0.lock().expect("threads");
        threads
            .iter()
            .filter(|(_, k)| *k.active.lock().expect("active"))
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// Ends a thread's program for good.
    pub fn forget(&self, thread_id: &str) {
        self.0.lock().expect("threads").remove(thread_id);
    }
}

struct Agent {
    program: Program,
    dialect: Box<dyn Dialect>,
    provider: Provider,
    settings: Settings,
    work: PathBuf,
}

struct Turn {
    id: String,
    settings: Settings,
    started: Instant,
    /// Where the state before the turn was saved.
    saved: Option<PathBuf>,
}

struct Actor {
    host: Arc<Host>,
    id: String,
    active: Arc<Mutex<bool>>,
    /// Messages that were taken, also in earlier runs.
    known: VecDeque<String>,
    agent: Option<Agent>,
    turn: Option<Turn>,
    last_turn: String,
    /// Given to the agent, which has not started on them.
    unstarted: Vec<String>,
    /// Entries that still change.
    open: HashMap<String, Entry>,
    sessions: BTreeMap<String, String>,
    context: Option<Context>,
    workspace: Option<Workspace>,
    folder: String,
    outcome: Option<Outcome>,
    told: ThreadStatus,
    stopping: bool,
    /// When waiting for the agent ends.
    limit: Option<Instant>,
    /// Entries that ask for secrets.
    wanted: HashMap<String, oneshot::Sender<BTreeMap<String, PathBuf>>>,
    /// Values the user gave, which no entry may show.
    secrets: Vec<String>,
    /// Entries that ask whether the agent may do something.
    leaves: HashMap<String, Leave>,
    /// What the user allowed for more than once; true: longer than this turn.
    allowed: HashMap<String, bool>,
    /// Tasks in the background that keep the thread at work; true: the user must end them.
    awaited: HashMap<String, bool>,
    moving: Option<Move>,
}

impl Actor {
    fn new(host: Arc<Host>, id: &str, active: Arc<Mutex<bool>>) -> Self {
        Self {
            known: read_json(&Self::file(&host, id)).unwrap_or_default(),
            host,
            id: id.to_owned(),
            active,
            agent: None,
            turn: None,
            last_turn: uuid(),
            unstarted: Vec::new(),
            open: HashMap::new(),
            sessions: BTreeMap::new(),
            context: None,
            workspace: None,
            folder: String::new(),
            outcome: None,
            told: ThreadStatus::Idle,
            stopping: false,
            limit: None,
            wanted: HashMap::new(),
            secrets: Vec::new(),
            leaves: HashMap::new(),
            allowed: HashMap::new(),
            awaited: HashMap::new(),
            moving: None,
        }
    }

    fn file(host: &Host, id: &str) -> PathBuf {
        host.paths.state.join("threads").join(format!("{id}.json"))
    }

    async fn run(mut self, mut orders: mpsc::UnboundedReceiver<Order>) {
        loop {
            let wake = self.limit.unwrap_or_else(|| Instant::now() + IDLE);
            tokio::select! {
                order = orders.recv() => match order {
                    Some(Order::Send(message)) => self.message(*message).await,
                    Some(Order::AskSecret(wanted)) => self.ask_secret(*wanted),
                    Some(Order::Unask(entry)) => self.unask(&entry),
                    Some(Order::Keep(value, answer)) => {
                        if let Some(path) = self.keep(value) {
                            let _ = answer.send(path);
                        }
                    }
                    Some(Order::AskLeave(leave)) => self.ask_leave(*leave),
                    Some(Order::Show(body)) => {
                        self.entry(uuid(), None, EntryStatus::Completed, body);
                    }
                    Some(Order::Wait(wait)) => self.wait(wait),
                    Some(Order::About(answer)) => {
                        let _ = answer.send(self.about());
                    }
                    Some(Order::Move(to)) => self.moving = Some(*to),
                    Some(Order::Reply(entry, reply)) if self.leaves.contains_key(&entry) => {
                        self.leave(&entry, reply);
                    }
                    Some(Order::Reply(entry, reply)) if self.wanted.contains_key(&entry) => {
                        self.secret(&entry, reply);
                    }
                    Some(Order::Reply(entry, reply)) => {
                        self.tell(|dialect, out| dialect.reply(&entry, reply, out)).await;
                    }
                    Some(Order::Stop) => self.stop().await,
                    Some(Order::Report) => self.report(),
                    // The thread was deleted.
                    None => return,
                },
                line = next_line(&mut self.agent) => match line {
                    Some(line) => self.tell(|dialect, out| dialect.line(line, out)).await,
                    None => self.exited().await,
                },
                () = tokio::time::sleep_until(wake) => self.waited().await,
            }
            self.status();
        }
    }

    /// Lets the dialect act, then does what it wants.
    async fn tell(&mut self, act: impl FnOnce(&mut dyn Dialect, &mut Out)) {
        let Some(agent) = &mut self.agent else {
            return;
        };
        let mut out = Out::default();
        act(agent.dialect.as_mut(), &mut out);
        for line in out.lines {
            agent.program.write(line);
        }
        for event in out.events {
            self.event(event).await;
        }
    }

    async fn event(&mut self, event: Event) {
        match event {
            Event::Entry {
                id,
                parent,
                status,
                body,
            } => self.entry(id, parent, status, body),
            Event::Session(session) => {
                if let Some(agent) = &self.agent {
                    let provider = agent.provider.id().to_owned();
                    // An empty name tells Dar that the conversation is gone.
                    self.sessions.insert(provider, session.unwrap_or_default());
                    self.report();
                }
            }
            Event::Context(context) => {
                self.context = Some(context);
            }
            Event::Limits(windows) => {
                if let Some(agent) = &self.agent {
                    self.host.providers.note_limits(agent.provider, windows);
                }
            }
            Event::Began { message } => self.began(message).await,
            Event::Ended {
                outcome,
                error,
                usage,
            } => {
                if self.turn.is_some() {
                    let outcome = if self.stopping {
                        Outcome::Cancelled
                    } else {
                        outcome
                    };
                    self.ended(outcome, error, usage).await;
                }
            }
        }
    }

    async fn began(&mut self, message: Option<String>) {
        let message = message
            .filter(|m| self.known.contains(m))
            .or_else(|| match self.turn {
                None => self.unstarted.first().cloned(),
                Some(_) => None,
            });
        if let Some(message) = &message {
            self.unstarted.retain(|m| m != message);
        }
        if self.turn.is_some() {
            return;
        }
        // The agent goes on by itself, for example because a command in the background ended.
        self.limit = None;
        let settings = self.agent.as_ref().map(|a| a.settings.clone());
        self.start_turn(message.unwrap_or_else(uuid), settings.unwrap_or_default());
        if let Some(work) = self.agent.as_ref().map(|a| a.work.clone()) {
            self.save(work).await;
        }
        if self.stopping {
            Box::pin(self.tell(|dialect, out| dialect.stop(out))).await;
            self.limit = Some(Instant::now() + STOPPING);
        }
    }

    fn start_turn(&mut self, id: String, settings: Settings) {
        self.last_turn.clone_from(&id);
        self.outcome = None;
        self.turn = Some(Turn {
            id,
            settings,
            started: Instant::now(),
            saved: None,
        });
        self.status();
    }

    async fn save(&mut self, work: PathBuf) {
        if let Some(turn) = &mut self.turn
            && self.host.git.before(&work, &self.id, &turn.id).await
        {
            turn.saved = Some(work);
        }
    }

    fn entry(&mut self, id: String, parent: Option<String>, status: EntryStatus, body: Body) {
        let turn = self.turn.as_ref().map_or(&self.last_turn, |t| &t.id);
        let now = now_ms();
        let entry = self.open.entry(id.clone()).or_insert_with(|| Entry {
            id: id.clone(),
            turn_id: turn.clone(),
            parent: parent.clone(),
            sequence: 0,
            status,
            body: Body::Text {
                text: String::new(),
            },
            created_at: now,
            modified_at: now,
        });
        entry.status = status;
        entry.modified_at = now;
        entry.body = hidden(body, &self.secrets);
        limit(entry);
        let entry = entry.clone();
        if !status.open() {
            self.open.remove(&id);
        }
        self.host.outbox.put(&self.id, ThreadChange::Entry(entry));
    }

    fn close_open(&mut self, status: EntryStatus) {
        let open: Vec<Entry> = self.open.values().cloned().collect();
        for entry in open {
            self.entry(entry.id, entry.parent, status, entry.body);
        }
    }

    fn ask_secret(&mut self, wanted: SecretWanted) {
        if self.turn.is_none() {
            return;
        }
        let body = Body::Question {
            questions: wanted.questions,
            answers: BTreeMap::new(),
        };
        self.wanted.insert(wanted.entry_id.clone(), wanted.answer);
        self.entry(wanted.entry_id, None, EntryStatus::Waiting, body);
    }

    fn unask(&mut self, entry_id: &str) {
        if self.wanted.remove(entry_id).is_some()
            && let Some(entry) = self.open.get(entry_id)
        {
            let body = entry.body.clone();
            self.entry(entry_id.to_owned(), None, EntryStatus::Cancelled, body);
        }
    }

    /// A file with a value, until the turn ends.
    fn keep(&mut self, value: String) -> Option<PathBuf> {
        let path = self.host.paths.secrets(&self.id).join(uuid());
        write_private(&path, value.as_bytes()).ok()?;
        self.secrets.push(value);
        Some(path)
    }

    /// Gives the agent files with the values, which never become part of the conversation.
    fn secret(&mut self, entry_id: &str, reply: Reply) {
        let (Some(answer), Some(entry)) = (self.wanted.remove(entry_id), self.open.get(entry_id))
        else {
            return;
        };
        let body = entry.body.clone();
        let names: Vec<String> = match &body {
            Body::Question { questions, .. } => questions.iter().map(|q| q.id.clone()).collect(),
            _ => Vec::new(),
        };
        let mut answers = match reply {
            Reply::Answer { answers } => answers,
            Reply::Decide { .. } => BTreeMap::new(),
        };
        let files: Option<BTreeMap<String, PathBuf>> = names
            .into_iter()
            .map(|name| {
                let value = answers.remove(&name)?.into_iter().next();
                let path = self.keep(value.filter(|v| !v.is_empty())?)?;
                Some((name, path))
            })
            .collect();
        let given = files.and_then(|files| answer.send(files).ok());
        let status = match given {
            Some(()) => EntryStatus::Completed,
            None => EntryStatus::Cancelled,
        };
        self.entry(entry_id.to_owned(), None, status, body);
    }

    fn ask_leave(&mut self, leave: Leave) {
        let Some(turn) = &self.turn else {
            return;
        };
        let known = leave.same.as_ref();
        if turn.settings.permission == Permission::Full
            || known.is_some_and(|k| self.allowed.contains_key(k))
        {
            let _ = leave.answer.send(());
            return;
        }
        let id = uuid();
        let body = Body::Approval {
            what: leave.what,
            title: leave.title.clone(),
            detail: leave.detail.clone(),
            reason: None,
            remember: leave.same.clone(),
            decision: None,
        };
        self.leaves.insert(id.clone(), leave);
        self.entry(id, None, EntryStatus::Waiting, body);
    }

    fn leave(&mut self, entry_id: &str, reply: Reply) {
        let (Some(leave), Some(entry)) = (self.leaves.remove(entry_id), self.open.get(entry_id))
        else {
            return;
        };
        let mut body = entry.body.clone();
        let decided = match reply {
            Reply::Decide { decision, .. } => decision,
            Reply::Answer { .. } => Decision::Deny,
        };
        if let Body::Approval { decision, .. } = &mut body {
            *decision = Some(decided);
        }
        if decided != Decision::Deny {
            if let Some(same) = leave.same {
                self.allowed.insert(same, decided == Decision::Always);
            }
            let _ = leave.answer.send(());
        }
        self.entry(entry_id.to_owned(), None, EntryStatus::Completed, body);
    }

    fn about(&self) -> About {
        let agent = self.agent.as_ref();
        About {
            turn: self.turn.as_ref().map(|t| t.id.clone()),
            settings: self
                .turn
                .as_ref()
                .map(|t| t.settings.clone())
                .or(agent.map(|a| a.settings.clone()))
                .unwrap_or_default(),
            folder: self.folder.clone(),
            work: agent.map(|a| a.work.clone()).unwrap_or_default(),
            workspace: self.workspace.clone().unwrap_or_default(),
        }
    }

    /// Tasks of the agent that run in the background.
    fn tasks(&self) -> Vec<String> {
        self.agent
            .as_ref()
            .map_or_else(Vec::new, |a| a.dialect.tasks())
    }

    fn wait(&mut self, wait: Wait) {
        let run = self.tasks();
        let (known, _): (Vec<String>, Vec<String>) =
            wait.tasks.into_iter().partition(|t| run.contains(t));
        for task in &known {
            if wait.waiting {
                self.awaited.insert(task.clone(), wait.needs_user);
            } else {
                self.awaited.remove(task);
            }
        }
        let _ = wait.answer.send(known);
    }

    /// The thread goes on in another place, where no program knows its conversation.
    fn go(&mut self, to: Move) {
        if let Some(agent) = self.agent.take() {
            agent.program.end();
            self.close_open(EntryStatus::Cancelled);
        }
        for provider in Provider::ALL {
            self.sessions.insert(provider.id().into(), String::new());
        }
        self.workspace = Some(to.workspace);
        self.told = ThreadStatus::Queued;
        let _ = to.answer.send(());
        if let Some(content) = to.then {
            tokio::spawn(go_on(self.host.clone(), self.id.clone(), content));
        }
    }

    /// Nobody waits for what the agent asked through Dar's tools any more.
    fn end_asked(&mut self) {
        self.allowed.retain(|_, longer| *longer);
        let wanted = self.wanted.drain().map(|(id, _)| id);
        let wanted: Vec<String> = wanted
            .chain(self.leaves.drain().map(|(id, _)| id))
            .collect();
        for id in wanted {
            if let Some(entry) = self.open.get(&id) {
                let body = entry.body.clone();
                self.entry(id, None, EntryStatus::Cancelled, body);
            }
        }
        let _ = std::fs::remove_dir_all(self.host.paths.secrets(&self.id));
    }

    async fn ended(
        &mut self,
        outcome: Outcome,
        error: String,
        usage: Option<dar_agent_protocol::Usage>,
    ) {
        let Some(turn) = self.turn.take() else {
            return;
        };
        self.end_asked();
        let changed = match &turn.saved {
            Some(work) => self.host.git.after(work, &self.id, &turn.id).await,
            None => Changed::default(),
        };
        let status = match outcome {
            Outcome::Completed => EntryStatus::Completed,
            Outcome::Failed | Outcome::Interrupted => EntryStatus::Failed,
            Outcome::Cancelled => EntryStatus::Cancelled,
        };
        let body = Body::Turn {
            model: turn.settings.model,
            effort: turn.settings.effort,
            duration_ms: turn.started.elapsed().as_millis() as u64,
            usage,
            changed,
            error: head(&error, 4000).to_owned(),
        };
        self.last_turn = turn.id;
        self.entry(uuid(), None, status, body);
        self.outcome = Some(outcome);
        self.limit = if self.unstarted.is_empty() {
            self.stopping = false;
            None
        } else {
            Some(Instant::now() + NEXT)
        };
        if let Some(to) = self.moving.take() {
            self.go(to);
        }
    }

    /// The turn ends because something before or around the agent went wrong.
    async fn failed(&mut self, outcome: Outcome, error: String) {
        self.unstarted.clear();
        self.close_open(match outcome {
            Outcome::Cancelled => EntryStatus::Cancelled,
            _ => EntryStatus::Failed,
        });
        self.ended(outcome, error, None).await;
    }

    async fn exited(&mut self) {
        let Some(agent) = self.agent.take() else {
            return;
        };
        let errors = agent.program.errors();
        if self.turn.is_some() {
            let (outcome, error) = if self.stopping {
                (Outcome::Cancelled, String::new())
            } else {
                let name = agent.provider.name();
                let error = if errors.is_empty() {
                    format!("{name} stopped unexpectedly.")
                } else {
                    format!("{name} stopped: {errors}")
                };
                (Outcome::Failed, error)
            };
            self.failed(outcome, error).await;
        } else {
            self.unstarted.clear();
            self.close_open(EntryStatus::Cancelled);
        }
        self.stopping = false;
        self.limit = None;
    }

    async fn stop(&mut self) {
        if self.turn.is_some() {
            self.end_asked();
            self.stopping = true;
            self.limit = Some(Instant::now() + STOPPING);
            self.tell(|dialect, out| dialect.stop(out)).await;
        } else if let Some(agent) = &self.agent
            && (agent.dialect.busy() || !self.unstarted.is_empty())
        {
            self.end_agent().await;
            self.outcome = Some(Outcome::Cancelled);
        }
        self.told = ThreadStatus::Queued;
    }

    async fn end_agent(&mut self) {
        if let Some(agent) = &self.agent {
            agent.program.end();
        }
        self.exited().await;
    }

    async fn waited(&mut self) {
        if self.limit.take().is_some() {
            if self.stopping {
                self.end_agent().await;
            } else {
                // The agent will not go on.
                self.unstarted.clear();
            }
        } else if self.turn.is_none() && self.agent.as_ref().is_some_and(|a| !a.dialect.busy()) {
            self.agent = None;
        }
    }

    async fn message(&mut self, message: Message) {
        let known = self.known.contains(&message.id);
        self.host.accepted(&self.id, &message.id);
        // Dar may have missed the first answer, and with it how the thread is.
        self.told = ThreadStatus::Queued;
        if known {
            return;
        }
        self.known.push_back(message.id.clone());
        while self.known.len() > KNOWN {
            self.known.pop_front();
        }
        let list = serde_json::to_vec(&self.known).expect("IDs");
        if let Err(e) = write_private(&Self::file(&self.host, &self.id), &list) {
            eprintln!("The thread's state could not be saved: {e}");
        }
        self.folder.clone_from(&message.folder);
        if self.turn.is_some() && self.agent.is_some() && !self.stopping {
            let settings = self.turn.as_ref().map(|t| t.settings.clone());
            match self.say(&message, settings.unwrap_or_default()).await {
                Ok(say) => {
                    self.unstarted.push(message.id);
                    self.tell(|dialect, out| dialect.say(say, out)).await;
                }
                Err(e) => self.notice(e.message),
            }
            return;
        }
        // A message right after a stop waits for the agent to be free.
        if self.stopping {
            self.end_agent().await;
        }
        let mut settings = message.settings.clone();
        settings.permission = settings.permission.min(self.host.highest());
        self.agree(&message);
        self.start_turn(message.id.clone(), settings.clone());
        if let Err(e) = self.begin(message, settings).await {
            self.failed(Outcome::Failed, e.message).await;
        }
    }

    /// Dar decides which conversation goes on. After an earlier message was replaced it is none,
    /// or an older one.
    fn agree(&mut self, message: &Message) {
        let provider = Provider::of(&message.settings.model);
        let session = message.session.clone().unwrap_or_default();
        let own = self.sessions.insert(provider.id().into(), session.clone());
        if own.unwrap_or_default() != session
            && let Some(agent) = self.agent.take_if(|a| a.provider == provider)
        {
            agent.program.end();
            self.close_open(EntryStatus::Cancelled);
        }
    }

    fn notice(&mut self, text: String) {
        self.entry(uuid(), None, EntryStatus::Failed, Body::Notice { text });
    }

    /// Prepares everything a new turn needs and gives the message to the agent.
    async fn begin(&mut self, message: Message, settings: Settings) -> Result<()> {
        let policy = self.host.policy()?;
        let mut workspace = self
            .workspace
            .clone()
            .unwrap_or_else(|| message.workspace.clone());
        if workspace.worktree && workspace.path.is_none() {
            let project = crate::files::allowed(&self.host.paths, &policy, &message.folder)?;
            let root = self.host.paths.worktrees();
            workspace = self
                .host
                .git
                .add_worktree(&project, &root, &self.id, &workspace)
                .await?;
            self.report_with(&workspace);
        } else if !workspace.worktree && self.workspace.is_none() {
            let project = crate::files::allowed(&self.host.paths, &policy, &message.folder)?;
            self.host.git.renew_files(&project).await;
        }
        let place = Place {
            thread_id: self.id.clone(),
            folder: message.folder.clone(),
            workspace: workspace.clone(),
        };
        self.workspace = Some(workspace);
        let work = crate::files::workspace(&self.host.paths, &policy, &place)?;
        self.save(work.clone()).await;
        let say = self.say(&message, settings.clone()).await?;
        self.ready(&settings, &work).await?;
        self.unstarted.push(message.id);
        self.tell(|dialect, out| dialect.say(say, out)).await;
        if let Some(agent) = &mut self.agent {
            agent.settings = settings;
        }
        Ok(())
    }

    /// The message as the agent gets it, with its files on this PC.
    async fn say(&self, message: &Message, settings: Settings) -> Result<Say> {
        let mut text = String::new();
        if !message.missed.is_empty() {
            text.push_str("<earlier-messages>\n");
            text.push_str(&message.missed);
            text.push_str(
                "\n</earlier-messages>\n\nThe above was said in this conversation before you \
                 joined it. The user now writes:\n\n",
            );
        }
        text.push_str(&message.content);
        let mut images = Vec::new();
        let mut paths = Vec::new();
        for attachment in &message.attachments {
            if !attachment.valid() {
                continue;
            }
            let path = self.host.attachment(&self.id, attachment).await?;
            let shown = path.to_string_lossy().into_owned();
            let bytes = match attachment.is_image() {
                true => tokio::fs::read(&path).await.ok(),
                false => None,
            };
            match bytes.filter(|b| b.len() <= MAX_IMAGE) {
                Some(bytes) => images.push(Image {
                    path: shown,
                    media_type: attachment.media_type.clone(),
                    data: B64.encode(bytes),
                }),
                None => paths.push(shown),
            }
        }
        if !paths.is_empty() {
            text.push_str("\n\nAttached files:\n");
            text.push_str(&paths.join("\n"));
        }
        Ok(Say {
            id: message.id.clone(),
            text,
            images,
            settings,
        })
    }

    /// Makes sure the right program runs, in the right place, with the right conversation.
    async fn ready(&mut self, settings: &Settings, work: &Path) -> Result<()> {
        let provider = Provider::of(&settings.model);
        if let Some(agent) = &self.agent {
            let same = agent.provider == provider
                && agent.work == work
                && (provider != Provider::Claude || claude::same_launch(&agent.settings, settings));
            if same {
                return Ok(());
            }
            // Its work in the background ends with it.
            agent.program.end();
            self.agent = None;
            self.close_open(EntryStatus::Cancelled);
        }
        let session = self.sessions.get(provider.id());
        let session = session.filter(|s| !s.is_empty()).cloned();
        let path = self.host.providers.program(provider).ok_or_else(|| {
            failure(
                "notInstalled",
                format!("{} is not installed on this PC.", provider.name()),
            )
        })?;
        let git = self.host.git.outside(work).await;
        let (args, mut dialect): (Vec<String>, Box<dyn Dialect>) = match provider {
            Provider::Claude => {
                let hidden = self.host.hidden_sockets();
                let launch = Launch {
                    settings,
                    session: session.as_deref(),
                    git: &git,
                    hidden: &hidden,
                    tools: &self.host.tools,
                };
                (launch.args(), Box::new(Claude::new(work, settings)))
            }
            Provider::Codex => (
                codex::args(&self.host.tools),
                Box::new(Codex::new(work, settings, session.as_deref(), &git)),
            ),
            Provider::Antigravity => (
                vec!["acp".into()],
                Box::new(Acp::new(
                    work,
                    settings,
                    session.as_deref(),
                    &self.host.tools,
                )),
            ),
        };
        let program = Program::start(&path, &args, work, &self.host.git.environment)
            .map_err(|e| failure("notStarted", format!("{}: {e}", path.display())))?;
        let mut programs = self.host.programs.lock().expect("programs");
        programs.retain(|_, thread_id| *thread_id != self.id);
        programs.insert(program.pid, self.id.clone());
        drop(programs);
        let mut out = Out::default();
        dialect.start(&mut out);
        for line in out.lines {
            program.write(line);
        }
        self.agent = Some(Agent {
            program,
            dialect,
            provider,
            settings: settings.clone(),
            work: work.to_owned(),
        });
        Ok(())
    }

    fn current(&self) -> ThreadStatus {
        if self.turn.is_none() && self.unstarted.is_empty() {
            if self.awaited.is_empty() {
                ThreadStatus::Idle
            } else if self.awaited.values().any(|needs_user| *needs_user) {
                ThreadStatus::Waiting
            } else {
                ThreadStatus::Running
            }
        } else if self.open.values().any(|e| e.status == EntryStatus::Waiting) {
            ThreadStatus::Waiting
        } else {
            ThreadStatus::Running
        }
    }

    /// Tells Dar when the status changed.
    fn status(&mut self) {
        if !self.awaited.is_empty() {
            let run = self.tasks();
            self.awaited.retain(|task, _| run.contains(task));
        }
        let status = self.current();
        *self.active.lock().expect("active") = status.active();
        if status != self.told {
            self.told = status;
            self.report();
        }
    }

    fn report(&self) {
        let state = RunnerState {
            status: self.current(),
            outcome: self.outcome,
            context: self.context,
            workspace: self.workspace.clone(),
            sessions: self.sessions.clone(),
        };
        self.host.outbox.put(&self.id, ThreadChange::State(state));
    }

    fn report_with(&mut self, workspace: &Workspace) {
        self.workspace = Some(workspace.clone());
        self.report();
    }
}

/// Tells the agent to go on, once Dar knows that it starts anew.
async fn go_on(host: Arc<Host>, thread_id: String, content: String) {
    let origin = Origin::Agent {
        thread_id: thread_id.clone(),
        title: "this one".into(),
        quiet: true,
    };
    let message_id = uuid();
    for _ in 0..60 {
        tokio::time::sleep(Duration::from_millis(500)).await;
        if host.outbox.threads().contains(&thread_id) {
            continue;
        }
        let news = Ask::News {
            message_id: message_id.clone(),
            content: content.clone(),
            origin: origin.clone(),
        };
        if host.ask(&thread_id, news).await.is_ok() {
            return;
        }
    }
}

async fn next_line(agent: &mut Option<Agent>) -> Option<serde_json::Value> {
    match agent {
        Some(agent) => agent.program.lines.recv().await,
        None => std::future::pending().await,
    }
}

/// An entry without the values the user gave in private: an agent may print one by mistake.
fn hidden(body: Body, secrets: &[String]) -> Body {
    if secrets.is_empty() {
        return body;
    }
    let plain = serde_json::to_string(&body).expect("body");
    let mut text = plain.clone();
    for secret in secrets.iter().filter(|s| s.trim().len() >= 4) {
        let quoted = serde_json::to_string(secret.trim()).expect("text");
        text = text.replace(
            &quoted[1..quoted.len() - 1],
            "\u{2022}\u{2022}\u{2022}\u{2022}",
        );
    }
    if text == plain {
        return body;
    }
    // A value that is part of the form itself, such as "text", stays.
    serde_json::from_str(&text).unwrap_or(body)
}

/// Keeps an entry within what Dar stores.
fn limit(entry: &mut Entry) {
    let mut max = MAX_TEXT_BYTES;
    loop {
        cut(&mut entry.body, max);
        let size = serde_json::to_string(entry).map_or(0, |s| s.len());
        // Escaped characters can make a short text long.
        if size <= MAX_ENTRY_BYTES || max < 1024 {
            return;
        }
        max /= 2;
    }
}

fn cut(body: &mut Body, max: usize) {
    let start = |text: &mut String, max: usize| {
        if text.len() > max {
            *text = format!("{}\n…", head(text, max));
        }
    };
    match body {
        Body::Text { text } | Body::Reasoning { text } | Body::Plan { text } => {
            start(text, max);
        }
        Body::Command {
            command,
            output,
            truncated,
            ..
        } => {
            start(command, max / 4);
            if output.len() > max {
                *output = tail(output, max).to_owned();
                *truncated = true;
            }
        }
        Body::Tool {
            summary,
            input,
            output,
            ..
        } => {
            *summary = one_line(summary);
            start(input, max / 4);
            start(output, max / 2);
        }
        Body::Agent {
            prompt, summary, ..
        } => {
            start(prompt, max / 4);
            start(summary, max / 2);
        }
        Body::Approval { detail, .. } => start(detail, max / 2),
        Body::Edit { files } => {
            files.truncate(500);
            if max < MAX_TEXT_BYTES {
                for file in files {
                    file.diff.truncate(head(&file.diff, max / 8).len());
                }
            }
        }
        _ => {}
    }
}

/// Only IDs name files.
pub fn valid(message: &Message) -> bool {
    is_id(&message.thread_id) && is_id(&message.id) && message.settings.valid()
}

#[cfg(test)]
#[path = "thread_tests.rs"]
pub mod tests;
