//! Codex's `app-server`: JSON-RPC, one message per line.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use dar_agent_protocol::{
    ApprovalKind, Body, Change, Context, Decision, EntryStatus, FileEdit, Outcome, Permission,
    Question, QuestionOption, Reply, Settings, Todo, TodoState, Usage,
};
use serde_json::{Value, json};

use crate::dialect::*;
use crate::instructions;
use crate::state::uuid;
use crate::tools::{self, Tools};

/// What an answer of the server belongs to.
enum Call {
    Initialize,
    Open,
    Turn(String),
    Steer(Box<Say>),
    Other,
}

enum Ask {
    /// A command or an edit: one decision.
    Decision,
    /// More access for the rest of the turn or session.
    Access(Value),
    Questions,
    Tool,
}

struct Waiting {
    request: Value,
    ask: Ask,
    body: Body,
}

struct Item {
    entry: String,
    parent: Option<String>,
    body: Body,
    done: bool,
}

pub struct Codex {
    work: PathBuf,
    /// Folders outside the workspace that Git needs to write to.
    git: Vec<PathBuf>,
    settings: Settings,
    /// The conversation to continue, then the open one.
    thread: Option<String>,
    open: bool,
    /// Said before the conversation was open.
    early: Vec<Say>,
    turn: Option<String>,
    calls: HashMap<u64, Call>,
    next: u64,
    items: HashMap<String, Item>,
    /// Entries of subagents, by their conversation.
    agents: HashMap<String, String>,
    waiting: HashMap<String, Waiting>,
    todos: Option<(String, Body)>,
    usage: Usage,
    error: String,
}

/// The command line. Tools of Dar need no approval: Dar itself keeps them within the thread's
/// access. The user may take long to answer one.
pub fn args(tools: &Tools) -> Vec<String> {
    let name = format!("mcp_servers.{}", tools::SERVER);
    let options = [
        format!("{name}.command={}", json!(tools.program)),
        format!("{name}.args={}", json!(tools.args())),
        format!("{name}.tool_timeout_sec=86400"),
        format!("{name}.default_tools_approval_mode=\"approve\""),
    ];
    let options = options.into_iter().flat_map(|o| ["-c".to_owned(), o]);
    options.chain(["app-server".to_owned()]).collect()
}

impl Codex {
    pub fn new(work: &Path, settings: &Settings, session: Option<&str>, git: &[PathBuf]) -> Self {
        Self {
            work: work.to_owned(),
            git: git.to_vec(),
            settings: settings.clone(),
            thread: session.map(str::to_owned),
            open: false,
            early: Vec::new(),
            turn: None,
            calls: HashMap::new(),
            next: 1,
            items: HashMap::new(),
            agents: HashMap::new(),
            waiting: HashMap::new(),
            todos: None,
            usage: Usage::default(),
            error: String::new(),
        }
    }

    fn call(&mut self, method: &str, params: Value, call: Call, out: &mut Out) {
        let id = self.next;
        self.next += 1;
        self.calls.insert(id, call);
        out.line(json!({ "id": id, "method": method, "params": params }));
    }

    fn policy(settings: &Settings) -> &'static str {
        match settings.permission {
            Permission::Supervised | Permission::Edits => "untrusted",
            Permission::Workspace => "on-request",
            Permission::Full => "never",
        }
    }

    fn sandbox(&self, settings: &Settings) -> Value {
        match settings.permission {
            _ if settings.plan => json!({ "type": "readOnly" }),
            Permission::Supervised => json!({ "type": "readOnly" }),
            Permission::Edits | Permission::Workspace => {
                json!({ "type": "workspaceWrite", "writableRoots": self.git, "networkAccess": false })
            }
            Permission::Full => json!({ "type": "dangerFullAccess" }),
        }
    }

    fn input(say: &Say) -> Vec<Value> {
        let mut input = vec![json!({ "type": "text", "text": say.text })];
        for image in &say.images {
            input.push(json!({ "type": "localImage", "path": image.path }));
        }
        input
    }

    fn turn(&mut self, say: Say, out: &mut Out) {
        self.error.clear();
        self.usage = Usage::default();
        self.settings = say.settings.clone();
        let s = &say.settings;
        let mut params = json!({
            "threadId": self.thread, "input": Self::input(&say), "model": s.model,
            "approvalPolicy": Self::policy(s), "sandboxPolicy": self.sandbox(s),
            "summary": "auto",
        });
        if let Some(effort) = &s.effort {
            params["effort"] = json!(effort);
        }
        // Plan mode stays on until another mode is asked for.
        params["collaborationMode"] = json!({
            "mode": if s.plan { "plan" } else { "default" },
            "settings": { "model": s.model, "reasoning_effort": s.effort, "developer_instructions": null },
        });
        // Not among the mode's instructions, which those of the model would replace.
        params["additionalContext"] = instructions::codex(s)
            .into_iter()
            .map(|(name, text)| {
                let part = json!({ "kind": "application", "value": text });
                (name.to_owned(), part)
            })
            .collect::<serde_json::Map<_, _>>()
            .into();
        self.call("turn/start", params, Call::Turn(say.id), out);
    }

    fn opened(&mut self, result: &Value, out: &mut Out) {
        self.open = true;
        self.thread = some_text(&result["thread"], "id").or(self.thread.take());
        out.event(Event::Session(self.thread.clone()));
        for say in std::mem::take(&mut self.early) {
            self.say(say, out);
        }
    }

    fn answered(&mut self, line: &Value, out: &mut Out) {
        let Some(call) = line["id"].as_u64().and_then(|id| self.calls.remove(&id)) else {
            return;
        };
        let error = line.get("error").map(|e| text(e, "message"));
        match (call, error) {
            (Call::Initialize, None) => {
                out.line(json!({ "method": "initialized", "params": {} }));
                let mut params = json!({
                    "cwd": self.work, "model": self.settings.model,
                    "approvalPolicy": Self::policy(&self.settings),
                    "sandbox": match self.settings.permission {
                        Permission::Supervised => "read-only",
                        Permission::Edits | Permission::Workspace => "workspace-write",
                        Permission::Full => "danger-full-access",
                    },
                });
                let method = match &self.thread {
                    Some(thread) => {
                        params["threadId"] = json!(thread);
                        params["excludeTurns"] = json!(true);
                        "thread/resume"
                    }
                    None => "thread/start",
                };
                self.call(method, params, Call::Open, out);
            }
            (Call::Open, None) => self.opened(&line["result"], out),
            (Call::Open, Some(error)) if self.thread.is_some() => {
                out.event(Event::Session(None));
                self.fail(
                    format!(
                        "Codex no longer has this conversation. Send the message again to \
                         continue in a new one. ({error})"
                    ),
                    out,
                );
            }
            (Call::Initialize | Call::Open | Call::Turn(_), Some(error)) => self.fail(error, out),
            (Call::Turn(message), None) => {
                self.turn = some_text(&line["result"]["turn"], "id").or(self.turn.take());
                out.event(Event::Began {
                    message: Some(message),
                });
            }
            (Call::Steer(say), None) => out.event(Event::Began {
                message: Some(say.id),
            }),
            // The turn ended first, or cannot be joined: the message starts the next one.
            (Call::Steer(say), Some(_)) => {
                if self.turn.is_some() {
                    self.early.push(*say);
                } else {
                    self.turn(*say, out);
                }
            }
            (Call::Other, _) => {}
        }
    }

    fn fail(&mut self, error: String, out: &mut Out) {
        self.early.clear();
        out.event(Event::Began { message: None });
        out.event(Event::Ended {
            outcome: Outcome::Failed,
            error,
            usage: None,
        });
    }

    /// The entry of the subagent whose conversation a notification is about.
    fn parent(&self, params: &Value) -> Option<String> {
        let thread = params["threadId"].as_str()?;
        if self.thread.as_deref() == Some(thread) {
            return None;
        }
        self.agents.get(thread).cloned()
    }

    fn is_own(&self, params: &Value) -> bool {
        params["threadId"].as_str() == self.thread.as_deref()
    }

    fn item(&mut self, params: &Value, done: bool, out: &mut Out) {
        let own = self.is_own(params);
        let parent = self.parent(params);
        if !own && parent.is_none() {
            return;
        }
        let item = &params["item"];
        let id = text(item, "id");
        let kind = text(item, "type");
        match kind.as_str() {
            "contextCompaction" if done => {
                let text = "Earlier messages were summarized to make room.".into();
                out.entry(&uuid(), None, EntryStatus::Completed, Body::Notice { text });
                return;
            }
            "collabAgentToolCall" => {
                self.agent(item, done, out);
                return;
            }
            _ => {}
        }
        let old = self.items.get(&id).map(|i| i.body.clone());
        let Some(body) = self.item_body(&kind, item, old) else {
            return;
        };
        // An empty text is only announced.
        let empty = matches!(&body, Body::Text { text } | Body::Reasoning { text } | Body::Plan { text } if text.trim().is_empty());
        let status = match item["status"].as_str() {
            Some("failed") => EntryStatus::Failed,
            Some("declined" | "interrupted") => EntryStatus::Cancelled,
            _ if done => EntryStatus::Completed,
            _ => EntryStatus::Running,
        };
        let known = self.items.entry(id).or_insert_with(|| Item {
            entry: uuid(),
            parent,
            body: body.clone(),
            done,
        });
        known.body = body;
        known.done = done;
        if !empty {
            out.entry(
                &known.entry,
                known.parent.as_deref(),
                status,
                known.body.clone(),
            );
        }
    }

    fn item_body(&self, kind: &str, item: &Value, old: Option<Body>) -> Option<Body> {
        Some(match kind {
            "agentMessage" => Body::Text {
                text: text(item, "text"),
            },
            "plan" => Body::Plan {
                text: text(item, "text"),
            },
            "reasoning" => {
                let parts = item["summary"].as_array().into_iter().flatten();
                let parts: Vec<&str> = parts.filter_map(Value::as_str).collect();
                match (parts.is_empty(), old) {
                    (true, Some(old)) => old,
                    _ => Body::Reasoning {
                        text: parts.join("\n\n"),
                    },
                }
            }
            "commandExecution" => Body::Command {
                command: plain_command(&text(item, "command")),
                description: None,
                output: some_text(item, "aggregatedOutput")
                    .or(match old {
                        Some(Body::Command { output, .. }) => Some(output),
                        _ => None,
                    })
                    .unwrap_or_default(),
                truncated: false,
                exit_code: item["exitCode"].as_i64(),
                background: false,
            },
            "fileChange" => Body::Edit {
                files: self.files(&item["changes"]),
            },
            "mcpToolCall" | "dynamicToolCall" => Body::Tool {
                name: text(item, "tool"),
                server: some_text(item, "server").or(some_text(item, "namespace")),
                summary: String::new(),
                input: pretty(&item["arguments"]),
                output: some_text(&item["error"], "message").unwrap_or_else(|| {
                    let parts = item["result"]["content"]
                        .as_array()
                        .or(item["contentItems"].as_array());
                    let parts = parts.into_iter().flatten();
                    let parts: Vec<&str> = parts.filter_map(|p| p["text"].as_str()).collect();
                    parts.join("\n")
                }),
            },
            "webSearch" => Body::Tool {
                name: "Web search".into(),
                server: None,
                summary: some_text(item, "query")
                    .or(some_text(&item["action"], "query"))
                    .or(some_text(&item["action"], "url"))
                    .unwrap_or_default(),
                input: String::new(),
                output: String::new(),
            },
            "imageView" => Body::Tool {
                name: "View image".into(),
                server: None,
                summary: relative(&self.work, &text(item, "path")),
                input: String::new(),
                output: String::new(),
            },
            _ => return None,
        })
    }

    /// Codex names its subagents by their conversations.
    fn agent(&mut self, item: &Value, done: bool, out: &mut Out) {
        if item["tool"] == "spawnAgent" {
            let id = text(item, "id");
            let prompt = text(item, "prompt");
            let known = self.items.entry(id).or_insert_with(|| Item {
                entry: uuid(),
                parent: None,
                body: Body::Agent {
                    name: one_line(&prompt),
                    prompt,
                    summary: String::new(),
                    activity: String::new(),
                },
                done: false,
            });
            for thread in item["receiverThreadIds"].as_array().into_iter().flatten() {
                if let Some(thread) = thread.as_str() {
                    self.agents.insert(thread.into(), known.entry.clone());
                }
            }
            let status = if done && item["status"] == "failed" {
                known.done = true;
                EntryStatus::Failed
            } else {
                EntryStatus::Running
            };
            out.entry(&known.entry, None, status, known.body.clone());
        }
        // Any later call reports how the agents are doing.
        for (thread, state) in item["agentsStates"].as_object().into_iter().flatten() {
            let Some(entry) = self.agents.get(thread) else {
                continue;
            };
            let status = match state["status"].as_str() {
                Some("completed" | "shutdown") => EntryStatus::Completed,
                Some("errored" | "notFound") => EntryStatus::Failed,
                Some("interrupted") => EntryStatus::Cancelled,
                _ => continue,
            };
            let found = self
                .items
                .values_mut()
                .find(|i| i.entry == *entry && !i.done);
            if let Some(known) = found {
                known.done = true;
                if let Body::Agent { summary, .. } = &mut known.body {
                    *summary = text(state, "message");
                }
                out.entry(&known.entry, None, status, known.body.clone());
            }
        }
    }

    fn files(&self, changes: &Value) -> Vec<FileEdit> {
        let mut files: Vec<FileEdit> = changes
            .as_array()
            .into_iter()
            .flatten()
            .map(|c| {
                let path = relative(&self.work, c["path"].as_str().unwrap_or_default());
                let diff = text(c, "diff");
                match c["kind"]["type"].as_str() {
                    Some("add") => file_edit(path, Change::Added, whole_file(Change::Added, &diff)),
                    Some("delete") => {
                        file_edit(path, Change::Deleted, whole_file(Change::Deleted, &diff))
                    }
                    _ => {
                        let start = diff.find("@@").unwrap_or(0);
                        file_edit(path, Change::Modified, diff[start..].to_owned())
                    }
                }
            })
            .collect();
        limit_diffs(&mut files);
        files
    }

    /// More text for an item, which may not have started.
    fn grow(&mut self, params: &Value, new: Body, out: &mut Out) {
        let own = self.is_own(params);
        let parent = self.parent(params);
        if !own && parent.is_none() {
            return;
        }
        let more = text(params, "delta");
        let item = self
            .items
            .entry(text(params, "itemId"))
            .or_insert_with(|| Item {
                entry: uuid(),
                parent,
                body: new,
                done: false,
            });
        match &mut item.body {
            Body::Text { text } | Body::Reasoning { text } | Body::Plan { text } => {
                text.push_str(&more);
            }
            Body::Command { output, .. } => output.push_str(&more),
            _ => return,
        }
        out.entry(
            &item.entry,
            item.parent.as_deref(),
            EntryStatus::Running,
            item.body.clone(),
        );
    }

    fn notified(&mut self, method: &str, params: &Value, out: &mut Out) {
        let empty = String::new;
        match method {
            "turn/started" if self.is_own(params) => {
                let id = some_text(&params["turn"], "id");
                if self.turn.is_none() {
                    self.turn = id;
                    out.event(Event::Began { message: None });
                }
            }
            "item/started" => self.item(params, false, out),
            "item/completed" => self.item(params, true, out),
            "item/agentMessage/delta" => self.grow(params, Body::Text { text: empty() }, out),
            "item/plan/delta" => {
                self.grow(params, Body::Plan { text: empty() }, out);
            }
            "item/reasoning/summaryTextDelta" => {
                self.grow(params, Body::Reasoning { text: empty() }, out);
            }
            "item/reasoning/summaryPartAdded" => {
                let item = self.items.get_mut(&text(params, "itemId"));
                if let Some(Body::Reasoning { text }) = item.map(|i| &mut i.body)
                    && !text.is_empty()
                {
                    text.push_str("\n\n");
                }
            }
            "item/commandExecution/outputDelta" => {
                let id = text(params, "itemId");
                if self.items.contains_key(&id) {
                    self.grow(params, Body::Text { text: empty() }, out);
                }
            }
            "item/fileChange/patchUpdated" => {
                let files = self.files(&params["changes"]);
                if let Some(item) = self.items.get_mut(&text(params, "itemId")) {
                    item.body = Body::Edit { files };
                    let parent = item.parent.as_deref();
                    out.entry(&item.entry, parent, EntryStatus::Running, item.body.clone());
                }
            }
            "turn/plan/updated" if self.is_own(params) => {
                let steps = params["plan"].as_array().into_iter().flatten();
                let items: Vec<Todo> = steps
                    .map(|s| Todo {
                        text: text(s, "step"),
                        state: match s["status"].as_str() {
                            Some("completed") => TodoState::Done,
                            Some("inProgress") => TodoState::Active,
                            _ => TodoState::Pending,
                        },
                    })
                    .collect();
                let body = Body::Todos { items };
                let entry = self.todos.get_or_insert_with(|| (uuid(), body.clone()));
                entry.1 = body.clone();
                out.entry(&entry.0, None, EntryStatus::Running, body);
            }
            "thread/tokenUsage/updated" if self.is_own(params) => {
                let usage = &params["tokenUsage"];
                let last = &usage["last"];
                let n = |name: &str| last[name].as_u64().unwrap_or(0);
                self.usage.input += n("inputTokens");
                self.usage.cached += n("cachedInputTokens");
                self.usage.output += n("outputTokens");
                out.event(Event::Context(Context {
                    used: n("totalTokens"),
                    window: usage["modelContextWindow"].as_u64().unwrap_or(0),
                }));
            }
            "account/rateLimits/updated" => {
                out.event(Event::Limits(windows(&params["rateLimits"])));
            }
            "error" if self.is_own(params) && params["willRetry"] != true => {
                self.error = text(&params["error"], "message");
            }
            "serverRequest/resolved" => {
                let found = self
                    .waiting
                    .iter()
                    .find(|(_, w)| w.request == params["requestId"]);
                if let Some(entry) = found.map(|(id, _)| id.clone())
                    && let Some(w) = self.waiting.remove(&entry)
                {
                    out.entry(&entry, None, EntryStatus::Cancelled, w.body);
                }
            }
            "turn/completed" if self.is_own(params) => self.ended(&params["turn"], out),
            _ => {}
        }
    }

    fn ended(&mut self, turn: &Value, out: &mut Out) {
        self.turn = None;
        for item in self.items.values_mut().filter(|i| !i.done) {
            item.done = true;
            let status = match item.body {
                Body::Text { .. } | Body::Reasoning { .. } | Body::Plan { .. } => {
                    EntryStatus::Completed
                }
                _ => EntryStatus::Cancelled,
            };
            let empty = matches!(&item.body, Body::Text { text } | Body::Reasoning { text } if text.is_empty());
            if !empty {
                out.entry(
                    &item.entry,
                    item.parent.as_deref(),
                    status,
                    item.body.clone(),
                );
            }
        }
        self.items.clear();
        self.cancel(out);
        if let Some((id, body)) = self.todos.take() {
            out.entry(&id, None, EntryStatus::Completed, body);
        }
        let mut error = String::new();
        let outcome = match turn["status"].as_str() {
            Some("completed") => Outcome::Completed,
            Some("interrupted") => Outcome::Cancelled,
            _ => {
                error = some_text(&turn["error"], "message")
                    .unwrap_or_else(|| std::mem::take(&mut self.error));
                if error.is_empty() {
                    error = "Codex ended with an error.".into();
                }
                Outcome::Failed
            }
        };
        out.event(Event::Ended {
            outcome,
            error,
            usage: Some(self.usage),
        });
        let mut early = std::mem::take(&mut self.early).into_iter();
        if let Some(first) = early.next() {
            self.turn(first, out);
            self.early = early.collect();
        }
    }

    fn cancel(&mut self, out: &mut Out) {
        for (entry, w) in std::mem::take(&mut self.waiting) {
            out.entry(&entry, None, EntryStatus::Cancelled, w.body);
        }
    }

    fn asked(&mut self, line: &Value, out: &mut Out) {
        let request = line["id"].clone();
        let params = &line["params"];
        let reason = some_text(params, "reason");
        let approval = |what, title: &str, detail: String, remember: Option<&str>| Body::Approval {
            what,
            title: title.into(),
            detail,
            reason: reason.clone(),
            remember: remember.map(str::to_owned),
            decision: None,
        };
        let (ask, body) = match line["method"].as_str().unwrap_or_default() {
            "item/commandExecution/requestApproval" => {
                let host = some_text(&params["networkApprovalContext"], "host");
                let body = match host {
                    Some(host) => {
                        let remember = format!("Connections to {host}");
                        approval(ApprovalKind::Network, "Connect to", host, Some(&remember))
                    }
                    None => approval(
                        ApprovalKind::Command,
                        "Run a command",
                        plain_command(&text(params, "command")),
                        Some("This command, until the agent restarts"),
                    ),
                };
                (Ask::Decision, body)
            }
            "item/fileChange/requestApproval" => {
                let root = some_text(params, "grantRoot");
                // Codex asks for every edit in this mode; those in the workspace are fine.
                if self.settings.permission == Permission::Edits && root.is_none() {
                    out.line(json!({ "id": request, "result": { "decision": "accept" } }));
                    return;
                }
                let files = match self.items.get(&text(params, "itemId")).map(|i| &i.body) {
                    Some(Body::Edit { files }) => files.iter().map(|f| f.path.clone()).collect(),
                    _ => Vec::new(),
                };
                let detail = root.unwrap_or_else(|| files.join("\n"));
                let remember = Some("Edits of these files, until the agent restarts");
                let title = "Change files";
                (
                    Ask::Decision,
                    approval(ApprovalKind::Edit, title, detail, remember),
                )
            }
            "item/permissions/requestApproval" => {
                let wanted = params["permissions"].clone();
                let network = wanted["network"]["enabled"] == true;
                let kind = if network {
                    ApprovalKind::Network
                } else {
                    ApprovalKind::Tool
                };
                let body = approval(
                    kind,
                    "Get more access",
                    pretty(&wanted),
                    Some("This access, until the agent restarts"),
                );
                (Ask::Access(wanted), body)
            }
            "item/tool/requestUserInput" => {
                let questions = params["questions"].as_array().into_iter().flatten();
                let questions = questions
                    .map(|q| Question {
                        id: text(q, "id"),
                        header: text(q, "header"),
                        question: text(q, "question"),
                        options: q["options"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .map(|o| QuestionOption {
                                label: text(o, "label"),
                                description: text(o, "description"),
                            })
                            .collect(),
                        multiple: false,
                        secret: q["isSecret"] == true,
                        link: None,
                    })
                    .collect();
                let answers = BTreeMap::new();
                (Ask::Questions, Body::Question { questions, answers })
            }
            "mcpServer/elicitation/request" => {
                let detail = [text(params, "message"), text(params, "url")].join("\n");
                let title = format!("{} asks", text(params, "serverName"));
                (
                    Ask::Tool,
                    approval(ApprovalKind::Tool, &title, detail.trim().into(), None),
                )
            }
            _ => {
                let error = json!({ "code": -32601, "message": "Not supported by Dar." });
                out.line(json!({ "id": request, "error": error }));
                return;
            }
        };
        let entry = uuid();
        out.entry(&entry, None, EntryStatus::Waiting, body.clone());
        self.waiting.insert(entry, Waiting { request, ask, body });
    }
}

impl Dialect for Codex {
    fn start(&mut self, out: &mut Out) {
        let params = json!({
            "clientInfo": { "name": "dar", "title": "Dar", "version": env!("CARGO_PKG_VERSION") },
            "capabilities": { "experimentalApi": true },
        });
        self.call("initialize", params, Call::Initialize, out);
    }

    fn say(&mut self, say: Say, out: &mut Out) {
        if !self.open {
            self.early.push(say);
        } else if let Some(turn) = &self.turn {
            let params = json!({
                "threadId": self.thread, "expectedTurnId": turn, "input": Self::input(&say),
            });
            self.call("turn/steer", params, Call::Steer(Box::new(say)), out);
        } else {
            self.turn(say, out);
        }
    }

    fn reply(&mut self, entry_id: &str, reply: Reply, out: &mut Out) {
        let Some(mut w) = self.waiting.remove(entry_id) else {
            return;
        };
        let mut status = EntryStatus::Completed;
        let mut said = String::new();
        let result = match (reply, &w.ask) {
            (Reply::Answer { answers }, Ask::Questions) => {
                let result: serde_json::Map<String, Value> = answers
                    .iter()
                    .map(|(id, a)| (id.clone(), json!({ "answers": a })))
                    .collect();
                if let Body::Question {
                    questions,
                    answers: given,
                } = &mut w.body
                {
                    *given = answers;
                    given.retain(|id, _| !questions.iter().any(|q| q.secret && q.id == *id));
                }
                json!({ "answers": result })
            }
            (Reply::Decide { decision, message }, ask) => {
                if let Body::Approval { decision: made, .. } = &mut w.body {
                    *made = Some(decision);
                }
                let allowed = decision != Decision::Deny;
                if !allowed {
                    status = EntryStatus::Cancelled;
                    said = message;
                }
                match ask {
                    Ask::Access(wanted) => json!({
                        "permissions": if allowed { wanted.clone() } else { json!({}) },
                        "scope": if decision == Decision::Always { "session" } else { "turn" },
                    }),
                    Ask::Tool => json!({
                        "action": if allowed { "accept" } else { "decline" },
                        "content": if allowed { json!({}) } else { Value::Null },
                    }),
                    _ => json!({ "decision": match decision {
                        Decision::Once => "accept",
                        Decision::Always => "acceptForSession",
                        Decision::Deny => "decline",
                    } }),
                }
            }
            _ => json!({ "decision": "decline" }),
        };
        out.entry(entry_id, None, status, w.body);
        out.line(json!({ "id": w.request, "result": result }));
        // A refusal has no place for words, so they join the turn.
        if !said.trim().is_empty()
            && let Some(turn) = &self.turn
        {
            let input = [json!({ "type": "text", "text": said })];
            let params = json!({ "threadId": self.thread, "expectedTurnId": turn, "input": input });
            self.call("turn/steer", params, Call::Other, out);
        }
    }

    fn stop(&mut self, out: &mut Out) {
        self.early.clear();
        self.cancel(out);
        if let Some(turn) = &self.turn {
            let params = json!({ "threadId": self.thread, "turnId": turn });
            self.call("turn/interrupt", params, Call::Other, out);
        }
    }

    fn line(&mut self, line: Value, out: &mut Out) {
        match line["method"].as_str() {
            Some(_) if !line["id"].is_null() => self.asked(&line, out),
            Some(method) => self.notified(method, &line["params"], out),
            None => self.answered(&line, out),
        }
    }
}

/// A whole file, which Codex gives as it is or with a sign before every line.
fn whole_file(change: Change, diff: &str) -> String {
    let sign = if change == Change::Deleted { '-' } else { '+' };
    let content: Option<Vec<&str>> = diff.lines().map(|l| l.strip_prefix(sign)).collect();
    match content {
        Some(lines) => whole(change, &lines.join("\n")),
        None => whole(change, diff),
    }
}

/// The command without the shell Codex runs it in: `/bin/bash -lc 'ls'` is `ls`.
fn plain_command(command: &str) -> String {
    for marker in [" -lc ", " -c "] {
        if let Some((shell, rest)) = command.split_once(marker)
            && !shell.contains(' ')
            && shell.ends_with("sh")
        {
            let rest = rest.trim();
            for quote in ['\'', '"'] {
                if let Some(inner) = rest
                    .strip_prefix(quote)
                    .and_then(|r| r.strip_suffix(quote))
                    .filter(|r| !r.contains(quote))
                {
                    return inner.to_owned();
                }
            }
            return rest.to_owned();
        }
    }
    command.to_owned()
}

/// Usage windows from a `RateLimitSnapshot`.
pub fn windows(limits: &Value) -> Vec<Value> {
    let name = some_text(limits, "limitName").unwrap_or_else(|| "Codex".into());
    ["primary", "secondary"]
        .iter()
        .filter_map(|key| {
            let window = &limits[*key];
            let minutes = window["windowDurationMins"].as_f64().unwrap_or(0.0);
            let label = if minutes >= 1440.0 {
                format!("{} day", (minutes / 1440.0).round())
            } else {
                format!("{} hour", (minutes / 60.0).round())
            };
            Some(json!({
                "label": format!("{name} · {label}"),
                "usedPercent": window["usedPercent"].as_f64()?.clamp(0.0, 100.0),
                "windowMinutes": minutes,
                "resetsAt": window["resetsAt"].as_f64().map(|s| s * 1000.0),
            }))
        })
        .collect()
}

#[cfg(test)]
#[path = "codex_tests.rs"]
mod tests;
