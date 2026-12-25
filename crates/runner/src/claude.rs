//! Claude Code's `stream-json` lines.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use dar_agent_protocol::{
    ApprovalKind, Body, Change, Context, Decision, EntryStatus, Outcome, Permission, Question,
    QuestionOption, Reply, Settings, Todo, TodoState, Usage, tail,
};
use serde_json::{Value, json};

use crate::dialect::*;
use crate::instructions;
use crate::state::uuid;
use crate::tools::{self, Tools};

/// The command line for a conversation.
pub struct Launch<'a> {
    pub settings: &'a Settings,
    pub session: Option<&'a str>,
    /// Folders outside the workspace that Git needs to write to.
    pub git: &'a [PathBuf],
    /// Sockets a command could use to leave the sandbox.
    pub hidden: &'a [PathBuf],
    pub tools: &'a Tools,
}

impl Launch<'_> {
    pub fn args(&self) -> Vec<String> {
        // Subagents do not see what is added to the instructions of the conversation.
        let hook = json!({ "type": "command", "command": self.tools.subagent_hook() });
        let mut settings = json!({
            "showThinkingSummaries": true,
            "hooks": { "SubagentStart": [{ "hooks": [hook] }] },
        });
        if self.settings.permission == Permission::Workspace {
            settings["sandbox"] = json!({
                "enabled": true, "autoAllowBashIfSandboxed": true,
                "allowUnsandboxedCommands": true, "failIfUnavailable": true,
                // The Nix daemon and the like; what leads out of the sandbox is hidden.
                "network": { "allowAllUnixSockets": true },
                "filesystem": { "denyRead": self.hidden, "allowWrite": self.git },
            });
        }
        let mut args: Vec<String> = [
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--include-partial-messages",
            "--permission-prompt-tool",
            "stdio",
            "--permission-mode",
            mode(self.settings),
            "--settings",
            &settings.to_string(),
        ]
        .map(str::to_owned)
        .into();
        let server =
            json!({ "type": "stdio", "command": self.tools.program, "args": self.tools.args() });
        let servers = json!({ "mcpServers": { tools::SERVER: server } });
        args.extend(["--mcp-config".into(), servers.to_string()]);
        args.extend(["--allowedTools".into(), format!("mcp__{}", tools::SERVER)]);
        args.extend(["--append-system-prompt".into(), instructions::claude()]);
        if let Some(model) = model(self.settings) {
            args.extend(["--model".into(), model.into()]);
        }
        if let Some(effort) = &self.settings.effort {
            args.extend(["--effort".into(), effort.clone()]);
        }
        if let Some(session) = self.session {
            args.extend(["--resume".into(), session.into()]);
        }
        args
    }
}

fn mode(settings: &Settings) -> &'static str {
    match settings.permission {
        _ if settings.plan => "plan",
        Permission::Supervised => "manual",
        Permission::Edits | Permission::Workspace => "acceptEdits",
        Permission::Full => "bypassPermissions",
    }
}

fn model(settings: &Settings) -> Option<&str> {
    settings
        .model
        .strip_prefix("claude/")
        .filter(|m| *m != "default")
}

/// A running program takes other settings, except those on its command line.
pub fn same_launch(a: &Settings, b: &Settings) -> bool {
    let fixed = |s: &Settings| {
        (
            s.permission == Permission::Workspace,
            s.permission == Permission::Full,
            s.effort.clone(),
        )
    };
    fixed(a) == fixed(b)
}

struct Block {
    id: String,
    reasoning: bool,
    text: String,
}

struct Tool {
    entry: String,
    parent: Option<String>,
    name: String,
    body: Body,
    background: bool,
    /// Claude's name for it in the background.
    task: Option<String>,
    /// Kept only to name the parent of what a subagent still says.
    done: bool,
}

struct Ask {
    request: String,
    parent: Option<String>,
    body: Body,
    input: Value,
    /// Rules that allow the same again, for this session only.
    rules: Vec<Value>,
    host: Option<String>,
}

pub struct Claude {
    work: PathBuf,
    settings: Settings,
    /// Text that still grows, by subagent.
    blocks: HashMap<Option<String>, Vec<Block>>,
    /// By the provider's own ID.
    tools: HashMap<String, Tool>,
    asks: HashMap<String, Ask>,
    hosts: HashSet<String>,
    todos: Vec<(String, Todo)>,
    todos_entry: Option<String>,
    /// Messages the program has taken but not started on.
    waiting: usize,
    working: bool,
    stopped: bool,
    planned: bool,
    context: Context,
    requests: u64,
}

impl Claude {
    pub fn new(work: &Path, settings: &Settings) -> Self {
        Self {
            work: work.to_owned(),
            settings: settings.clone(),
            blocks: HashMap::new(),
            tools: HashMap::new(),
            asks: HashMap::new(),
            hosts: HashSet::new(),
            todos: Vec::new(),
            todos_entry: None,
            waiting: 0,
            working: false,
            stopped: false,
            planned: false,
            context: Context::default(),
            requests: 0,
        }
    }

    fn request(&mut self, request: Value, out: &mut Out) {
        self.requests += 1;
        out.line(json!({
            "type": "control_request", "request_id": format!("dar-{}", self.requests), "request": request,
        }));
    }

    fn respond(request: &str, response: Value, out: &mut Out) {
        out.line(json!({
            "type": "control_response",
            "response": { "subtype": "success", "request_id": request, "response": response },
        }));
    }

    /// The entry of the subagent a line belongs to.
    fn parent(&self, line: &Value) -> Option<String> {
        let id = line["parent_tool_use_id"].as_str()?;
        self.tools.get(id).map(|t| t.entry.clone())
    }

    fn begin(&mut self, message: Option<String>, out: &mut Out) {
        let new = !self.working;
        if new {
            self.working = true;
            self.stopped = false;
            self.planned = false;
            self.todos_entry = None;
        }
        if new || message.is_some() {
            out.event(Event::Began { message });
        }
    }

    fn block_body(block: &Block) -> Body {
        let text = block.text.clone();
        if block.reasoning {
            Body::Reasoning { text }
        } else {
            Body::Text { text }
        }
    }

    fn stream(&mut self, line: &Value, out: &mut Out) {
        let parent = self.parent(line);
        let event = &line["event"];
        match event["type"].as_str() {
            Some("content_block_start") => {
                let block = &event["content_block"];
                let kind = block["type"].as_str().unwrap_or_default();
                if matches!(kind, "text" | "thinking") {
                    self.blocks.entry(parent).or_default().push(Block {
                        id: uuid(),
                        reasoning: kind == "thinking",
                        text: String::new(),
                    });
                } else if kind == "tool_use" {
                    // A large input takes a while; the entry shows what is coming.
                    self.tool(parent, block, out);
                }
            }
            Some("content_block_delta") => {
                let delta = &event["delta"];
                let more = delta["text"].as_str().or(delta["thinking"].as_str());
                let block = self.blocks.get_mut(&parent).and_then(|b| b.last_mut());
                if let (Some(more), Some(block)) = (more.filter(|m| !m.is_empty()), block) {
                    block.text.push_str(more);
                    let body = Self::block_body(block);
                    out.entry(&block.id, parent.as_deref(), EntryStatus::Running, body);
                }
            }
            Some("message_start") if parent.is_none() => self.begin(None, out),
            _ => {}
        }
    }

    /// A finished block of the agent's answer.
    fn assistant(&mut self, line: &Value, out: &mut Out) {
        let parent = self.parent(line);
        let message = &line["message"];
        // The program's own words about an error, which the result repeats.
        if message["model"] == "<synthetic>" {
            return;
        }
        if parent.is_none() {
            self.begin(None, out);
            self.count(&message["usage"], out);
        }
        for content in message["content"].as_array().into_iter().flatten() {
            let kind = content["type"].as_str().unwrap_or_default();
            match kind {
                "text" | "thinking" => {
                    let reasoning = kind == "thinking";
                    let blocks = self.blocks.entry(parent.clone()).or_default();
                    let mut block = match blocks.iter().position(|b| b.reasoning == reasoning) {
                        Some(i) => blocks.remove(i),
                        None => Block {
                            id: uuid(),
                            reasoning,
                            text: String::new(),
                        },
                    };
                    let whole = text(content, kind);
                    if !whole.is_empty() {
                        block.text = whole;
                    }
                    if !block.text.trim().is_empty() {
                        out.entry(
                            &block.id,
                            parent.as_deref(),
                            EntryStatus::Completed,
                            Self::block_body(&block),
                        );
                    }
                }
                "tool_use" => self.tool(parent.clone(), content, out),
                _ => {}
            }
        }
    }

    fn count(&mut self, usage: &Value, out: &mut Out) {
        let used: u64 = [
            "input_tokens",
            "cache_creation_input_tokens",
            "cache_read_input_tokens",
            "output_tokens",
        ]
        .iter()
        .filter_map(|name| usage[*name].as_u64())
        .sum();
        if used > 0 && used != self.context.used {
            self.context.used = used;
            out.event(Event::Context(self.context));
        }
    }

    fn tool(&mut self, parent: Option<String>, content: &Value, out: &mut Out) {
        let (id, name) = (text(content, "id"), text(content, "name"));
        let input = &content["input"];
        // Shown in their own way, or of no interest to the user.
        if matches!(
            name.as_str(),
            "AskUserQuestion" | "ExitPlanMode" | "EnterPlanMode" | "ToolSearch"
        ) {
            return;
        }
        if name == "TodoWrite" {
            let items = input["todos"].as_array().cloned().unwrap_or_default();
            if !items.is_empty() {
                self.todos = items
                    .iter()
                    .enumerate()
                    .map(|(i, t)| (i.to_string(), todo(&text(t, "content"), &t["status"])))
                    .collect();
                self.show_todos(out);
            }
            return;
        }
        if name == "TaskUpdate" {
            let task = text(input, "taskId");
            if input["status"] == "deleted" {
                self.todos.retain(|(id, _)| *id != task);
            } else if let Some((_, item)) = self.todos.iter_mut().find(|(id, _)| *id == task) {
                if input["status"].is_string() {
                    item.state = todo_state(&input["status"]);
                }
                if let Some(subject) = some_text(input, "subject") {
                    item.text = subject;
                }
            } else {
                return;
            }
            self.show_todos(out);
            return;
        }
        let body = self.tool_body(&name, input);
        let tool = self.tools.entry(id).or_insert_with(|| Tool {
            entry: uuid(),
            parent,
            name,
            body: body.clone(),
            background: false,
            task: None,
            done: false,
        });
        tool.body = body.clone();
        if matches!(tool.name.as_str(), "TaskCreate" | "TaskList" | "TaskGet") {
            return;
        }
        out.entry(
            &tool.entry,
            tool.parent.as_deref(),
            EntryStatus::Running,
            body,
        );
    }

    fn tool_body(&self, name: &str, input: &Value) -> Body {
        let path = |name: &str| relative(&self.work, input[name].as_str().unwrap_or_default());
        match name {
            "Bash" => Body::Command {
                command: text(input, "command"),
                description: some_text(input, "description"),
                output: String::new(),
                truncated: false,
                exit_code: None,
                background: input["run_in_background"] == true,
            },
            "Edit" => {
                let diff = replaced(&text(input, "old_string"), &text(input, "new_string"));
                edits(vec![file_edit(path("file_path"), Change::Modified, diff)])
            }
            "Write" => {
                let diff = whole(Change::Added, &text(input, "content"));
                edits(vec![file_edit(path("file_path"), Change::Added, diff)])
            }
            "NotebookEdit" => {
                let diff = replaced("", &text(input, "new_source"));
                edits(vec![file_edit(
                    path("notebook_path"),
                    Change::Modified,
                    diff,
                )])
            }
            "Agent" | "Task" => Body::Agent {
                name: some_text(input, "description")
                    .or(some_text(input, "subagent_type"))
                    .unwrap_or_else(|| "Subagent".into()),
                prompt: text(input, "prompt"),
                summary: String::new(),
                activity: String::new(),
            },
            _ => {
                let mut parts = name.splitn(3, "__");
                let (server, tool) = match (parts.next(), parts.next(), parts.next()) {
                    (Some("mcp"), Some(server), Some(tool)) => (Some(server.to_owned()), tool),
                    _ => (None, name),
                };
                let summary = [
                    "file_path",
                    "path",
                    "pattern",
                    "query",
                    "url",
                    "command",
                    "skill",
                    "description",
                    "prompt",
                ]
                .iter()
                .find_map(|key| input[*key].as_str())
                .map(|s| one_line(&relative(&self.work, s)))
                .unwrap_or_default();
                Body::Tool {
                    name: tool.to_owned(),
                    server,
                    summary,
                    input: pretty(input),
                    output: String::new(),
                }
            }
        }
    }

    fn show_todos(&mut self, out: &mut Out) {
        let id = self.todos_entry.get_or_insert_with(uuid).clone();
        let items: Vec<Todo> = self.todos.iter().map(|(_, t)| t.clone()).collect();
        let done = items.iter().all(|t| t.state == TodoState::Done);
        let status = if done {
            EntryStatus::Completed
        } else {
            EntryStatus::Running
        };
        out.entry(&id, None, status, Body::Todos { items });
    }

    fn user(&mut self, line: &Value, out: &mut Out) {
        for content in line["message"]["content"].as_array().into_iter().flatten() {
            if content["type"] != "tool_result" {
                continue;
            }
            let id = text(content, "tool_use_id");
            let Some(tool) = self.tools.get_mut(&id) else {
                continue;
            };
            let failed = content["is_error"] == true;
            let said = result_text(&content["content"]);
            let result = &line["tool_use_result"];
            if tool.name == "TaskCreate" {
                if let Some(task) = some_text(&result["task"], "id") {
                    let item = todo(&text(&result["task"], "subject"), &Value::Null);
                    self.tools.remove(&id);
                    self.todos.push((task, item));
                    self.show_todos(out);
                }
                continue;
            }
            // Its notification comes later.
            if tool.background && !failed {
                if let Some(task) = some_text(result, "backgroundTaskId") {
                    tool.task = Some(task);
                }
                continue;
            }
            match &mut tool.body {
                Body::Command {
                    output, exit_code, ..
                } => {
                    *output = said;
                    // "Exit code 2" is how a failed command's result starts.
                    let code = output
                        .strip_prefix("Exit code ")
                        .and_then(|rest| rest.lines().next()?.trim().parse().ok());
                    *exit_code = code.or((!failed).then_some(0));
                }
                Body::Edit { files } if !failed => {
                    if let Some(edit) = patched(&self.work, result) {
                        *files = vec![edit];
                        limit_diffs(files);
                    }
                }
                Body::Edit { .. } => {}
                Body::Agent { summary, .. } => *summary = report(&said),
                Body::Tool { output, .. } => *output = said,
                _ => {}
            }
            let status = if failed {
                EntryStatus::Failed
            } else {
                EntryStatus::Completed
            };
            out.entry(
                &tool.entry,
                tool.parent.as_deref(),
                status,
                tool.body.clone(),
            );
            if matches!(tool.body, Body::Agent { .. }) {
                tool.done = true;
            } else {
                self.tools.remove(&id);
            }
        }
    }

    fn system(&mut self, line: &Value, out: &mut Out) {
        match line["subtype"].as_str() {
            Some("init") => {
                if let Some(session) = some_text(line, "session_id") {
                    out.event(Event::Session(Some(session)));
                }
            }
            Some("compact_boundary") => out.entry(
                &uuid(),
                None,
                EntryStatus::Completed,
                Body::Notice {
                    text: "Earlier messages were summarized to make room.".into(),
                },
            ),
            Some("task_started") => {
                if let Some(tool) = self.tools.get_mut(&text(line, "tool_use_id")) {
                    tool.background |= line["is_backgrounded"] == true;
                    tool.task = some_text(line, "task_id");
                }
            }
            Some("task_updated") if line["patch"]["is_backgrounded"] == true => {
                if let Some(tool) = self.tools.get_mut(&text(line, "tool_use_id")) {
                    tool.background = true;
                }
            }
            Some("task_progress") => {
                if let Some(tool) = self.tools.get_mut(&text(line, "tool_use_id"))
                    && let Body::Agent { activity, .. } = &mut tool.body
                {
                    *activity = one_line(line["description"].as_str().unwrap_or_default());
                    out.entry(
                        &tool.entry,
                        tool.parent.as_deref(),
                        EntryStatus::Running,
                        tool.body.clone(),
                    );
                }
            }
            Some("task_notification") => self.task_ended(line, out),
            _ => {}
        }
    }

    /// A command or subagent in the background is done.
    fn task_ended(&mut self, line: &Value, out: &mut Out) {
        let id = text(line, "tool_use_id");
        if !self.tools.get(&id).is_some_and(|t| t.background) {
            return;
        }
        let Some(mut tool) = self.tools.remove(&id) else {
            return;
        };
        let said = text(line, "summary");
        match &mut tool.body {
            Body::Command {
                output,
                truncated,
                exit_code,
                ..
            } => {
                let written = std::fs::read(text(line, "output_file")).unwrap_or_default();
                let written = String::from_utf8_lossy(&written);
                let kept = tail(&written, dar_agent_protocol::MAX_TEXT_BYTES);
                *truncated = kept.len() < written.len();
                *output = kept.to_owned();
                *exit_code = said
                    .rsplit_once("exit code ")
                    .and_then(|(_, code)| code.trim_end_matches(')').parse().ok());
            }
            Body::Agent {
                summary, activity, ..
            } => {
                *summary = said;
                activity.clear();
            }
            Body::Tool { output, .. } => *output = said,
            _ => {}
        }
        let status = match line["status"].as_str() {
            Some("completed") => EntryStatus::Completed,
            Some("stopped" | "killed") => EntryStatus::Cancelled,
            _ => EntryStatus::Failed,
        };
        out.entry(&tool.entry, tool.parent.as_deref(), status, tool.body);
    }

    fn ended(&mut self, line: &Value, out: &mut Out) {
        let usage = &line["usage"];
        let n = |name: &str| usage[name].as_u64().unwrap_or(0);
        let cached = n("cache_read_input_tokens");
        let window = line["modelUsage"]
            .as_object()
            .into_iter()
            .flat_map(|m| m.values())
            .filter_map(|m| m["contextWindow"].as_u64())
            .max();
        if let Some(window) = window.filter(|w| *w != self.context.window) {
            self.context.window = window;
            out.event(Event::Context(self.context));
        }
        let failed = line["is_error"] == true || line["subtype"] != "success";
        let mut error = String::new();
        let outcome = if self.planned {
            Outcome::Completed
        } else if self.stopped {
            Outcome::Cancelled
        } else if failed {
            error = some_text(line, "result").unwrap_or_else(|| {
                let list = line["errors"].as_array().into_iter().flatten();
                let list: Vec<&str> = list.filter_map(Value::as_str).collect();
                list.join("\n")
            });
            if error.is_empty() {
                error = "Claude Code ended with an error.".into();
            }
            if error.contains("No conversation found") {
                out.event(Event::Session(None));
                error = "Claude Code no longer has this conversation. Send the message again to \
                         continue in a new one."
                    .into();
            }
            Outcome::Failed
        } else {
            Outcome::Completed
        };
        self.close(out);
        self.working = false;
        self.waiting = 0;
        out.event(Event::Ended {
            outcome,
            error,
            usage: Some(Usage {
                input: n("input_tokens") + n("cache_creation_input_tokens") + cached,
                cached,
                output: n("output_tokens"),
            }),
        });
    }

    /// Nothing of the turn goes on, except what runs in the background.
    fn close(&mut self, out: &mut Out) {
        for tool in self.tools.values_mut().filter(|t| !t.background && !t.done) {
            tool.done = true;
            let parent = tool.parent.as_deref();
            out.entry(
                &tool.entry,
                parent,
                EntryStatus::Cancelled,
                tool.body.clone(),
            );
        }
        self.tools
            .retain(|_, t| t.background || matches!(t.body, Body::Agent { .. }));
        self.cancel_asks(out);
        if let Some(id) = self.todos_entry.take() {
            let items = self.todos.iter().map(|(_, t)| t.clone()).collect();
            out.entry(&id, None, EntryStatus::Completed, Body::Todos { items });
        }
        // Text that was cut off stays as it is.
        for block in self.blocks.remove(&None).unwrap_or_default() {
            if !block.text.trim().is_empty() {
                let body = Self::block_body(&block);
                out.entry(&block.id, None, EntryStatus::Completed, body);
            }
        }
    }

    fn cancel_asks(&mut self, out: &mut Out) {
        for (entry, ask) in std::mem::take(&mut self.asks) {
            let parent = ask.parent.as_deref();
            out.entry(&entry, parent, EntryStatus::Cancelled, ask.body);
        }
    }

    fn asked(&mut self, line: &Value, out: &mut Out) {
        let request = &line["request"];
        let id = text(line, "request_id");
        if request["subtype"] != "can_use_tool" {
            out.line(json!({
                "type": "control_response",
                "response": { "subtype": "error", "request_id": id, "error": "Not supported by Dar." },
            }));
            return;
        }
        let name = text(request, "tool_name");
        let input = request["input"].clone();
        let parent = self
            .tools
            .get(&text(request, "tool_use_id"))
            .and_then(|t| t.parent.clone());
        if name == "ExitPlanMode" {
            self.planned = true;
            let body = Body::Plan {
                text: text(&input, "plan"),
            };
            out.entry(&uuid(), None, EntryStatus::Completed, body);
            Self::respond(
                &id,
                json!({ "behavior": "deny", "interrupt": true,
                    "message": "The plan was shown to the user, who will answer." }),
                out,
            );
            return;
        }
        let host = (name == "SandboxNetworkAccess").then(|| text(&input, "host"));
        if host.as_ref().is_some_and(|h| self.hosts.contains(h)) {
            Self::respond(
                &id,
                json!({ "behavior": "allow", "updatedInput": input }),
                out,
            );
            return;
        }
        let rules: Vec<Value> = request["permission_suggestions"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|rule| {
                let mut rule = rule.clone();
                rule["destination"] = json!("session");
                rule
            })
            .collect();
        let body = if name == "AskUserQuestion" {
            Body::Question {
                questions: questions(&input),
                answers: Default::default(),
            }
        } else {
            self.approval(&name, request, &rules, host.as_deref())
        };
        let entry = uuid();
        out.entry(
            &entry,
            parent.as_deref(),
            EntryStatus::Waiting,
            body.clone(),
        );
        self.asks.insert(
            entry,
            Ask {
                request: id,
                parent,
                body,
                input,
                rules,
                host,
            },
        );
    }

    fn approval(&self, name: &str, request: &Value, rules: &[Value], host: Option<&str>) -> Body {
        let input = &request["input"];
        let outside = input["dangerouslyDisableSandbox"] == true;
        let (what, title, detail) = match name {
            "Bash" => (
                ApprovalKind::Command,
                if outside {
                    "Run a command outside the sandbox"
                } else {
                    "Run a command"
                },
                text(input, "command"),
            ),
            "Edit" | "Write" | "NotebookEdit" => (
                ApprovalKind::Edit,
                "Change a file",
                some_text(input, "file_path").unwrap_or_else(|| text(input, "notebook_path")),
            ),
            "SandboxNetworkAccess" => (ApprovalKind::Network, "Connect to", text(input, "host")),
            "WebFetch" => (ApprovalKind::Network, "Open a web page", text(input, "url")),
            "WebSearch" => (
                ApprovalKind::Network,
                "Search the web",
                text(input, "query"),
            ),
            "Read" | "Glob" | "Grep" => (
                ApprovalKind::Tool,
                "Read outside the workspace",
                some_text(input, "file_path").unwrap_or_else(|| text(input, "path")),
            ),
            _ => (ApprovalKind::Tool, "Use a tool", String::new()),
        };
        let (title, detail) = if detail.is_empty() {
            let short = name.trim_start_matches("mcp__").replace("__", ": ");
            (format!("Use {short}"), pretty(input))
        } else {
            (title.to_owned(), detail)
        };
        let remember = match host {
            Some(host) => Some(format!("Connections to {host}")),
            None => {
                let parts: Vec<String> = rules.iter().flat_map(describe).collect();
                (!parts.is_empty()).then(|| parts.join(", "))
            }
        };
        Body::Approval {
            what,
            title,
            detail,
            reason: some_text(request, "decision_reason").or(some_text(input, "description")),
            remember,
            decision: None,
        }
    }
}

impl Dialect for Claude {
    fn start(&mut self, out: &mut Out) {
        self.request(json!({ "subtype": "initialize" }), out);
    }

    fn say(&mut self, say: Say, out: &mut Out) {
        if !self.working {
            if mode(&say.settings) != mode(&self.settings) {
                let mode = mode(&say.settings);
                self.request(
                    json!({ "subtype": "set_permission_mode", "mode": mode }),
                    out,
                );
            }
            if say.settings.model != self.settings.model {
                let model = model(&say.settings).unwrap_or("default").to_owned();
                self.request(json!({ "subtype": "set_model", "model": model }), out);
            }
            self.settings = say.settings;
        }
        self.waiting += 1;
        let mut content = vec![json!({ "type": "text", "text": say.text })];
        for image in say.images {
            content.push(json!({
                "type": "image",
                "source": { "type": "base64", "media_type": image.media_type, "data": image.data },
            }));
        }
        out.line(json!({
            "type": "user", "uuid": say.id, "parent_tool_use_id": null,
            "message": { "role": "user", "content": content },
        }));
    }

    fn reply(&mut self, entry_id: &str, reply: Reply, out: &mut Out) {
        let Some(mut ask) = self.asks.remove(entry_id) else {
            return;
        };
        let mut status = EntryStatus::Completed;
        let response = match (reply, &mut ask.body) {
            (
                Reply::Answer { answers },
                Body::Question {
                    questions,
                    answers: given,
                },
            ) => {
                let mut said = serde_json::Map::new();
                for question in questions.iter() {
                    let answer = answers.get(&question.id).cloned().unwrap_or_default();
                    said.insert(question.question.clone(), json!(answer.join(", ")));
                }
                *given = answers;
                ask.input["answers"] = Value::Object(said);
                json!({ "behavior": "allow", "updatedInput": ask.input })
            }
            (Reply::Decide { decision, message }, body) => {
                if let Body::Approval { decision: made, .. } = body {
                    *made = Some(decision);
                }
                match decision {
                    Decision::Deny => {
                        status = EntryStatus::Cancelled;
                        let message = if message.trim().is_empty() {
                            "The user refused this.".to_owned()
                        } else {
                            format!("The user refused this and said: {message}")
                        };
                        json!({ "behavior": "deny", "message": message })
                    }
                    Decision::Once => json!({ "behavior": "allow", "updatedInput": ask.input }),
                    Decision::Always => {
                        self.hosts.extend(ask.host.take());
                        json!({ "behavior": "allow", "updatedInput": ask.input, "updatedPermissions": ask.rules })
                    }
                }
            }
            _ => json!({ "behavior": "deny", "message": "The user did not answer." }),
        };
        out.entry(entry_id, ask.parent.as_deref(), status, ask.body);
        Self::respond(&ask.request, response, out);
    }

    fn stop(&mut self, out: &mut Out) {
        self.stopped = true;
        self.cancel_asks(out);
        self.request(json!({ "subtype": "interrupt" }), out);
    }

    fn line(&mut self, line: Value, out: &mut Out) {
        match line["type"].as_str() {
            Some("stream_event") => self.stream(&line, out),
            Some("assistant") => self.assistant(&line, out),
            Some("user") => self.user(&line, out),
            Some("system") => self.system(&line, out),
            Some("result") => self.ended(&line, out),
            Some("control_request") => self.asked(&line, out),
            Some("control_cancel_request") => {
                let request = text(&line, "request_id");
                let found = self.asks.iter().find(|(_, a)| a.request == request);
                if let Some(entry) = found.map(|(id, _)| id.clone())
                    && let Some(ask) = self.asks.remove(&entry)
                {
                    let parent = ask.parent.as_deref();
                    out.entry(&entry, parent, EntryStatus::Cancelled, ask.body);
                }
            }
            Some("command_lifecycle") if line["state"] == "started" => {
                self.waiting = self.waiting.saturating_sub(1);
                self.begin(some_text(&line, "command_uuid"), out);
            }
            Some("rate_limit_event") => {
                let info = &line["rate_limit_info"];
                out.event(Event::Limits(windows(info)));
            }
            _ => {}
        }
    }

    fn busy(&self) -> bool {
        self.waiting > 0 || self.tools.values().any(|t| t.background && !t.done)
    }

    fn tasks(&self) -> Vec<String> {
        let run = self.tools.values().filter(|t| t.background && !t.done);
        run.filter_map(|t| t.task.clone()).collect()
    }
}

fn edits(mut files: Vec<dar_agent_protocol::FileEdit>) -> Body {
    // Nothing is known yet while the input is still being written.
    files.retain(|f| !f.path.is_empty());
    limit_diffs(&mut files);
    Body::Edit { files }
}

fn todo_state(status: &Value) -> TodoState {
    match status.as_str() {
        Some("completed") => TodoState::Done,
        Some("in_progress") => TodoState::Active,
        _ => TodoState::Pending,
    }
}

fn todo(text: &str, status: &Value) -> Todo {
    Todo {
        text: text.to_owned(),
        state: todo_state(status),
    }
}

/// The text of a tool's result, which is a string or a list of parts.
fn result_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => {
            let texts: Vec<String> = parts
                .iter()
                .map(|p| match p["type"].as_str() {
                    Some("text") => text(p, "text"),
                    Some("image") => "[Image]".into(),
                    _ => String::new(),
                })
                .filter(|t| !t.is_empty())
                .collect();
            texts.join("\n")
        }
        _ => String::new(),
    }
}

/// The change to a file as the program itself describes it.
fn patched(work: &Path, result: &Value) -> Option<dar_agent_protocol::FileEdit> {
    let path = relative(work, result["filePath"].as_str()?);
    if result["type"] == "create" {
        let diff = whole(Change::Added, result["content"].as_str()?);
        return Some(file_edit(path, Change::Added, diff));
    }
    let mut diff = String::new();
    for hunk in result["structuredPatch"].as_array()? {
        diff.push_str(&format!(
            "@@ -{},{} +{},{} @@\n",
            hunk["oldStart"], hunk["oldLines"], hunk["newStart"], hunk["newLines"]
        ));
        for line in hunk["lines"].as_array()?.iter().filter_map(Value::as_str) {
            diff.push_str(line);
            diff.push('\n');
        }
    }
    Some(file_edit(path, Change::Modified, diff))
}

/// What a subagent said, without the words that Claude Code puts around it for the agent.
fn report(said: &str) -> String {
    let said = match said.split_once("\nagentId: ") {
        Some((said, _)) => said,
        None => said,
    };
    match said.split_once("The report follows:\n") {
        Some((frame, report)) if frame.starts_with("[Subagent hand-back]") => {
            let lines = report.lines().map(|l| l.strip_prefix("  ").unwrap_or(l));
            lines.collect::<Vec<_>>().join("\n").trim().to_owned()
        }
        _ => said.trim().to_owned(),
    }
}

fn questions(input: &Value) -> Vec<Question> {
    let list = input["questions"].as_array().into_iter().flatten();
    list.enumerate()
        .map(|(i, q)| Question {
            id: i.to_string(),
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
            multiple: q["multiSelect"] == true,
            secret: false,
            link: None,
        })
        .collect()
}

/// What a permission rule allows, in words.
fn describe(rule: &Value) -> Vec<String> {
    let list = |name: &str| rule[name].as_array().cloned().unwrap_or_default();
    match rule["type"].as_str() {
        Some("addRules") => list("rules")
            .iter()
            .map(|r| {
                let tool = text(r, "toolName");
                match some_text(r, "ruleContent") {
                    Some(content) if tool == "Bash" => {
                        format!("Commands like {}", content.replace(":*", " …"))
                    }
                    Some(content) => format!("{tool}: {content}"),
                    None => format!("Every use of {}", tool.trim_start_matches("mcp__")),
                }
            })
            .collect(),
        Some("addDirectories") => list("directories")
            .iter()
            .filter_map(Value::as_str)
            .map(|d| format!("Files in {d}"))
            .collect(),
        Some("setMode") => vec!["All edits in the workspace".into()],
        _ => Vec::new(),
    }
}

fn windows(info: &Value) -> Vec<Value> {
    [("five_hour", "5 hour", 300), ("seven_day", "7 day", 10_080)]
        .iter()
        .filter_map(|(key, label, minutes)| {
            let window = &info["unifiedWindows"][*key];
            Some(json!({
                "label": format!("Claude · {label}"),
                "usedPercent": (window["utilization"].as_f64()? * 100.0).clamp(0.0, 100.0),
                "windowMinutes": minutes,
                "resetsAt": window["resetsAt"].as_f64().map(|s| s * 1000.0),
            }))
        })
        .collect()
}

#[cfg(test)]
#[path = "claude_tests.rs"]
mod tests;
