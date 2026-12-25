//! The Agent Client Protocol, as Antigravity speaks it: JSON-RPC, one message per line.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use dar_agent_protocol::{
    ApprovalKind, Body, Change, Context, Decision, EntryStatus, FileEdit, Outcome, Permission,
    Question, QuestionOption, Reply, Settings, Todo, TodoState, Usage,
};
use serde_json::{Value, json};
use similar::TextDiff;

use crate::dialect::*;
use crate::instructions;
use crate::state::uuid;
use crate::tools::{self, Tools};

/// What an answer of the agent belongs to.
enum Call {
    Initialize,
    Open,
    /// An option of the conversation, which not every agent or model has.
    Option(&'static str),
    Prompt,
}

struct Waiting {
    /// Nothing for a question that ended a prompt: its answer is the next prompt.
    request: Value,
    options: Value,
    /// What "always" would allow.
    key: String,
    body: Body,
}

/// Text that still grows, and the message it belongs to.
struct Said {
    message: String,
    entry: String,
    body: Body,
    text: String,
}

struct Tool {
    entry: String,
    call: Value,
    body: Body,
}

pub struct Acp {
    work: PathBuf,
    /// Given to the agent.
    dar: Tools,
    session: Option<String>,
    open: bool,
    /// What a turn waits for before it starts: the conversation and its options.
    next: Option<Say>,
    /// Said while a turn runs. The protocol has no way into a running turn.
    early: Vec<Say>,
    running: bool,
    calls: HashMap<u64, Call>,
    count: u64,
    /// Current values of the conversation's options.
    options: HashMap<String, Value>,
    /// Options asked for since the last message.
    tried: HashSet<&'static str>,
    settings: Settings,
    said: Option<Said>,
    /// The last text of a turn, which is the plan when only a plan was wanted.
    last: Option<(String, String)>,
    /// The plan came as a file.
    planned: bool,
    /// The mode the agent was told about, with everything else about Dar: true is planning.
    told: Option<bool>,
    tools: HashMap<String, Tool>,
    /// Questions the user has seen, which the agent keeps reporting about.
    questions: HashSet<String>,
    waiting: HashMap<String, Waiting>,
    always: HashSet<String>,
    todos: Option<(String, Body)>,
    usage: Option<Usage>,
}

impl Acp {
    pub fn new(work: &Path, settings: &Settings, session: Option<&str>, tools: &Tools) -> Self {
        Self {
            dar: tools.clone(),
            work: work.to_owned(),
            session: session.map(str::to_owned),
            open: false,
            next: None,
            early: Vec::new(),
            running: false,
            calls: HashMap::new(),
            count: 1,
            options: HashMap::new(),
            tried: HashSet::new(),
            settings: settings.clone(),
            said: None,
            last: None,
            planned: false,
            told: None,
            tools: HashMap::new(),
            questions: HashSet::new(),
            waiting: HashMap::new(),
            always: HashSet::new(),
            todos: None,
            usage: None,
        }
    }

    fn call(&mut self, method: &str, params: Value, call: Call, out: &mut Out) {
        let id = self.count;
        self.count += 1;
        self.calls.insert(id, call);
        out.line(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
    }

    /// The agent's own mode. Its automatic one runs commands without asking and does not say what
    /// keeps them in the workspace, so commands are always asked for here.
    fn mode(settings: &Settings) -> &'static str {
        match settings.permission {
            _ if settings.plan => "plan",
            Permission::Supervised => "default",
            Permission::Edits | Permission::Workspace | Permission::Full => "accept-edits",
        }
    }

    /// Brings the conversation's options in line, one after the other because a model decides
    /// which others there are, then sends the message.
    fn prompt(&mut self, out: &mut Out) {
        let Some(say) = &self.next else {
            return;
        };
        let model = say.settings.model.split_once('/').map(|(_, m)| m);
        let wanted = [
            ("model", model.map(str::to_owned)),
            ("thought_level", say.settings.effort.clone()),
            ("mode", Some(Self::mode(&say.settings).to_owned())),
        ];
        for (option, value) in wanted {
            let Some(value) = value else { continue };
            let known = self.options.get(option);
            if known.is_some_and(|k| *k == value.as_str())
                || (known.is_none() && option == "thought_level")
                || !self.tried.insert(option)
            {
                continue;
            }
            let params = json!({ "sessionId": self.session, "configId": option, "value": value });
            self.call(
                "session/set_config_option",
                params,
                Call::Option(option),
                out,
            );
            return;
        }
        let Some(say) = self.next.take() else {
            return;
        };
        let said = instructions::acp(&say.text, &say.settings, &mut self.told);
        let mut content = vec![json!({ "type": "text", "text": said })];
        for image in &say.images {
            content
                .push(json!({ "type": "image", "mimeType": image.media_type, "data": image.data }));
        }
        self.settings = say.settings;
        self.running = true;
        self.last = None;
        self.planned = false;
        self.usage = None;
        self.send(json!(content), out);
        out.event(Event::Began {
            message: Some(say.id).filter(|id| !id.is_empty()),
        });
    }

    fn send(&mut self, content: Value, out: &mut Out) {
        let params = json!({ "sessionId": self.session, "prompt": content });
        self.call("session/prompt", params, Call::Prompt, out);
    }

    fn know_options(&mut self, result: &Value) {
        let Some(options) = result["configOptions"].as_array() else {
            return;
        };
        self.options = options
            .iter()
            .map(|o| (text(o, "id"), o["currentValue"].clone()))
            .collect();
    }

    fn answered(&mut self, line: &Value, out: &mut Out) {
        let Some(call) = line["id"].as_u64().and_then(|id| self.calls.remove(&id)) else {
            return;
        };
        let result = &line["result"];
        let error = line.get("error").map(|e| text(e, "message"));
        match (call, error) {
            (Call::Initialize, None) => {
                let server = json!({
                    "name": tools::SERVER, "command": self.dar.program,
                    "args": self.dar.args(), "env": [],
                });
                let mut params = json!({ "cwd": self.work, "mcpServers": [server] });
                let can = &result["agentCapabilities"];
                let method = match &self.session {
                    Some(session) => {
                        params["sessionId"] = json!(session);
                        // Loading says everything again, which is ignored.
                        if can["sessionCapabilities"]["resume"].is_object() {
                            "session/resume"
                        } else {
                            "session/load"
                        }
                    }
                    None => "session/new",
                };
                self.call(method, params, Call::Open, out);
            }
            (Call::Open, None) => {
                self.open = true;
                self.session = some_text(result, "sessionId").or(self.session.take());
                self.know_options(result);
                out.event(Event::Session(self.session.clone()));
                self.prompt(out);
            }
            (Call::Open, Some(error)) if self.session.is_some() => {
                out.event(Event::Session(None));
                self.fail(
                    format!(
                        "Antigravity no longer has this conversation. Send the message again to \
                         continue in a new one. ({error})"
                    ),
                    out,
                );
            }
            (Call::Option(_), None) => {
                self.know_options(result);
                self.prompt(out);
            }
            // Without the right mode the agent could do more than it may.
            (Call::Option("thought_level"), Some(_)) => self.prompt(out),
            (Call::Prompt, None) => self.ended(result, out),
            (Call::Prompt, Some(error)) => self.finish(Outcome::Failed, error, out),
            (Call::Initialize | Call::Open | Call::Option(_), Some(error)) => self.fail(error, out),
        }
    }

    /// The message never reached the agent.
    fn fail(&mut self, error: String, out: &mut Out) {
        self.next = None;
        self.early.clear();
        out.event(Event::Began { message: None });
        out.event(Event::Ended {
            outcome: Outcome::Failed,
            error,
            usage: None,
        });
    }

    /// Text that arrives in pieces. Pieces of one message have the same `messageId`; an agent
    /// that sends none starts a new message after every tool.
    fn chunk(&mut self, update: &Value, thought: bool, out: &mut Out) {
        // A question's text repeats it for clients that show nothing else.
        if self.tools.values().any(|t| is_question(&t.body)) {
            return;
        }
        let more = text(&update["content"], "text");
        let message = format!("{thought} {}", text(update, "messageId"));
        if self.said.as_ref().is_some_and(|s| s.message != message) {
            self.close_text(out);
        }
        let said = self.said.get_or_insert_with(|| Said {
            message,
            entry: uuid(),
            body: Body::Notice {
                text: String::new(),
            },
            text: String::new(),
        });
        said.text.push_str(&more);
        let text = said.text.trim_start().to_owned();
        if text.is_empty() {
            return;
        }
        if !thought && !self.planned {
            self.last = Some((said.entry.clone(), text.clone()));
        }
        said.body = if thought {
            Body::Reasoning { text }
        } else {
            Body::Text { text }
        };
        out.entry(&said.entry, None, EntryStatus::Running, said.body.clone());
    }

    fn close_text(&mut self, out: &mut Out) {
        if let Some(mut said) = self.said.take()
            && let Body::Text { text } | Body::Reasoning { text } = &mut said.body
        {
            text.truncate(text.trim_end().len());
            out.entry(&said.entry, None, EntryStatus::Completed, said.body);
        }
    }

    /// Updates name only what changed, so a call is kept as a whole.
    fn tool(&mut self, update: &Value, out: &mut Out) {
        self.close_text(out);
        let id = text(update, "toolCallId");
        if self.questions.contains(&id) {
            return;
        }
        let tool = self.tools.entry(id.clone()).or_insert_with(|| Tool {
            entry: uuid(),
            call: json!({}),
            body: Body::Notice {
                text: String::new(),
            },
        });
        for (key, value) in update.as_object().into_iter().flatten() {
            if !value.is_null() {
                tool.call[key.as_str()] = value.clone();
            }
        }
        tool.body = body(&self.work, &tool.call);
        if self.settings.plan
            && let Some(text) = plan_file(&tool.call)
        {
            // What is said about the plan is not the plan.
            self.last = None;
            self.planned = true;
            tool.body = Body::Plan { text };
        }
        let status = match tool.call["status"].as_str() {
            Some("completed") => EntryStatus::Completed,
            Some("failed") => EntryStatus::Failed,
            _ => EntryStatus::Running,
        };
        out.entry(&tool.entry, None, status, tool.body.clone());
        if !status.open() {
            self.tools.remove(&id);
        }
    }

    fn updated(&mut self, update: &Value, out: &mut Out) {
        let kind = update["sessionUpdate"].as_str().unwrap_or_default();
        if kind == "config_option_update" {
            // One that is late would undo what was asked for since.
            if self.next.is_none() {
                self.know_options(update);
            }
            return;
        }
        // Earlier turns, told again while the conversation is loaded.
        if !self.running {
            return;
        }
        match kind {
            "agent_message_chunk" => self.chunk(update, false, out),
            "agent_thought_chunk" => self.chunk(update, true, out),
            "tool_call" | "tool_call_update" => self.tool(update, out),
            "plan" => {
                let steps = update["entries"].as_array().into_iter().flatten();
                let items = steps
                    .map(|s| Todo {
                        text: text(s, "content"),
                        state: match s["status"].as_str() {
                            Some("completed") => TodoState::Done,
                            Some("in_progress") => TodoState::Active,
                            _ => TodoState::Pending,
                        },
                    })
                    .collect();
                let body = Body::Todos { items };
                let entry = self.todos.get_or_insert_with(|| (uuid(), body.clone()));
                entry.1 = body.clone();
                out.entry(&entry.0, None, EntryStatus::Running, body);
            }
            "usage_update" => {
                let used = update["used"].as_u64().unwrap_or(0);
                if used > 0 {
                    out.event(Event::Context(Context {
                        used,
                        window: update["size"].as_u64().unwrap_or(0),
                    }));
                }
            }
            _ => {}
        }
    }

    fn ended(&mut self, result: &Value, out: &mut Out) {
        if result["usage"].is_object() {
            let n = |name: &str| result["usage"][name].as_u64().unwrap_or(0);
            let usage = self.usage.get_or_insert_default();
            let cached = n("cachedReadTokens");
            usage.input += n("inputTokens") + cached + n("cachedWriteTokens");
            usage.cached += cached;
            usage.output += n("outputTokens");
        }
        let question = self.tools.iter().find(|(_, t)| is_question(&t.body));
        if result["stopReason"] == "end_turn"
            && let Some(id) = question.map(|(id, _)| id.clone())
            && let Some(tool) = self.tools.remove(&id)
        {
            self.close_text(out);
            self.questions.insert(id);
            self.wait(
                tool.entry,
                Value::Null,
                &Value::Null,
                String::new(),
                tool.body,
                out,
            );
            return;
        }
        let (outcome, error) = match result["stopReason"].as_str() {
            Some("cancelled") => (Outcome::Cancelled, ""),
            Some("refusal") => (Outcome::Failed, "The agent refused to go on."),
            Some("max_tokens") => (Outcome::Failed, "The answer became too long."),
            Some("max_turn_requests") => (Outcome::Failed, "The agent took too many steps."),
            // Antigravity says this instead of failing.
            _ if self.last.as_ref().is_some_and(|(_, t)| t.starts_with('⚠')) => {
                (Outcome::Failed, "")
            }
            _ => (Outcome::Completed, ""),
        };
        self.finish(outcome, error.into(), out);
    }

    fn finish(&mut self, outcome: Outcome, error: String, out: &mut Out) {
        self.running = false;
        self.close_text(out);
        if let Some((entry, text)) = self.last.take()
            && self.settings.plan
            && outcome == Outcome::Completed
        {
            out.entry(&entry, None, EntryStatus::Completed, Body::Plan { text });
        }
        for (_, tool) in self.tools.drain() {
            out.entry(&tool.entry, None, EntryStatus::Cancelled, tool.body);
        }
        self.cancel(out);
        if let Some((id, body)) = self.todos.take() {
            out.entry(&id, None, EntryStatus::Completed, body);
        }
        out.event(Event::Ended {
            outcome,
            error,
            usage: self.usage.take(),
        });
        if !self.early.is_empty() {
            let say = self.early.remove(0);
            self.take(say, out);
        }
    }

    fn take(&mut self, say: Say, out: &mut Out) {
        self.next = Some(say);
        self.tried.clear();
        if self.open {
            self.prompt(out);
        }
    }

    fn cancel(&mut self, out: &mut Out) {
        for (entry, w) in std::mem::take(&mut self.waiting) {
            out.entry(&entry, None, EntryStatus::Cancelled, w.body);
            respond(w.request, json!({ "outcome": "cancelled" }), out);
        }
    }

    fn asked(&mut self, line: &Value, out: &mut Out) {
        let request = line["id"].clone();
        let params = &line["params"];
        if line["method"] != "session/request_permission" {
            let error = json!({ "code": -32601, "message": "Not supported by Dar." });
            out.line(json!({ "jsonrpc": "2.0", "id": request, "error": error }));
            return;
        }
        let call = &params["toolCall"];
        let options = &params["options"];
        // More than one way to say yes is a question, not an approval.
        let choices = list(options)
            .filter(|o| !text(o, "kind").starts_with("reject"))
            .count();
        let yes = pick(options, &["allow_once", "allow_always"]);
        if choices > 2 || yes.is_none() {
            let question = Question {
                id: "answer".into(),
                header: String::new(),
                question: text(call, "title"),
                options: list(options)
                    .map(|o| QuestionOption {
                        label: text(o, "name"),
                        description: String::new(),
                    })
                    .collect(),
                multiple: false,
                secret: false,
                link: None,
            };
            let body = Body::Question {
                questions: vec![question],
                answers: BTreeMap::new(),
            };
            self.wait(uuid(), request, options, String::new(), body, out);
            return;
        }
        let shown = body(&self.work, call);
        let (what, title, detail, remember) = match &shown {
            Body::Command { command, .. } => (
                ApprovalKind::Command,
                "Run a command".to_owned(),
                command.clone(),
                "This command, until the agent restarts",
            ),
            Body::Edit { files } => {
                let paths: Vec<&str> = files.iter().map(|f| f.path.as_str()).collect();
                (
                    ApprovalKind::Edit,
                    "Change files".to_owned(),
                    paths.join("\n"),
                    "Edits of these files, until the agent restarts",
                )
            }
            Body::Tool {
                name,
                summary,
                input,
                ..
            } => {
                let fetch = call["kind"] == "fetch";
                let kind = if fetch {
                    ApprovalKind::Network
                } else {
                    ApprovalKind::Tool
                };
                let detail = if summary.is_empty() { input } else { summary };
                (
                    kind,
                    format!("Use {name}"),
                    detail.clone(),
                    "The same again, until the agent restarts",
                )
            }
            _ => return,
        };
        let key = format!("{what:?} {title} {detail}");
        // Dar's own tools do no more than the thread may.
        let own = matches!(&shown, Body::Tool { server: Some(s), .. } if s == crate::tools::SERVER);
        if own
            || self.settings.permission == Permission::Full && !self.settings.plan
            || self.always.contains(&key)
        {
            respond(request, selected(yes), out);
            return;
        }
        let body = Body::Approval {
            what,
            title,
            detail,
            reason: some_text(&call["rawInput"], "toolSummary"),
            remember: Some(remember.into()),
            decision: None,
        };
        self.wait(uuid(), request, options, key, body, out);
    }

    fn wait(
        &mut self,
        entry: String,
        request: Value,
        options: &Value,
        key: String,
        body: Body,
        out: &mut Out,
    ) {
        out.entry(&entry, None, EntryStatus::Waiting, body.clone());
        self.waiting.insert(
            entry,
            Waiting {
                request,
                options: options.clone(),
                key,
                body,
            },
        );
    }
}

impl Dialect for Acp {
    fn start(&mut self, out: &mut Out) {
        let params = json!({
            "protocolVersion": 1,
            "clientInfo": { "name": "dar", "title": "Dar", "version": env!("CARGO_PKG_VERSION") },
            "clientCapabilities": {
                "fs": { "readTextFile": false, "writeTextFile": false }, "terminal": false,
            },
        });
        self.call("initialize", params, Call::Initialize, out);
    }

    fn say(&mut self, say: Say, out: &mut Out) {
        if self.running || self.next.is_some() {
            self.early.push(say);
        } else {
            self.take(say, out);
        }
    }

    fn reply(&mut self, entry_id: &str, reply: Reply, out: &mut Out) {
        let Some(mut w) = self.waiting.remove(entry_id) else {
            return;
        };
        let mut status = EntryStatus::Completed;
        let outcome = match (reply, &mut w.body) {
            (Reply::Decide { decision, message }, Body::Approval { decision: made, .. }) => {
                *made = Some(decision);
                if decision == Decision::Deny {
                    status = EntryStatus::Cancelled;
                    // A refusal has no place for words, so they become the next message.
                    if !message.trim().is_empty() {
                        self.early.push(Say {
                            id: String::new(),
                            text: message,
                            images: Vec::new(),
                            settings: self.settings.clone(),
                        });
                    }
                    selected(pick(&w.options, &["reject_once", "reject_always"]))
                } else {
                    if decision == Decision::Always {
                        self.always.insert(w.key);
                    }
                    // What the agent itself would remember may outlive this thread.
                    selected(pick(&w.options, &["allow_once", "allow_always"]))
                }
            }
            (
                Reply::Answer { answers },
                Body::Question {
                    questions,
                    answers: given,
                },
            ) if w.request.is_null() => {
                let said: Vec<String> = questions
                    .iter()
                    .filter_map(|q| {
                        Some(format!(
                            "{}\n{}",
                            q.question,
                            answers.get(&q.id)?.join(", ")
                        ))
                    })
                    .collect();
                *given = answers;
                out.entry(entry_id, None, status, w.body);
                let said = said.join("\n\n");
                self.send(json!([{ "type": "text", "text": said }]), out);
                return;
            }
            (Reply::Answer { answers }, Body::Question { answers: given, .. }) => {
                let chosen = answers.get("answer").and_then(|a| a.first());
                let option = list(&w.options)
                    .find(|o| chosen.is_some_and(|c| o["name"] == c.as_str()))
                    .map(|o| o["optionId"].clone());
                *given = answers;
                selected(option)
            }
            _ => json!({ "outcome": "cancelled" }),
        };
        out.entry(entry_id, None, status, w.body);
        respond(w.request, outcome, out);
    }

    fn stop(&mut self, out: &mut Out) {
        self.early.clear();
        let between = self.waiting.values().any(|w| w.request.is_null());
        self.cancel(out);
        if between {
            self.finish(Outcome::Cancelled, String::new(), out);
        } else if self.running {
            let params = json!({ "sessionId": self.session });
            out.line(json!({ "jsonrpc": "2.0", "method": "session/cancel", "params": params }));
        }
    }

    fn line(&mut self, line: Value, out: &mut Out) {
        match line["method"].as_str() {
            Some(_) if !line["id"].is_null() => self.asked(&line, out),
            Some("session/update") => self.updated(&line["params"]["update"], out),
            Some(_) => {}
            None => self.answered(&line, out),
        }
    }
}

fn pick(options: &Value, kinds: &[&str]) -> Option<Value> {
    kinds.iter().find_map(|kind| {
        let option = list(options).find(|o| o["kind"] == *kind)?;
        Some(option["optionId"].clone())
    })
}

fn selected(option: Option<Value>) -> Value {
    match option {
        Some(id) => json!({ "outcome": "selected", "optionId": id }),
        None => json!({ "outcome": "cancelled" }),
    }
}

fn is_question(body: &Body) -> bool {
    matches!(body, Body::Question { .. })
}

fn respond(request: Value, outcome: Value, out: &mut Out) {
    if request.is_null() {
        return;
    }
    out.line(json!({ "jsonrpc": "2.0", "id": request, "result": { "outcome": outcome } }));
}

/// The text of a plan, which Antigravity writes to a file among its own.
fn plan_file(call: &Value) -> Option<String> {
    list(&call["content"])
        .find(|c| {
            c["path"]
                .as_str()
                .is_some_and(|p| p.contains("/brain/") && p.ends_with(".md"))
        })
        .and_then(|c| some_text(c, "newText"))
}

/// Questions Antigravity asks with a tool of its own.
fn questions(input: &Value) -> Option<Body> {
    let questions: Vec<Question> = list(&input["questions"])
        .enumerate()
        .map(|(i, q)| Question {
            id: i.to_string(),
            header: String::new(),
            question: text(q, "question"),
            options: list(&q["options"])
                .filter_map(Value::as_str)
                .map(|o| QuestionOption {
                    label: o.to_owned(),
                    description: String::new(),
                })
                .collect(),
            multiple: q["is_multi_select"] == true,
            secret: false,
            link: None,
        })
        .collect();
    let answers = BTreeMap::new();
    (!questions.is_empty()).then_some(Body::Question { questions, answers })
}

/// What a tool call is about.
fn body(work: &Path, call: &Value) -> Body {
    let input = &call["rawInput"];
    if call["name"] == "ask_question"
        && let Some(body) = questions(input)
    {
        return body;
    }
    let title = text(call, "title");
    let said: Vec<&str> = list(&call["content"])
        .filter_map(|c| c["content"]["text"].as_str())
        .collect();
    let place = list(&call["locations"])
        .map(|l| relative(work, l["path"].as_str().unwrap_or_default()))
        .collect::<Vec<_>>();
    if call["name"] == "call_mcp_tool" {
        return Body::Tool {
            name: text(input, "ToolName"),
            server: some_text(input, "ServerName"),
            summary: String::new(),
            input: pretty(&input["Arguments"]),
            output: said.join("\n"),
        };
    }
    match call["kind"].as_str() {
        Some("execute") => {
            let command = ["CommandLine", "command"]
                .iter()
                .find_map(|k| some_text(input, k))
                .unwrap_or(title);
            Body::Command {
                command,
                description: some_text(input, "toolSummary").or(some_text(input, "description")),
                output: plain_output(&said.join("\n")),
                truncated: false,
                exit_code: call["rawOutput"]["exit_code"].as_i64(),
                background: false,
            }
        }
        Some("edit" | "delete" | "move") if !place.is_empty() => {
            let mut files: Vec<FileEdit> = list(&call["content"])
                .filter(|c| c["type"] == "diff")
                .map(|c| {
                    let path = relative(work, c["path"].as_str().unwrap_or_default());
                    let new = text(c, "newText");
                    match c["oldText"].as_str() {
                        None => file_edit(path, Change::Added, whole(Change::Added, &new)),
                        Some(old) => file_edit(path, Change::Modified, hunks(old, &new)),
                    }
                })
                .collect();
            if files.is_empty() {
                let change = match call["kind"].as_str() {
                    Some("delete") => Change::Deleted,
                    _ => Change::Modified,
                };
                files = place
                    .into_iter()
                    .map(|p| file_edit(p, change, String::new()))
                    .collect();
            }
            limit_diffs(&mut files);
            Body::Edit { files }
        }
        _ => Body::Tool {
            name: some_text(call, "name")
                .map(|n| n.replace('_', " "))
                .unwrap_or_else(|| "tool".into()),
            server: None,
            summary: title,
            input: pretty(input),
            output: said.join("\n"),
        },
    }
}

/// The hunks between two versions of a whole file.
fn hunks(old: &str, new: &str) -> String {
    TextDiff::configure()
        .timeout(std::time::Duration::from_millis(300))
        .diff_lines(old, new)
        .unified_diff()
        .context_radius(3)
        .missing_newline_hint(false)
        .to_string()
}

/// The output without the words Antigravity puts around it for its model.
fn plain_output(said: &str) -> String {
    let said = said.replace('\r', "");
    if !said.starts_with("Command exited with code") {
        return said;
    }
    match said.split_once("\n\nCommand output:\n") {
        Some((_, output)) => output.to_owned(),
        None => String::new(),
    }
}

/// Models from the answer to `session/new`, each with the efforts it is offered in.
pub fn models(session: &Value) -> Vec<dar_agent_protocol::ModelInfo> {
    let option = |id: &str| list(&session["configOptions"]).find(|o| o["id"] == id);
    let Some(models) = option("model") else {
        return Vec::new();
    };
    let effort = option("thought_level").and_then(|o| some_text(o, "currentValue"));
    let variants: Vec<&str> = list(&session["models"]["availableModels"])
        .filter_map(|m| m["modelId"].as_str())
        .collect();
    list(&models["options"])
        .map(|o| {
            let id = text(o, "value");
            let efforts: Vec<String> = ["low", "medium", "high", "xhigh"]
                .iter()
                .filter(|e| variants.contains(&format!("{id}-{e}").as_str()))
                .map(|e| (*e).to_owned())
                .collect();
            dar_agent_protocol::ModelInfo {
                is_default: models["currentValue"] == id.as_str(),
                name: text(o, "name"),
                default_effort: effort.clone().filter(|e| efforts.contains(e)),
                efforts,
                id: format!("antigravity/{id}"),
            }
        })
        .collect()
}

#[cfg(test)]
#[path = "acp_tests.rs"]
mod tests;
