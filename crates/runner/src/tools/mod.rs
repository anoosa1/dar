//! Tools of Dar for the agents: an MCP server on a private socket. An agent starts
//! `dar-runner tools`, which only passes lines on. The socket needs no password: a caller belongs
//! to the thread whose agent it descends from, so no agent can speak for another thread.

use std::fs::File;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use dar_agent_protocol::{ApprovalKind, Ask, Failure, Provider, is_id};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{mpsc, oneshot};

use crate::host::Host;
use crate::state::{Result, fail, failure, private_folder, uuid};
use crate::thread::{About, Leave, Order};

mod delegate;
mod forge;
mod outputs;
mod pages;
mod projects;
mod threads;
mod time;
mod user;

pub use outputs::Outputs;

pub const SERVER: &str = "dar";

const INSTRUCTIONS: &str = "\
Tools of Dar, the app this conversation is in. Its user may read it from another device. They are \
those of T3 Code under the same names: other agents and threads, projects and worktrees, \
schedules, the shared browser, pages shown in the conversation, private values, pull requests and \
issues.";

/// The tools with their arguments. Names, words and arguments are those of T3 Code as far as Dar
/// can do the same; its license is in `docs/licenses/t3code.txt`.
const LIST: &str = include_str!("list.json");

/// The list as agents get it.
static TOOLS: LazyLock<Vec<Value>> = LazyLock::new(|| {
    let list: Vec<Value> = serde_json::from_str(LIST).expect("list.json");
    list.into_iter()
        .map(|tool| {
            let mut shown = json!({
                "name": tool["name"], "description": tool["description"],
                "inputSchema": {
                    "type": "object", "properties": tool["properties"],
                    "required": tool["required"], "additionalProperties": false,
                },
                // Claude Code lets a plan use only tools that change nothing.
                "annotations": {
                    "readOnlyHint": tool["readOnly"] == true,
                    "destructiveHint": tool["destructive"] == true,
                },
            });
            if tool["alwaysLoad"] == true {
                shown["_meta"] = json!({ "anthropic/alwaysLoad": true });
            }
            shown
        })
        .collect()
});

#[cfg(test)]
pub fn names() -> Vec<String> {
    TOOLS
        .iter()
        .filter_map(|t| t["name"].as_str().map(str::to_owned))
        .collect()
}

/// How an agent starts the passing on.
#[derive(Clone)]
pub struct Tools {
    pub program: PathBuf,
    pub socket: PathBuf,
}

impl Tools {
    pub fn args(&self) -> Vec<String> {
        vec!["tools".into(), self.socket.to_string_lossy().into_owned()]
    }

    /// A command that tells a subagent of Claude Code what it needs to know.
    pub fn subagent_hook(&self) -> String {
        let program = self.program.to_string_lossy().replace('\'', r"'\''");
        format!("'{program}' subagent-start")
    }
}

/// A socket's address may only have 108 bytes. Through its open folder it is always short.
fn near(path: &Path) -> std::io::Result<(File, PathBuf)> {
    let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(std::io::ErrorKind::InvalidInput.into());
    };
    let folder = File::open(folder)?;
    let near = Path::new("/proc/self/fd").join(folder.as_raw_fd().to_string());
    Ok((folder, near.join(name)))
}

/// `dar-runner tools <socket>`: standard input and output of an agent, and the runner.
pub async fn pass_on(socket: &str) -> std::result::Result<(), String> {
    let absent = |e| format!("dar-runner does not run: {e}");
    let (_folder, near) = near(Path::new(socket)).map_err(absent)?;
    let stream = UnixStream::connect(near).await.map_err(absent)?;
    let (mut from, mut to) = stream.into_split();
    let (mut input, mut output) = (tokio::io::stdin(), tokio::io::stdout());
    tokio::select! {
        r = tokio::io::copy(&mut input, &mut to) => r,
        r = tokio::io::copy(&mut from, &mut output) => r,
    }
    .map(|_| ())
    .map_err(|e| e.to_string())
}

/// Opens the socket for agents.
pub fn listen(host: &Arc<Host>) -> std::io::Result<()> {
    accept(host, &host.tools.socket, |host, pid, stream| {
        if let Some(thread_id) = thread_of(&host, pid) {
            tokio::spawn(serve(host, thread_id, stream));
        }
    })
}

/// Opens a private socket, and hands every connection on with the process that made it. It
/// works until the runner ends.
pub fn accept(
    host: &Arc<Host>,
    path: &Path,
    on_connection: impl Fn(Arc<Host>, i32, UnixStream) + Send + 'static,
) -> std::io::Result<()> {
    if let Some(folder) = path.parent() {
        private_folder(folder)?;
    }
    let _ = std::fs::remove_file(path);
    let (_folder, near) = near(path)?;
    let listener = UnixListener::bind(near)?;
    let host = Arc::downgrade(host);
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let Some(host) = host.upgrade() else { return };
            let pid = stream.peer_cred().ok().and_then(|c| c.pid());
            if let Some(pid) = pid {
                on_connection(host, pid, stream);
            }
        }
    });
    Ok(())
}

/// The thread whose agent program started this process, directly or not.
pub fn thread_of(host: &Host, mut pid: i32) -> Option<String> {
    let programs = host.programs.lock().expect("programs");
    for _ in 0..64 {
        if pid <= 1 {
            return None;
        }
        if let Some(thread_id) = programs.get(&pid.cast_unsigned()) {
            return Some(thread_id.clone());
        }
        pid = parent(pid)?;
    }
    None
}

fn parent(pid: i32) -> Option<i32> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // The name in brackets can contain anything.
    let (_, rest) = stat.rsplit_once(')')?;
    rest.split_whitespace().nth(1)?.parse().ok()
}

async fn serve(host: Arc<Host>, thread_id: String, stream: UnixStream) {
    let (from, mut to) = stream.into_split();
    let mut lines = BufReader::new(from).lines();
    let (send, mut answers) = mpsc::unbounded_channel::<Value>();
    let writing = tokio::spawn(async move {
        while let Some(answer) = answers.recv().await {
            if to
                .write_all(format!("{answer}\n").as_bytes())
                .await
                .is_err()
            {
                return;
            }
        }
    });
    while let Ok(Some(line)) = lines.next_line().await {
        let Ok(call) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let id = call["id"].clone();
        let Some(method) = call["method"].as_str().filter(|_| !id.is_null()) else {
            continue;
        };
        let params = &call["params"];
        let result = match method {
            "initialize" => json!({
                "protocolVersion": params["protocolVersion"].as_str().unwrap_or("2025-06-18"),
                "capabilities": { "tools": {} },
                "serverInfo": { "name": SERVER, "title": "Dar", "version": env!("CARGO_PKG_VERSION") },
                "instructions": INSTRUCTIONS,
            }),
            "ping" => json!({}),
            "tools/list" => json!({ "tools": *TOOLS }),
            "tools/call" => {
                // The user may take a while to answer one; others go on.
                let (host, thread_id, send) = (host.clone(), thread_id.clone(), send.clone());
                let params = params.clone();
                tokio::spawn(async move {
                    let call = Call::new(host, thread_id, &params);
                    let result = match call.run().await {
                        Ok(answer) => answer.shown(),
                        Err(e) => json!({
                            "content": [{ "type": "text", "text": words(&e) }], "isError": true,
                        }),
                    };
                    let _ = send.send(json!({ "jsonrpc": "2.0", "id": id, "result": result }));
                });
                continue;
            }
            _ => {
                let error = json!({ "code": -32601, "message": "Not supported." });
                let _ = send.send(json!({ "jsonrpc": "2.0", "id": id, "error": error }));
                continue;
            }
        };
        let _ = send.send(json!({ "jsonrpc": "2.0", "id": id, "result": result }));
    }
    drop(send);
    let _ = writing.await;
}

/// What an agent reads when something did not work.
fn words(error: &Failure) -> String {
    let known = match error.code.as_str() {
        "forbidden" => {
            "This thread may not do that: it has less access than the other one, or is part of its work."
        }
        "quotaExceeded" => "There are too many already. Wait until some have ended.",
        "notFound" => "There is no such thing on this PC.",
        "conflict" => "That is in the way of something else. Look how it is now.",
        "invalidInput" => "Something in these arguments cannot be used.",
        _ => "",
    };
    match (error.message.as_str(), known) {
        ("", "") => format!("It did not work ({}).", error.code),
        ("", known) => known.into(),
        (message, _) => message.into(),
    }
}

/// What a tool answers.
struct Answer {
    value: Value,
    /// A picture in Base64, and its type.
    picture: Option<(String, &'static str)>,
}

impl From<Value> for Answer {
    fn from(value: Value) -> Self {
        Self {
            value,
            picture: None,
        }
    }
}

impl Answer {
    fn shown(self) -> Value {
        let text = match self.value {
            Value::String(text) => text,
            other => other.to_string(),
        };
        let mut content = vec![json!({ "type": "text", "text": text })];
        content.extend(
            self.picture
                .map(|(data, kind)| json!({ "type": "image", "data": data, "mimeType": kind })),
        );
        json!({ "content": content, "isError": false })
    }
}

type Done = Result<Answer>;

/// One use of a tool.
struct Call {
    host: Arc<Host>,
    thread_id: String,
    name: String,
    args: Args,
}

impl Call {
    fn new(host: Arc<Host>, thread_id: String, params: &Value) -> Self {
        Self {
            host,
            thread_id,
            name: params["name"].as_str().unwrap_or_default().to_owned(),
            args: Args(params["arguments"].clone()),
        }
    }

    async fn run(&self) -> Done {
        match self.name.as_str() {
            "orchestrator_capabilities" | "delegate_task" | "task_status" | "task_cancel" => {
                delegate::run(self).await
            }
            "schedule_task"
            | "list_scheduled_tasks"
            | "delete_scheduled_task"
            | "run_scheduled_task_now" => time::run(self).await,
            "background_wait" | "request_secret" | "send_to_user" | "submit_output" => {
                user::run(self).await
            }
            "create_threads" | "queue" | "pending_request" => threads::run(self).await,
            name if name.starts_with("thread_") => threads::run(self).await,
            name if name.starts_with("project_") || name.starts_with("worktree_") => {
                projects::run(self).await
            }
            name if name.starts_with("preview_") || name.starts_with("html_") => {
                pages::run(self).await
            }
            _ => forge::run(self).await,
        }
    }

    fn unknown(&self) -> Done {
        fail(
            "invalidInput",
            format!(
                "There is no tool {}.",
                dar_agent_protocol::head(&self.name, 80)
            ),
        )
    }

    async fn ask(&self, ask: Ask) -> Result<Value> {
        self.host.ask(&self.thread_id, ask).await
    }

    /// The thread the tool is about: this one when none is named.
    fn thread(&self, name: &str) -> Result<String> {
        match self.args.text(name) {
            None => Ok(self.thread_id.clone()),
            Some(id) => {
                let id = id.to_lowercase();
                match is_id(&id) {
                    true => Ok(id),
                    false => fail("invalidInput", format!("{name} is not a thread's ID.")),
                }
            }
        }
    }

    fn named_thread(&self, name: &str) -> Result<String> {
        self.args.needed(name)?;
        self.thread(name)
    }

    /// The ID for something new. The same request made again gets the same one.
    fn id(&self, what: &str) -> String {
        let Some(key) = self.args.text("clientRequestId") else {
            return uuid();
        };
        let hash = Sha256::digest(format!("{}\n{}\n{what}\n{key}", self.thread_id, self.name));
        let hex: String = hash.iter().take(16).map(|b| format!("{b:02x}")).collect();
        format!(
            "{}-{}-4{}-8{}-{}",
            &hex[..8],
            &hex[8..12],
            &hex[13..16],
            &hex[17..20],
            &hex[20..32]
        )
    }

    async fn about(&self) -> Result<About> {
        let (answer, told) = oneshot::channel();
        self.order(Order::About(answer));
        told.await
            .map_err(|_| failure("conflict", "This thread does not work any more."))
    }

    fn order(&self, order: Order) {
        self.host.threads.order(&self.host, &self.thread_id, order);
    }

    /// Changes that are not part of making a plan.
    async fn changes(&self) -> Result<About> {
        let about = self.about().await?;
        match about.settings.plan {
            true => fail(
                "denied",
                "This thread only makes a plan at the moment. Put it in the plan.",
            ),
            false => Ok(about),
        }
    }

    /// Asks the user, unless the thread has full access or they allowed the same before.
    async fn leave(
        &self,
        what: ApprovalKind,
        title: String,
        detail: String,
        same: String,
    ) -> Result<()> {
        let (answer, allowed) = oneshot::channel();
        let no = format!("The user did not allow it: {title}.");
        self.order(Order::AskLeave(Box::new(Leave {
            what,
            title,
            detail,
            same: Some(same),
            answer,
        })));
        allowed.await.map_err(|_| failure("denied", no))
    }

    /// Something of Dar as agents see it: with links to threads, and times in words.
    fn seen(&self, mut value: Value) -> Value {
        see(&mut value, &self.host.account.server);
        value
    }
}

fn see(value: &mut Value, server: &str) {
    match value {
        Value::Array(items) => items.iter_mut().for_each(|v| see(v, server)),
        Value::Object(fields) => {
            for (name, field) in fields.iter_mut() {
                match field.as_f64() {
                    Some(at) if name.ends_with("At") || name == "snoozedUntil" => {
                        *field = json!(time::words(at));
                    }
                    _ => see(field, server),
                }
            }
            let link = {
                let text = |name: &str| fields.get(name).and_then(Value::as_str);
                match (text("threadId"), text("projectId"), text("title")) {
                    (Some(id), Some(project), Some(title)) => {
                        let title: String =
                            title.chars().filter(|c| !"[]\n".contains(*c)).collect();
                        Some(format!(
                            "[{title}]({server}/agent?project={project}&thread={id})"
                        ))
                    }
                    _ => None,
                }
            };
            if let Some(link) = link {
                fields.insert("link".into(), json!(link));
            }
        }
        _ => {}
    }
}

/// What an agent gave a tool. Nothing in it can be relied on.
struct Args(Value);

impl Args {
    fn text(&self, name: &str) -> Option<String> {
        let text = self.0[name].as_str()?.trim();
        (!text.is_empty()).then(|| text.to_owned())
    }

    fn needed(&self, name: &str) -> Result<String> {
        self.text(name)
            .map_or_else(|| fail("invalidInput", format!("{name} is missing.")), Ok)
    }

    fn is(&self, name: &str) -> bool {
        self.maybe(name) == Some(true)
    }

    fn maybe(&self, name: &str) -> Option<bool> {
        self.0[name].as_bool()
    }

    fn number(&self, name: &str) -> Option<f64> {
        self.0[name].as_f64().filter(|n| n.is_finite())
    }

    fn count(&self, name: &str) -> Option<u32> {
        self.0[name].as_u64().and_then(|n| u32::try_from(n).ok())
    }

    fn texts(&self, name: &str) -> Vec<String> {
        let list = crate::dialect::list(&self.0[name]).filter_map(Value::as_str);
        list.map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_owned)
            .collect()
    }

    /// Fields inside of a field. Some models write them as a text.
    fn inside(&self, name: &str) -> Option<Self> {
        match &self.0[name] {
            Value::Object(fields) => Some(Self(Value::Object(fields.clone()))),
            Value::String(text) => serde_json::from_str(text)
                .ok()
                .filter(Value::is_object)
                .map(Self),
            _ => None,
        }
    }

    /// One of the words that a type knows.
    fn one<T: DeserializeOwned>(&self, name: &str) -> Result<Option<T>> {
        let Some(word) = self.text(name) else {
            return Ok(None);
        };
        serde_json::from_value(json!(word))
            .map(Some)
            .map_err(|_| failure("invalidInput", format!("{name} cannot be {word}.")))
    }

    fn within(&self, default: u64, most: u64) -> Duration {
        let ms = self
            .number("timeoutMs")
            .map_or(default, |n| n.max(0.0) as u64);
        Duration::from_millis(ms.min(most))
    }
}

/// The model an agent named: its ID, what is known about it, and the chosen effort.
struct Chosen {
    model: String,
    effort: Option<String>,
}

/// Finds a model by its agent, ID or name. Without a name it is the agent's default, or the
/// asking thread's own, which Dar puts in for an empty text.
fn chosen(
    host: &Host,
    provider: Option<String>,
    model: Option<String>,
    options: Option<&Args>,
) -> Result<Chosen> {
    let effort = options.and_then(|o| {
        let names = ["effort", "reasoningEffort", "reasoning_effort", "variant"];
        names.iter().find_map(|n| o.text(n))
    });
    let provider = match provider {
        None => None,
        Some(name) => {
            let id = name.trim_end_matches("Agent").to_lowercase();
            let known = Provider::from_id(&id).or(match id.as_str() {
                "claude-code" => Some(Provider::Claude),
                "gemini" | "agy" => Some(Provider::Antigravity),
                _ => None,
            });
            match known {
                Some(provider) => Some(provider),
                None => {
                    return fail(
                        "invalidInput",
                        format!("There is no provider {name}. See orchestrator_capabilities."),
                    );
                }
            }
        }
    };
    if model.is_none() && provider.is_none() {
        return Ok(Chosen {
            model: String::new(),
            effort,
        });
    }
    let known = host.providers.known();
    let ready: Vec<_> = known
        .iter()
        .filter(|p| p.ready && provider.is_none_or(|own| own.id() == p.id))
        .collect();
    let mut models = ready.iter().flat_map(|p| &p.models);
    let found = match &model {
        None => {
            let first = models.clone().find(|m| m.is_default);
            first.or_else(|| models.next())
        }
        Some(wanted) => {
            let plain = |id: &str| id.rsplit_once('/').map_or(id, |(_, n)| n).to_lowercase();
            let bare = plain(wanted);
            models.clone().find(|m| m.id == *wanted).or_else(|| {
                models
                    .filter(|m| m.name.eq_ignore_ascii_case(wanted) || plain(&m.id) == bare)
                    .min_by_key(|m| Provider::of(&m.id))
            })
        }
    };
    let Some(found) = found else {
        let wanted = model.or(provider.map(|p| p.name().to_owned()));
        return fail(
            "notFound",
            format!(
                "{} is not available on this PC. See orchestrator_capabilities.",
                wanted.unwrap_or_default()
            ),
        );
    };
    if let Some(effort) = &effort
        && !found.efforts.contains(effort)
    {
        return fail(
            "invalidInput",
            format!(
                "{} has these efforts: {}.",
                found.id,
                found.efforts.join(", ")
            ),
        );
    }
    Ok(Chosen {
        model: found.id.clone(),
        effort: effort.or(found.default_effort.clone()),
    })
}

#[cfg(test)]
mod tests;
