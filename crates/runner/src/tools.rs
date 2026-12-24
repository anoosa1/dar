//! Tools of Dar for the agents: an MCP server on a private socket. An agent starts
//! `dar-runner tools`, which only passes lines on. The socket needs no password: a caller belongs
//! to the thread whose agent it descends from, so no agent can speak for another thread.

use std::fs::File;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chrono::{DateTime, Local, NaiveDateTime, TimeZone};
use dar_agent_protocol::{Ask, Failure, Provider, Schedule, Settings, When, is_id};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{mpsc, oneshot};

use crate::host::Host;
use crate::state::{Result, fail, private_folder, uuid};
use crate::thread::{Order, SecretWanted};
use crate::watch;

pub const SERVER: &str = "dar";

const INSTRUCTIONS: &str = "\
Tools of Dar, the app this conversation is in. Its user may read it from another device.

- start_agent gives work to an agent in a thread of its own. It returns at once; the agent's last \
message comes to you as a new message when its turn ends, so do not wait for it or ask how it is. \
Tell it everything it needs: it does not know this conversation. Agents that change files at the \
same time need their own worktree.
- ask_secret is the only way to get a password, token or code from the user. Never ask for one in \
the conversation, and never print what is in the file you get.
- schedule_prompt starts a prompt later or again and again.
- watch_pull_request tells you when checks end or someone answers, so do not wait for that.";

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

/// Opens the socket. It works until the runner ends.
pub fn listen(host: &Arc<Host>) -> std::io::Result<()> {
    let path = &host.tools.socket;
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
            if let Some(thread_id) = pid.and_then(|pid| thread_of(&host, pid)) {
                tokio::spawn(serve(host, thread_id, stream));
            }
        }
    });
    Ok(())
}

/// The thread whose agent program started this process, directly or not.
fn thread_of(host: &Host, mut pid: i32) -> Option<String> {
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
            "tools/list" => json!({ "tools": list() }),
            "tools/call" => {
                // The user may take a while to answer one; others go on.
                let (host, thread_id, send) = (host.clone(), thread_id.clone(), send.clone());
                let params = params.clone();
                tokio::spawn(async move {
                    let name = params["name"].as_str().unwrap_or_default();
                    let (text, failed) = match call_tool(&host, &thread_id, name, &params).await {
                        Ok(text) => (text, false),
                        Err(e) => (words(&e), true),
                    };
                    let result =
                        json!({ "content": [{ "type": "text", "text": text }], "isError": failed });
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
            "This thread may not do that: it has less access than the other one, or did not start it."
        }
        "quotaExceeded" => "There are too many already. Wait until some have ended.",
        "notFound" => "There is no such thread or schedule on this PC.",
        "conflict" => "That is in the way of something else. Try again.",
        _ => "",
    };
    match (known, error.message.as_str()) {
        ("", "") => format!("It did not work ({}).", error.code),
        ("", message) => message.into(),
        (known, _) => known.into(),
    }
}

fn tool(name: &str, description: &str, properties: Value, required: &[&str]) -> Value {
    json!({
        "name": name, "description": description,
        "inputSchema": { "type": "object", "properties": properties, "required": required, "additionalProperties": false },
    })
}

fn list() -> Vec<Value> {
    let words = |description: &str| json!({ "type": "string", "description": description });
    let yes = |description: &str| json!({ "type": "boolean", "description": description });
    let thread = words("The thread's ID.");
    vec![
        tool(
            "start_agent",
            "Starts an agent in a new thread of this project. Returns at once; its last message comes to you when it ends.",
            json!({
                "prompt": words("What to do, with everything the agent needs to know."),
                "title": words("A few words for the thread list."),
                "model": words("A model from list_models. Without it, your own."),
                "effort": words("Reasoning effort, if the model has a choice."),
                "worktree": yes("Work in an own Git worktree and branch, not in your folder."),
                "plan": yes("Only make a plan."),
            }),
            &["prompt"],
        ),
        tool(
            "list_models",
            "The agents and models on this PC.",
            json!({}),
            &[],
        ),
        tool(
            "list_threads",
            "Agent threads on this PC, the last used first.",
            json!({}),
            &[],
        ),
        tool(
            "read_thread",
            "How a thread is, and what was said in it.",
            json!({ "thread_id": thread }),
            &["thread_id"],
        ),
        tool(
            "send_message",
            "Sends a message to another thread's agent. Its last message comes to you when its turn ends.",
            json!({ "thread_id": thread, "message": words("The message.") }),
            &["thread_id", "message"],
        ),
        tool(
            "stop_thread",
            "Ends the turn of a thread that you started.",
            json!({ "thread_id": thread }),
            &["thread_id"],
        ),
        tool(
            "rename_thread",
            "Gives this conversation another title.",
            json!({ "title": words("The title.") }),
            &["title"],
        ),
        tool(
            "ask_secret",
            "Asks the user for a password, token, PIN or code in a private field, and waits. Answers the path of a file that only holds the value and is removed when your turn ends. Read it only inside a command, such as `login --token \"$(cat FILE)\"`.",
            json!({
                "label": words("What to type, such as \"GitHub token\"."),
                "reason": words("What it is for."),
            }),
            &["label", "reason"],
        ),
        tool(
            "schedule_prompt",
            "Starts a prompt later, or again and again. Give exactly one of at, every_minutes and daily_at.",
            json!({
                "title": words("A few words for the list."),
                "prompt": words("The prompt, with everything the agent needs to know."),
                "at": words("Once, at a local time such as 2026-12-31T09:00."),
                "every_minutes": { "type": "integer", "minimum": 5, "description": "Again after so many minutes." },
                "daily_at": words("Every day at a local time such as 09:00."),
                "days": { "type": "array", "items": { "type": "string", "enum": DAYS }, "description": "With daily_at: only on these days." },
                "same_thread": yes("Go on in this conversation. Otherwise every run starts a new thread."),
                "worktree": yes("New threads work in an own Git worktree."),
            }),
            &["title", "prompt"],
        ),
        tool(
            "list_schedules",
            "Schedules of this project.",
            json!({}),
            &[],
        ),
        tool(
            "remove_schedule",
            "Removes a schedule.",
            json!({ "id": words("The schedule's ID.") }),
            &["id"],
        ),
        tool(
            "watch_pull_request",
            "Tells you in this conversation when the checks of a pull request end, someone reviews or comments, or it is merged or closed.",
            json!({ "url": words("The pull request's address.") }),
            &["url"],
        ),
        tool(
            "unwatch_pull_request",
            "Ends watch_pull_request.",
            json!({ "url": words("The pull request's address.") }),
            &["url"],
        ),
    ]
}

const DAYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];

async fn call_tool(
    host: &Arc<Host>,
    thread_id: &str,
    name: &str,
    params: &Value,
) -> Result<String> {
    let args = &params["arguments"];
    let text = |name: &str| {
        args[name]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let needed = |name: &str| match text(name) {
        Some(text) => Ok(text),
        None => fail("invalidInput", format!("{name} is missing.")),
    };
    let thread = || {
        let id = needed("thread_id")?.to_lowercase();
        if is_id(&id) {
            Ok(id)
        } else {
            fail("invalidInput", "thread_id is not a thread's ID.")
        }
    };
    let ask = async |ask: Ask| host.ask(thread_id, ask).await;
    Ok(match name {
        "start_agent" => {
            let (model, effort) = model(host, text("model"), text("effort"))?;
            let started = ask(Ask::Start {
                thread_id: uuid(),
                message_id: uuid(),
                title: text("title"),
                content: needed("prompt")?,
                model,
                effort,
                plan: args["plan"] == true,
                worktree: args["worktree"] == true,
            })
            .await?;
            format!(
                "Started \u{201c}{}\u{201d} in thread {}. Its last message comes to you when it \
                 ends. Go on with other work, or end your turn.",
                started["title"].as_str().unwrap_or_default(),
                started["threadId"].as_str().unwrap_or_default(),
            )
        }
        "list_models" => models(host),
        "list_threads" => pretty(&ask(Ask::Threads {}).await?["items"]),
        "read_thread" => {
            let read = ask(Ask::Read {
                thread_id: thread()?,
            })
            .await?;
            let part = |name: &str| read[name].as_str().unwrap_or_default().to_owned();
            format!(
                "{} ({})\n\n{}",
                part("title"),
                part("status"),
                part("messages")
            )
        }
        "send_message" => {
            let target = thread()?;
            let sent = ask(Ask::Send {
                thread_id: target.clone(),
                message_id: uuid(),
                content: needed("message")?,
            })
            .await?;
            let title = sent["title"].as_str().unwrap_or_default();
            let how = if sent["joined"] == true {
                "It joins the turn that is under way."
            } else {
                "It starts a turn."
            };
            format!(
                "Sent to \u{201c}{title}\u{201d} in thread {target}. {how} Its last message comes to you when that ends."
            )
        }
        "stop_thread" => {
            ask(Ask::Stop {
                thread_id: thread()?,
            })
            .await?;
            "It stops.".into()
        }
        "rename_thread" => {
            ask(Ask::Rename {
                title: needed("title")?,
            })
            .await?;
            "Renamed.".into()
        }
        "ask_secret" => {
            let (answer, given) = oneshot::channel();
            let wanted = SecretWanted {
                label: needed("label")?,
                reason: needed("reason")?,
                answer,
            };
            host.threads
                .order(host, thread_id, Order::AskSecret(Box::new(wanted)));
            match given.await {
                Ok(path) => format!(
                    "The user typed it. {} holds the value until your turn ends. Read it only \
                     inside a command, as \"$(cat {0})\", and never print it.",
                    path.display()
                ),
                Err(_) => {
                    return fail(
                        "denied",
                        "The user did not give it. Go on without it, or ask why.",
                    );
                }
            }
        }
        "schedule_prompt" => {
            let schedule = Schedule {
                title: needed("title")?,
                prompt: needed("prompt")?,
                // Dar puts in those of this thread.
                settings: Settings::default(),
                when: when(args)?,
                zone: iana_time_zone::get_timezone().unwrap_or_else(|_| "UTC".into()),
                enabled: true,
                thread_id: (args["same_thread"] == true).then(|| thread_id.to_owned()),
                worktree: args["worktree"] == true,
                ..Schedule::default()
            };
            let id = uuid();
            let added = ask(Ask::AddSchedule {
                id: id.clone(),
                schedule,
            })
            .await?;
            let next = added["nextAt"].as_f64().and_then(|at| {
                Some(DateTime::from_timestamp_millis(at as i64)?.with_timezone(&Local))
            });
            match next {
                Some(at) => format!("Schedule {id} starts next at {}.", at.format("%F %H:%M")),
                None => format!("Schedule {id} was added."),
            }
        }
        "list_schedules" => pretty(&ask(Ask::Schedules {}).await?["items"]),
        "remove_schedule" => {
            ask(Ask::RemoveSchedule {
                id: needed("id")?.to_lowercase(),
            })
            .await?;
            "Removed.".into()
        }
        "watch_pull_request" => watch::add(host, thread_id, &needed("url")?).await?,
        "unwatch_pull_request" => {
            watch::remove(host, thread_id, &needed("url")?);
            "You hear no more about it.".into()
        }
        _ => return fail("invalidInput", "There is no such tool."),
    })
}

fn pretty(value: &Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_default()
}

/// The model an agent named, by its ID or its name. Without one Dar uses the thread's own.
fn model(
    host: &Host,
    wanted: Option<String>,
    effort: Option<String>,
) -> Result<(String, Option<String>)> {
    let Some(wanted) = wanted else {
        return Ok((String::new(), effort));
    };
    let known = host.providers.known();
    let found = known
        .iter()
        .filter(|p| p.ready)
        .flat_map(|p| &p.models)
        .find(|m| m.id == wanted)
        .or_else(|| {
            let ready = known.iter().filter(|p| p.ready).flat_map(|p| &p.models);
            ready
                .filter(|m| m.name.eq_ignore_ascii_case(&wanted))
                .min_by_key(|m| Provider::of(&m.id))
        });
    let Some(found) = found else {
        return fail(
            "invalidInput",
            format!(
                "There is no model {wanted} on this PC. There are:\n{}",
                models(host)
            ),
        );
    };
    if let Some(effort) = &effort
        && !found.efforts.contains(effort)
    {
        let efforts = found.efforts.join(", ");
        return fail(
            "invalidInput",
            format!("{wanted} has these efforts: {efforts}."),
        );
    }
    Ok((found.id.clone(), effort.or(found.default_effort.clone())))
}

fn models(host: &Host) -> String {
    let mut text = String::new();
    for provider in host.providers.known().iter().filter(|p| p.ready) {
        text.push_str(&format!("{}:\n", provider.name));
        for m in &provider.models {
            let efforts = match m.efforts.as_slice() {
                [] => String::new(),
                list => format!(", efforts {}", list.join(" ")),
            };
            text.push_str(&format!("- {} ({}{efforts})\n", m.id, m.name));
        }
    }
    text
}

fn when(args: &Value) -> Result<When> {
    let wrong = |what: &str| fail("invalidInput", what);
    let given = ["at", "every_minutes", "daily_at"]
        .iter()
        .filter(|n| !args[**n].is_null())
        .count();
    if given != 1 {
        return wrong("Give exactly one of at, every_minutes and daily_at.");
    }
    if let Some(minutes) = args["every_minutes"].as_u64() {
        return Ok(When::Every {
            minutes: u32::try_from(minutes).unwrap_or(u32::MAX),
        });
    }
    if let Some(at) = args["at"].as_str() {
        let at = match DateTime::parse_from_rfc3339(at) {
            Ok(at) => Some(at.timestamp_millis()),
            Err(_) => ["%Y-%m-%dT%H:%M", "%Y-%m-%dT%H:%M:%S", "%Y-%m-%d %H:%M"]
                .iter()
                .find_map(|f| NaiveDateTime::parse_from_str(at, f).ok())
                .and_then(|at| Local.from_local_datetime(&at).earliest())
                .map(|at| at.timestamp_millis()),
        };
        return match at {
            Some(at) => Ok(When::Once { at: at as f64 }),
            None => wrong("at is a time such as 2026-12-31T09:00."),
        };
    }
    let time = args["daily_at"].as_str().unwrap_or_default();
    let Some((hour, minute)) = time
        .split_once(':')
        .and_then(|(h, m)| Some((h.parse::<u16>().ok()?, m.parse::<u16>().ok()?)))
        .filter(|(h, m)| *h < 24 && *m < 60)
    else {
        return wrong("daily_at is a time such as 09:00.");
    };
    let days = args["days"].as_array().into_iter().flatten();
    let days: Option<Vec<u8>> = days
        .map(|d| {
            let day = d.as_str()?.to_lowercase();
            let day = DAYS.iter().position(|name| day.starts_with(name))?;
            u8::try_from(day).ok()
        })
        .collect();
    match days {
        Some(days) => Ok(When::Daily {
            minute: hour * 60 + minute,
            days,
        }),
        None => wrong("days are mon, tue, wed, thu, fri, sat and sun."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_understood_or_refused() {
        let of = |args: Value| when(&args).ok();
        assert_eq!(
            of(json!({ "every_minutes": 30 })),
            Some(When::Every { minutes: 30 })
        );
        let days = json!({ "daily_at": "09:05", "days": ["Mon", "friday"] });
        let daily = When::Daily {
            minute: 545,
            days: vec![0, 4],
        };
        assert_eq!(of(days), Some(daily));
        let once = json!({ "at": "2026-12-31T09:00:00Z" });
        assert_eq!(
            of(once),
            Some(When::Once {
                at: 1_798_707_600_000.0
            })
        );
        assert!(of(json!({ "at": "2026-12-31T09:00" })).is_some());
        for wrong in [
            json!({}),
            json!({ "at": "tomorrow" }),
            json!({ "daily_at": "25:00" }),
            json!({ "daily_at": "09:00", "days": ["day"] }),
            json!({ "daily_at": "09:00", "every_minutes": 5 }),
        ] {
            assert_eq!(of(wrong), None);
        }
    }

    #[test]
    fn a_process_has_a_parent() {
        let own = std::process::id().cast_signed();
        assert_eq!(parent(own), Some(nix::unistd::getppid().as_raw()));
        assert_eq!(parent(i32::MAX), None);
    }
}
