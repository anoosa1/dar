//! A PC for the `agent_pc` suites: the real `dar-runner` in its own home, with a stand-in for
//! Claude Code, and a page's live connection.

use super::agent_git_support::{create_app_password, run_git};
use dar_acceptance::instance::fixture_command;
use dar_acceptance::prelude::*;
use dar_acceptance::session::client;
use dar_acceptance::stack::{stack, terminate};
use futures_util::{SinkExt, StreamExt};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command, ExitCode, Stdio};
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

const PATIENCE: Duration = Duration::from_secs(30);

pub struct Pc {
    pub home: PathBuf,
    pub work: PathBuf,
    service: Option<Child>,
    web: Option<Child>,
}

impl Drop for Pc {
    fn drop(&mut self) {
        self.stop();
        if let Some(web) = self.web.take() {
            terminate(web, Duration::from_secs(1));
        }
    }
}

impl Pc {
    /// A home with a Git repository `work` and Claude Code installed.
    pub fn new(t: &Ctx) -> Result<Self> {
        let home = t.temp("pc")?.canonicalize()?;
        let work = home.join("work");
        fs::create_dir(&work)?;
        let bin = home.join("bin");
        let script = fixture_command(&bin, "pc-claude", &[])?;
        fs::rename(script, bin.join("claude"))?;
        // The user's login shell, without the settings of the machine the suite runs on.
        let shell = bin.join("shell");
        fs::write(&shell, "#!/bin/sh\nshift\nexec /bin/sh \"$@\"\n")?;
        fs::set_permissions(&shell, fs::metadata(bin.join("claude"))?.permissions())?;
        let pc = Self {
            home,
            work,
            service: None,
            web: None,
        };
        fs::write(pc.work.join("read.me"), "one\n")?;
        pc.git(&["init", "-q", "-b", "main"])?;
        pc.git(&["add", "."])?;
        pc.git(&["commit", "-q", "-m", "First"])?;
        Ok(pc)
    }

    fn command(&self, program: impl AsRef<std::ffi::OsStr>) -> Result<Command> {
        let mut path = self.home.join("bin").into_os_string();
        path.push(":");
        path.push(std::env::var_os("PATH").context("PATH")?);
        let mut command = Command::new(program);
        command
            .env("PATH", path)
            .env("HOME", &self.home)
            .env("SHELL", self.home.join("bin/shell"))
            .env("XDG_CONFIG_HOME", self.home.join("config"))
            .env("XDG_STATE_HOME", self.home.join("state"))
            .env("XDG_RUNTIME_DIR", self.home.join("run"))
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .envs([
                ("GIT_AUTHOR_NAME", "PC"),
                ("GIT_AUTHOR_EMAIL", "pc@example.test"),
                ("GIT_COMMITTER_NAME", "PC"),
                ("GIT_COMMITTER_EMAIL", "pc@example.test"),
            ]);
        Ok(command)
    }

    pub fn git(&self, args: &[&str]) -> Result<String> {
        let output = self
            .command("git")?
            .args(args)
            .current_dir(&self.work)
            .output()?;
        ensure!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    }

    pub fn runner(&self) -> Result<Command> {
        self.command(stack().artifacts.runtime.with_file_name("dar-runner"))
    }

    /// `dar-runner connect` until it shows its code; it ends once a page confirms that.
    pub fn begin(&self, base: &str) -> Result<(Child, String)> {
        let mut child = self
            .runner()?
            .args(["connect", base])
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()?;
        let mut lines = BufReader::new(child.stdout.take().context("output")?).lines();
        let mut code = None;
        for line in lines.by_ref() {
            if let Some((_, c)) = line?.split_once("/agent?connect=") {
                code = Some(c.to_owned());
                break;
            }
        }
        // The rest of what it prints goes nowhere, but must have somewhere to go.
        std::thread::spawn(move || lines.for_each(drop));
        Ok((child, code.context("a code")?))
    }

    /// `dar-runner connect`, confirmed on a page; answers the PC's ID.
    pub async fn connect(&self, session: &Session) -> Result<String> {
        let (mut child, code) = self.begin(&session.base)?;
        let route = format!("/api/v1/agent/pair/{code}");
        let asked = session.get_json(&route).await?;
        assert_eq!(asked["known"], false);
        let runner = session
            .post(&route, &json!({ "name": "Desk" }))
            .await?
            .expect(200)?
            .json()?;
        assert_eq!(runner["name"], "Desk");
        let done = tokio::task::spawn_blocking(move || child.wait()).await??;
        ensure!(done.success(), "dar-runner connect failed");
        let id = runner["id"].as_str().context("ID")?.to_owned();
        Ok(id)
    }

    pub fn start(&mut self) -> Result<()> {
        let log = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.home.join("runner.log"))?;
        let service = self
            .runner()?
            .arg("serve")
            .stdout(log.try_clone()?)
            .stderr(log)
            .spawn()?;
        self.service = Some(service);
        Ok(())
    }

    /// A web server in the project's folder; answers its port.
    pub fn serve(&mut self) -> Result<u16> {
        let script = fixture_command(&self.home.join("bin"), "pc-web", &[])?;
        let mut web = self
            .command(script)?
            .current_dir(&self.work)
            .stdout(Stdio::piped())
            .spawn()?;
        let mut line = String::new();
        BufReader::new(web.stdout.take().context("output")?).read_line(&mut line)?;
        self.web = Some(web);
        Ok(line.trim().parse()?)
    }

    /// What was ordered on the page of `serve`.
    pub fn orders(&self) -> String {
        fs::read_to_string(self.home.join("orders")).unwrap_or_default()
    }

    pub fn stop(&mut self) {
        if let Some(service) = self.service.take() {
            terminate(service, Duration::from_secs(5));
        }
    }

    pub fn kill(&mut self) -> Result<()> {
        if let Some(mut service) = self.service.take() {
            service.kill()?;
            service.wait()?;
        }
        Ok(())
    }
}

/// A program on the PC that uses its threads through the runner, such as `aagent`.
pub struct Program {
    from: BufReader<UnixStream>,
    calls: u64,
    /// What it heard that no call was waiting for.
    pub heard: Vec<Value>,
}

impl Program {
    pub fn open(pc: &Pc) -> Result<Self> {
        // A socket's address must be short; through its open folder it always is.
        let folder = fs::File::open(pc.home.join("state/dar-runner/app"))?;
        let near = format!("/proc/self/fd/{}/socket", folder.as_raw_fd());
        let stream = UnixStream::connect(near)?;
        stream.set_read_timeout(Some(Duration::from_secs(20)))?;
        Ok(Self {
            from: BufReader::new(stream),
            calls: 0,
            heard: Vec::new(),
        })
    }

    fn next(&mut self) -> Result<Value> {
        let mut line = String::new();
        ensure!(self.from.read_line(&mut line)? > 0, "the runner hung up");
        Ok(serde_json::from_str(&line)?)
    }

    /// Asks Dar (`to` is `dar`) or the PC (`pc`).
    pub fn ask(&mut self, to: &str, method: &str, params: Value) -> Result<Value> {
        self.calls += 1;
        let id = self.calls;
        let call = json!({ "id": id, "to": to, "request": { "method": method, "params": params } });
        self.from
            .get_mut()
            .write_all(format!("{call}\n").as_bytes())?;
        loop {
            let event = self.next()?;
            if event["type"] == "answer" && event["id"] == id {
                ensure!(event["error"].is_null(), "{method}: {}", event["error"]);
                return Ok(event["result"].clone());
            }
            self.heard.push(event);
        }
    }

    /// Reads until something like this is heard.
    pub fn until(&mut self, ready: impl Fn(&Value) -> bool) -> Result<Value> {
        loop {
            if let Some(at) = self.heard.iter().position(&ready) {
                return Ok(self.heard.drain(..=at).next_back().expect("heard"));
            }
            let event = self.next()?;
            self.heard.push(event);
        }
    }
}

/// `WS /api/v1/agent/live`, keeping what a page would show.
pub struct Page {
    socket: WebSocketStream<MaybeTlsStream<TcpStream>>,
    pub thread: String,
    pub state: Value,
    pub entries: Vec<Value>,
    pub runner: Value,
    /// How often text arrived in pieces.
    pub appended: usize,
}

impl Page {
    pub async fn open(session: &Session, thread: &str) -> Result<Self> {
        let address = session.url("/api/v1/agent/live").replacen("http", "ws", 1);
        let mut request = address.into_client_request()?;
        let headers = request.headers_mut();
        headers.insert("cookie", session.cookie.parse()?);
        headers.insert("origin", session.base.parse()?);
        let (socket, _) = tokio_tungstenite::connect_async(request).await?;
        let mut page = Self {
            socket,
            thread: thread.to_owned(),
            state: Value::Null,
            entries: Vec::new(),
            runner: Value::Null,
            appended: 0,
        };
        let watch = json!({ "type": "watch", "threadId": thread }).to_string();
        page.socket.send(Message::text(watch)).await?;
        while page.next().await?["type"] != "watching" {}
        let now = session
            .get_json(&format!("/api/v1/agent/threads/{thread}/entries"))
            .await?;
        page.state = now["state"].clone();
        page.entries = now["entries"].as_array().context("entries")?.clone();
        Ok(page)
    }

    async fn next(&mut self) -> Result<Value> {
        let text = async {
            loop {
                match self.socket.next().await.context("the page was let go")?? {
                    Message::Text(text) => return Ok::<_, Error>(text),
                    _ => continue,
                }
            }
        };
        let Ok(text) = tokio::time::timeout(PATIENCE, text).await else {
            bail!("nothing more happened: {} {:#?}", self.state, self.entries);
        };
        let event: Value = serde_json::from_str(&text?)?;
        if event["type"] == "runner" {
            self.runner = event["runner"].clone();
        }
        if event["threadId"] != self.thread.as_str() {
            return Ok(event);
        }
        match event["type"].as_str() {
            Some("state") => self.state = event["state"].clone(),
            Some("entry") => {
                let entry = event["entry"].clone();
                match self.entries.iter_mut().find(|e| e["id"] == entry["id"]) {
                    Some(old) => *old = entry,
                    None => self.entries.push(entry),
                }
            }
            Some("removed") => {
                let from = event["from"].as_u64();
                self.entries.retain(|e| e["sequence"].as_u64() < from);
            }
            Some("append") => {
                let entry = self
                    .entries
                    .iter_mut()
                    .find(|e| e["id"] == event["entryId"]);
                let body = &mut entry.context("an entry to append to")?["body"];
                let field = if body["kind"] == "command" {
                    "output"
                } else {
                    "text"
                };
                let mut text = body[field].as_str().unwrap_or_default().to_owned();
                assert_eq!(event["from"], text.len());
                text += event["text"].as_str().unwrap_or_default();
                body[field] = json!(text);
                self.appended += 1;
            }
            _ => {}
        }
        Ok(event)
    }

    /// Follows the thread until `ready`.
    pub async fn until(&mut self, ready: impl Fn(&Self) -> bool) -> Result<()> {
        while !ready(self) {
            self.next().await?;
        }
        Ok(())
    }

    /// Follows the thread until this many turns ended, whatever became of them.
    pub async fn turns(&mut self, count: usize) -> Result<&Value> {
        self.until(|p| p.state["status"] == "idle" && p.of("turn").len() >= count)
            .await?;
        assert_eq!(self.of("turn").len(), count);
        Ok(self.of("turn")[count - 1])
    }

    /// Follows the thread until something waits for a person.
    pub async fn waiting(&mut self) -> Result<Value> {
        let open = |p: &Self| p.entries.iter().find(|e| e["status"] == "waiting").cloned();
        self.until(|p| p.state["status"] == "waiting" && open(p).is_some())
            .await?;
        open(self).context("a card")
    }

    pub fn of(&self, kind: &str) -> Vec<&Value> {
        self.entries
            .iter()
            .filter(|e| e["body"]["kind"] == kind)
            .collect()
    }

    pub fn texts(&self) -> Vec<&str> {
        self.of("text")
            .iter()
            .filter_map(|e| e["body"]["text"].as_str())
            .collect()
    }
}

/// Requests of a page about one thread.
pub struct Thread<'a> {
    pub session: &'a Session,
    pub id: String,
}

impl Thread<'_> {
    pub fn route(&self, rest: &str) -> String {
        format!("/api/v1/agent/threads/{}{rest}", self.id)
    }

    pub async fn send(&self, content: &str, extra: Value) -> Result<Value> {
        let mut body = json!({
            "id": uuid(), "content": content,
            "settings": { "model": "claude/fixture", "permission": "supervised", "plan": false },
        });
        for (name, value) in extra.as_object().into_iter().flatten() {
            body[name] = value.clone();
        }
        self.post("/send", body).await
    }

    pub async fn post(&self, rest: &str, body: Value) -> Result<Value> {
        self.session
            .post(&self.route(rest), &body)
            .await?
            .expect(200)?
            .json()
    }

    pub async fn ask(&self, method: &str, params: Value) -> Result<Value> {
        self.post("/request", json!({ "method": method, "params": params }))
            .await
    }

    pub async fn reply(&self, entry: &Value, reply: Value) -> Result<Value> {
        let id = entry["id"].as_str().context("entry ID")?;
        self.post(&format!("/entries/{id}/reply"), reply).await
    }

    /// Terminal output until it contains `text`.
    pub async fn terminal(&self, text: &str) -> Result<String> {
        let mut after = 0;
        let mut all = String::new();
        let deadline = tokio::time::Instant::now() + PATIENCE;
        while !all.contains(text) {
            ensure!(
                tokio::time::Instant::now() < deadline,
                "no {text:?} in {all:?}"
            );
            let read = self
                .session
                .get_json(&self.route(&format!("/terminal?after={after}")))
                .await?;
            let data = read["data"].as_str().context("terminal data")?;
            all += &String::from_utf8_lossy(&unbase64(data)?);
            after = read["end"].as_u64().context("terminal end")?;
        }
        Ok(all)
    }
}

fn unbase64(data: &str) -> Result<Vec<u8>> {
    use base64::Engine;
    Ok(base64::engine::general_purpose::STANDARD.decode(data)?)
}

/// A request of a program, not of a page.
pub async fn as_program(base: &str, path: &str, token: &str) -> Result<u16> {
    let response = client()
        .get(format!("{base}{path}"))
        .bearer_auth(token)
        .send()
        .await?;
    Ok(response.status().as_u16())
}

/// A shop with one form: what is ordered is shown, and written down.
pub fn web_fixture() -> ExitCode {
    let orders = PathBuf::from(std::env::var_os("HOME").expect("HOME")).join("orders");
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
    println!("{}", listener.local_addr().expect("address").port());
    for stream in listener.incoming() {
        let Ok(mut stream) = stream else { continue };
        let mut line = String::new();
        if BufReader::new(&stream).read_line(&mut line).is_err() {
            continue;
        }
        let path = line.split(' ').nth(1).unwrap_or_default();
        if let Some(name) = path.strip_prefix("/order/") {
            let mut known = fs::read_to_string(&orders).unwrap_or_default();
            known.push_str(&format!("{name}\n"));
            fs::write(&orders, known).expect("orders");
        }
        let body = include_str!("agent_pc_shop.html");
        let _ = write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
    }
    ExitCode::SUCCESS
}

/// Claude Code as the runner sees it. The first word of a message says what the turn does.
pub fn claude_fixture(args: &[String]) -> ExitCode {
    let home = PathBuf::from(std::env::var_os("HOME").expect("HOME"));
    assert!(std::env::var_os("XDG_CONFIG_HOME").is_some());
    let resumed = args
        .iter()
        .position(|a| a == "--resume")
        .map(|at| args[at + 1].clone());
    let servers = args
        .iter()
        .position(|a| a == "--mcp-config")
        .map(|at| args[at + 1].as_str());
    let mut claude = Stand {
        server: serde_json::from_str(servers.unwrap_or("null")).expect("servers"),
        known: home.join("claude-session"),
        session: resumed.clone().unwrap_or_else(uuid),
        resumed: resumed.is_some(),
        waiting: None,
    };
    let stored = fs::read_to_string(&claude.known).unwrap_or_default();
    for line in std::io::stdin().lines() {
        let line: Value = serde_json::from_str(&line.expect("a line")).expect("JSON");
        if resumed.as_ref().is_some_and(|r| *r != stored) && line["type"] == "user" {
            say(
                json!({ "type": "result", "subtype": "error_during_execution", "is_error": true,
                "errors": [format!("No conversation found with session ID: {}", claude.session)], "usage": {} }),
            );
            return ExitCode::from(1);
        }
        claude.line(&line);
    }
    ExitCode::SUCCESS
}

struct Stand {
    /// How to start Dar's tools.
    server: Value,
    known: PathBuf,
    session: String,
    resumed: bool,
    /// What the turn waits for: `stop`, or the tool a person decides about.
    waiting: Option<&'static str>,
}

fn say(line: Value) {
    let mut out = std::io::stdout().lock();
    writeln!(out, "{line}")
        .and_then(|()| out.flush())
        .expect("output");
}

fn stream(event: Value) {
    say(json!({ "type": "stream_event", "parent_tool_use_id": null, "event": event }));
}

fn assistant(content: Value) {
    say(
        json!({ "type": "assistant", "parent_tool_use_id": null, "message": { "model": "fixture", "content": [content],
        "usage": { "input_tokens": 2, "cache_read_input_tokens": 98, "output_tokens": 10 } } }),
    );
}

fn tool(id: &str, content: &str, error: bool) {
    say(
        json!({ "type": "user", "parent_tool_use_id": null, "message": { "content": [
        { "type": "tool_result", "tool_use_id": id, "content": content, "is_error": error }] } }),
    );
}

fn text(text: &str) {
    stream(json!({ "type": "content_block_start", "content_block": { "type": "text" } }));
    for piece in text.split_inclusive(' ') {
        stream(
            json!({ "type": "content_block_delta", "delta": { "type": "text_delta", "text": piece } }),
        );
        std::thread::sleep(Duration::from_millis(80));
    }
    assistant(json!({ "type": "text", "text": text }));
}

fn end(subtype: &str) {
    say(
        json!({ "type": "result", "subtype": subtype, "is_error": subtype != "success", "result": "",
        "usage": { "input_tokens": 2, "output_tokens": 7 }, "modelUsage": { "fixture": { "contextWindow": 200_000 } } }),
    );
}

/// A turn with one of everything: thoughts, a list, commands, an edit, a subagent and an answer.
fn work() {
    let call = |id: &str, name: &str, input: Value| {
        assistant(json!({ "type": "tool_use", "id": id, "name": name, "input": input }));
    };
    stream(json!({ "type": "content_block_start", "content_block": { "type": "thinking" } }));
    let thought = "The file has one line. I add another one and look at the result.";
    stream(
        json!({ "type": "content_block_delta", "delta": { "type": "thinking_delta", "thinking": thought } }),
    );
    assistant(json!({ "type": "thinking", "thinking": thought }));
    text("I look at the project first.");
    call(
        "list",
        "TodoWrite",
        json!({ "todos": [
        { "content": "Read the file", "status": "completed" },
        { "content": "Add a line", "status": "in_progress" },
        { "content": "Check it", "status": "pending" }] }),
    );
    tool("list", "ok", false);
    call("read", "Read", json!({ "file_path": "read.me" }));
    tool("read", "1\tone", false);
    call(
        "test",
        "Bash",
        json!({ "command": "cat read.me && ls -la", "description": "Shows the folder" }),
    );
    tool(
        "test",
        "\u{1b}[32mone\u{1b}[0m\n-rw-r--r-- 1 pc pc 4 read.me",
        false,
    );
    call("fail", "Bash", json!({ "command": "grep two read.me" }));
    tool("fail", "Exit code 1", true);
    fs::write("read.me", "one\ntwo\n").expect("a file");
    call(
        "edit",
        "Edit",
        json!({ "file_path": "read.me", "old_string": "one\n", "new_string": "one\ntwo\n" }),
    );
    tool("edit", "The file was updated.", false);
    call(
        "helper",
        "Agent",
        json!({ "description": "Check the wording", "prompt": "Read read.me and say if it is clear." }),
    );
    tool("helper", "It is clear.", false);
    text(
        "Done. `read.me` now has a second line:\n\n```\none\ntwo\n```\n\n| Line | Text |\n| --- | --- |\n| 1 | one |\n| 2 | two |",
    );
}

fn ask(name: &str, input: Value) {
    say(
        json!({ "type": "control_request", "request_id": name, "request": {
        "subtype": "can_use_tool", "tool_name": name, "input": input } }),
    );
}

impl Stand {
    /// Calls one of Dar's tools like Claude Code: through the server it was told to start.
    fn call(&self, name: &str, input: Value) -> String {
        let server = &self.server["mcpServers"]["dar"];
        let args = server["args"].as_array().expect("arguments");
        let mut child = Command::new(server["command"].as_str().expect("a command"))
            .args(args.iter().filter_map(Value::as_str))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("Dar's tools");
        let mut to = child.stdin.take().expect("input");
        let mut lines = BufReader::new(child.stdout.take().expect("output")).lines();
        let mut call = |id: u32, method: &str, params: Value| {
            let line = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
            writeln!(to, "{line}").expect("a call");
            let answer = lines.next().expect("an answer").expect("a line");
            serde_json::from_str::<Value>(&answer).expect("JSON")["result"].take()
        };
        let version = json!({ "protocolVersion": "2025-06-18", "capabilities": {} });
        assert_eq!(call(1, "initialize", version)["serverInfo"]["name"], "dar");
        let answer = call(2, "tools/call", json!({ "name": name, "arguments": input }));
        drop(to);
        child.wait().expect("the end");
        answer["content"][0]["text"]
            .as_str()
            .unwrap_or_default()
            .into()
    }

    fn line(&mut self, line: &Value) {
        match line["type"].as_str() {
            Some("control_request") => {
                let request = &line["request"];
                let answer = match request["subtype"].as_str() {
                    Some("initialize") => json!({
                        "account": { "email": "pc@example.test" },
                        "commands": [{ "name": "review", "description": "Looks at the changes", "argumentHint": "" }],
                        "models": [{ "value": "fixture", "displayName": "Fixture", "supportedEffortLevels": ["low", "high"] }],
                    }),
                    _ => json!({}),
                };
                say(json!({ "type": "control_response", "response": {
                    "subtype": "success", "request_id": line["request_id"], "response": answer } }));
                if request["subtype"] == "interrupt" && self.waiting.take().is_some() {
                    end("error_during_execution");
                }
            }
            Some("control_response") => {
                let response = &line["response"]["response"];
                let allowed = response["behavior"] == "allow";
                match self.waiting.take() {
                    Some("Bash") if allowed => {
                        fs::write("run.txt", "ran\n").expect("a file");
                        tool("t", "ran", false);
                        text("It ran.");
                    }
                    Some("Bash") => {
                        tool("t", "no", true);
                        text(&format!(
                            "Not run: {}",
                            response["message"].as_str().unwrap_or_default()
                        ));
                    }
                    Some(_) => text(&format!(
                        "You chose {}.",
                        response["updatedInput"]["answers"]["Which?"]
                    )),
                    None => return,
                }
                end("success");
            }
            Some("user") => self.message(line),
            _ => {}
        }
    }

    fn message(&mut self, line: &Value) {
        let said: String = match &line["message"]["content"] {
            Value::String(text) => text.clone(),
            blocks => blocks
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|b| b["text"].as_str())
                .collect(),
        };
        let taken = json!({ "type": "command_lifecycle", "state": "started", "command_uuid": line["uuid"] });
        if self.waiting.is_some() {
            // It joins the running turn.
            say(taken);
            self.waiting = None;
            text(&format!("Also: {said}"));
            return end("success");
        }
        fs::write(&self.known, &self.session).expect("a session");
        say(taken);
        say(json!({ "type": "system", "subtype": "init", "session_id": self.session }));
        let word = said.lines().last().unwrap_or_default().split(' ').next();
        match word.unwrap_or_default() {
            "edit" => {
                fs::write("made.txt", "new\n").expect("a file");
                text("I made a file.");
                end("success");
            }
            "work" => {
                work();
                end("success");
            }
            "plan" => {
                let plan = "1. Read `read.me`\n2. Add a **second** line";
                ask("ExitPlanMode", json!({ "plan": plan }));
                self.waiting = Some("ExitPlanMode");
            }
            "ask" => {
                assistant(
                    json!({ "type": "tool_use", "id": "t", "name": "Bash", "input": { "command": "touch run.txt" } }),
                );
                ask("Bash", json!({ "command": "touch run.txt" }));
                self.waiting = Some("Bash");
            }
            "question" => {
                ask(
                    "AskUserQuestion",
                    json!({ "questions": [{ "question": "Which?", "header": "Choice", "multiSelect": false,
                    "options": [{ "label": "A", "description": "" }, { "label": "B", "description": "" }] }] }),
                );
                self.waiting = Some("AskUserQuestion");
            }
            // `use rename_thread {"title":"x"}`
            "use" => {
                let last = said.lines().last().unwrap_or_default();
                let mut words = last.splitn(3, ' ').skip(1);
                let name = words.next().expect("a tool");
                let input = serde_json::from_str(words.next().expect("input")).expect("JSON");
                let called = format!("mcp__dar__{name}");
                assistant(
                    json!({ "type": "tool_use", "id": "dar", "name": called, "input": input }),
                );
                let answer = self.call(name, input);
                tool("dar", &answer, false);
                text(&answer);
                end("success");
            }
            "wait" => {
                text("Waiting for you.");
                self.waiting = Some("stop");
            }
            "where" => {
                let here = std::env::current_dir().expect("a folder");
                text(&here.to_string_lossy());
                end("success");
            }
            _ => {
                let known = if self.resumed { "again" } else { "new" };
                text(&format!("[{known}] {said}"));
                end("success");
            }
        }
    }
}

/// A tracked folder in Files with more files than a copy on the server may have.
pub async fn repository(t: &Ctx, session: &Session, name: &str) -> Result<String> {
    let id = uuid();
    let db = session.connect().await?;
    reducer(|done| {
        db.reducers
            .create_folder_then(id.clone(), String::new(), name.into(), done)
    })
    .await?;
    let history = format!("/api/v1/files/history/{id}");
    session
        .post(&history, &json!({ "action": "track" }))
        .await?
        .expect(200)?;
    let secret = create_app_password(session, "Test", "v2 files:read files:write").await?;
    let folder = t.temp("seed")?;
    let git = |args: &[&str]| {
        run_git(
            &folder,
            &folder,
            "Seed",
            "seed@example.test",
            "admin",
            &secret,
            args,
            true,
            None,
        )
    };
    git(&["init", "-q"])?;
    for n in 0..230 {
        fs::write(folder.join(format!("file-{n}.txt")), format!("{n}\n"))?;
    }
    fs::write(folder.join("read.me"), "one\n")?;
    git(&["add", "."])?;
    git(&["commit", "-qm", "Many files"])?;
    let url = format!("{}/dav/git/{id}.git", session.base);
    git(&["push", "-q", &url, "HEAD:main"])?;
    Ok(id)
}
