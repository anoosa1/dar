use super::*;
use dar_agent_protocol::Update;
use std::ffi::OsString;
use std::os::unix::fs::PermissionsExt;

use crate::git::Git;
use crate::providers::Providers;
use crate::state::{Account, Paths};

const THREAD: &str = "00000000-0000-4000-8000-0000000000aa";

/// Answers like Claude Code: every message is one turn; "wait" waits for an interrupt, "crash"
/// ends the program.
const STAND_IN: &str = r#"#!/bin/sh
all="$*"
case "$all" in *--resume*) resumed="${all##*--resume }"; resumed="${resumed%% *}" ;; esac
while read -r line; do
  case "$line" in
    *interrupt*) echo '{"type":"result","subtype":"error_during_execution","is_error":true,"usage":{}}' ;;
    *"which program"*)
      id=${line##*\"uuid\":\"}; id=${id%%\"*}
      echo "{\"type\":\"command_lifecycle\",\"state\":\"started\",\"command_uuid\":\"$id\"}"
      echo "{\"type\":\"assistant\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"$$ $resumed\"}]}}"
      echo '{"type":"result","subtype":"success","usage":{"output_tokens":3}}' ;;
    *'"type":"user"'*)
      id=${line##*\"uuid\":\"}; id=${id%%\"*}
      echo "{\"type\":\"command_lifecycle\",\"state\":\"started\",\"command_uuid\":\"$id\"}"
      echo '{"type":"system","subtype":"init","session_id":"s"}'
      case "$line" in
        *crash*) echo "out of luck" >&2; exit 3 ;;
        *wait*) ;;
        *) echo new > made.txt
           echo '{"type":"assistant","message":{"content":[{"type":"text","text":"Done"}]}}'
           echo '{"type":"result","subtype":"success","usage":{"output_tokens":3}}' ;;
      esac ;;
  esac
done
"#;

pub struct Setup {
    _dir: tempfile::TempDir,
    pub host: Arc<Host>,
    pub work: PathBuf,
}

pub fn setup() -> Setup {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let dir = tempfile::tempdir().unwrap();
    let home = std::fs::canonicalize(dir.path()).unwrap();
    let work = home.join("work");
    let bin = home.join("bin");
    std::fs::create_dir(&work).unwrap();
    std::fs::create_dir(&bin).unwrap();
    std::fs::write(bin.join("claude"), STAND_IN).unwrap();
    std::fs::set_permissions(bin.join("claude"), std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut path = bin.into_os_string();
    path.push(":");
    path.push(std::env::var_os("PATH").unwrap());
    let environment: BTreeMap<OsString, OsString> =
        [("PATH".into(), path), ("HOME".into(), home.clone().into())].into();
    let environment = Arc::new(environment);
    let paths = Paths {
        config: home.join("config"),
        state: home.join("state"),
        home,
    };
    let account = Account {
        server: "http://localhost:1".into(),
        token: String::new(),
        runner_id: String::new(),
        account: String::new(),
    };
    let providers = Providers::new(environment.clone(), work.clone());
    let host = Host::new(paths, account, Git { environment }, providers);
    Setup {
        _dir: dir,
        host: Arc::new(host),
        work,
    }
}

impl Setup {
    fn send(&self, id: &str, content: &str) {
        self.send_in(id, content, None);
    }

    fn send_in(&self, id: &str, content: &str, session: Option<&str>) {
        let message = Message {
            thread_id: THREAD.into(),
            id: id.into(),
            folder: self.work.to_string_lossy().into_owned(),
            content: content.into(),
            settings: Settings {
                model: "claude/haiku".into(),
                ..Settings::default()
            },
            attachments: Vec::new(),
            workspace: Workspace::default(),
            session: session.map(str::to_owned),
            missed: String::new(),
        };
        self.order(Order::Send(Box::new(message)));
    }

    fn order(&self, order: Order) {
        self.host.threads.order(&self.host, THREAD, order);
    }

    /// Collects updates until the thread is idle again.
    async fn finish(&self) -> (Vec<Entry>, RunnerState) {
        let mut entries: Vec<Entry> = Vec::new();
        loop {
            for Update { change, .. } in self.next().await {
                match change {
                    ThreadChange::Entry(entry) => {
                        entries.retain(|e| e.id != entry.id);
                        entries.push(entry);
                    }
                    ThreadChange::State(state) if state.status == ThreadStatus::Idle => {
                        return (entries, state);
                    }
                    ThreadChange::State(_) => {}
                }
            }
        }
    }

    async fn next(&self) -> Vec<Update> {
        let wait = async {
            loop {
                let updates = self.host.outbox.take();
                if !updates.is_empty() {
                    return updates;
                }
                self.host.outbox.more.notified().await;
            }
        };
        tokio::time::timeout(Duration::from_secs(20), wait)
            .await
            .expect("the thread says something")
    }
}

fn message_id(n: u32) -> String {
    format!("00000000-0000-4000-8000-{n:012}")
}

#[tokio::test]
async fn a_message_becomes_a_turn_once() {
    let setup = setup();
    let git = &setup.host.git;
    let init = tokio::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&setup.work)
        .envs(git.environment.iter())
        .status();
    assert!(init.await.unwrap().success());
    setup.send(&message_id(1), "go");
    let (entries, state) = setup.finish().await;
    assert_eq!(state.outcome, Some(Outcome::Completed));
    assert_eq!(state.sessions["claude"], "s");
    assert_eq!(
        entries[0].body,
        Body::Text {
            text: "Done".into()
        }
    );
    assert!(entries.iter().all(|e| e.turn_id == message_id(1)));
    let Body::Turn { changed, usage, .. } = &entries[1].body else {
        panic!("{entries:?}");
    };
    assert_eq!(
        (changed.files, changed.added, changed.checkpoint),
        (1, 1, true)
    );
    assert_eq!(usage.unwrap().output, 3);
    // The same message again only confirms how the thread is.
    setup.send(&message_id(1), "go");
    let (entries, state) = setup.finish().await;
    assert!(entries.is_empty());
    assert_eq!(state.outcome, Some(Outcome::Completed));
}

#[tokio::test]
async fn dar_decides_which_conversation_goes_on() {
    let setup = setup();
    let ask = async |n: u32, session: Option<&str>| {
        setup.send_in(&message_id(n), "which program", session);
        let (entries, _) = setup.finish().await;
        let Body::Text { text } = &entries[0].body else {
            panic!("{entries:?}");
        };
        text.clone()
    };
    setup.send(&message_id(1), "go");
    setup.finish().await;
    let first = ask(2, Some("s")).await;
    assert_eq!(ask(3, Some("s")).await, first);
    // An earlier message was replaced: the program that knew the later ones ends.
    let second = ask(4, None).await;
    assert_ne!(second, first);
    assert!(second.ends_with(' '), "{second}");
    assert!(ask(5, Some("older")).await.ends_with(" older"));
}

#[tokio::test]
async fn a_turn_can_be_stopped_and_followed_by_another() {
    let setup = setup();
    setup.send(&message_id(1), "wait");
    while setup.host.threads.active().is_empty() {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    setup.next().await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    setup.order(Order::Stop);
    let (_, state) = setup.finish().await;
    assert_eq!(state.outcome, Some(Outcome::Cancelled));
    assert!(setup.host.threads.active().is_empty());
    setup.send(&message_id(2), "go");
    assert_eq!(setup.finish().await.1.outcome, Some(Outcome::Completed));
}

#[tokio::test]
async fn a_program_that_ends_fails_the_turn_with_its_words() {
    let setup = setup();
    setup.send(&message_id(1), "crash");
    let (entries, state) = setup.finish().await;
    assert_eq!(state.outcome, Some(Outcome::Failed));
    let Body::Turn { error, .. } = &entries.last().unwrap().body else {
        panic!("{entries:?}");
    };
    assert!(error.contains("out of luck"), "{error}");
    setup.send(&message_id(2), "go");
    assert_eq!(setup.finish().await.1.outcome, Some(Outcome::Completed));
}

/// Calls a tool the way an agent does: from a process that descends from its program.
struct Caller {
    lines: tokio::io::Lines<tokio::io::BufReader<tokio::net::unix::OwnedReadHalf>>,
    to: tokio::net::unix::OwnedWriteHalf,
}

impl Caller {
    async fn new(host: &Arc<Host>) -> Self {
        use tokio::io::AsyncBufReadExt;
        let socket = &host.tools.socket;
        let stream = tokio::net::UnixStream::connect(socket).await.unwrap();
        let (from, to) = stream.into_split();
        let lines = tokio::io::BufReader::new(from).lines();
        Self { lines, to }
    }

    async fn call(&mut self, method: &str, params: serde_json::Value) -> Option<serde_json::Value> {
        use tokio::io::AsyncWriteExt;
        let call =
            serde_json::json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
        let _ = self.to.write_all(format!("{call}\n").as_bytes()).await;
        let line = self.lines.next_line().await.ok()??;
        serde_json::from_str::<serde_json::Value>(&line)
            .ok()
            .map(|mut v| v["result"].take())
    }
}

#[tokio::test]
async fn only_agents_of_a_thread_get_tools() {
    use serde_json::json;
    let setup = setup();
    crate::tools::listen(&setup.host).unwrap();
    let mut stranger = Caller::new(&setup.host).await;
    assert_eq!(stranger.call("tools/list", json!({})).await, None);
    let own = std::process::id();
    let programs = || setup.host.programs.lock().unwrap();
    programs().insert(own, THREAD.into());
    let mut agent = Caller::new(&setup.host).await;
    let tools = agent.call("tools/list", json!({})).await.unwrap();
    assert!(tools["tools"].as_array().unwrap().len() > 10);
    // Dar is not connected here.
    let threads = json!({ "name": "list_threads", "arguments": {} });
    let answer = agent.call("tools/call", threads).await.unwrap();
    assert_eq!(answer["isError"], true);
}

#[tokio::test]
async fn a_secret_reaches_the_agent_and_no_entry() {
    use serde_json::json;
    let setup = setup();
    crate::tools::listen(&setup.host).unwrap();
    setup.send(&message_id(1), "wait");
    let waiting = async {
        loop {
            for update in setup.next().await {
                if let ThreadChange::Entry(entry) = update.change
                    && entry.status == EntryStatus::Waiting
                {
                    return entry;
                }
            }
        }
    };
    let asking = async {
        while setup.host.threads.active().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        let own = std::process::id();
        let mut programs = setup.host.programs.lock().unwrap().clone();
        programs.insert(own, THREAD.into());
        *setup.host.programs.lock().unwrap() = programs;
        let mut agent = Caller::new(&setup.host).await;
        let arguments = json!({ "label": "Token", "reason": "To sign in" });
        let ask = json!({ "name": "request_secret", "arguments": arguments });
        agent.call("tools/call", ask).await.unwrap()
    };
    let replying = async {
        let entry = waiting.await;
        let answers = [("value".to_owned(), vec!["hunter2!".to_owned()])].into();
        setup.order(Order::Reply(entry.id, Reply::Answer { answers }));
    };
    let (answer, ()) = tokio::join!(asking, replying);
    let folder = setup.host.paths.secrets(THREAD);
    let file = std::fs::read_dir(&folder).unwrap().next().unwrap().unwrap();
    assert_eq!(std::fs::read_to_string(file.path()).unwrap(), "hunter2!");
    let said = answer["content"][0]["text"].as_str().unwrap();
    assert!(said.contains(file.path().to_str().unwrap()), "{said}");
    setup.order(Order::Stop);
    let (entries, _) = setup.finish().await;
    assert!(!serde_json::to_string(&entries).unwrap().contains("hunter2"));
    assert!(!folder.exists());
}

#[tokio::test]
async fn the_user_decides_which_sites_an_agent_sees() {
    let setup = setup();
    let visit = |host: &str| {
        let (answer, allowed) = oneshot::channel();
        let leave = Leave {
            what: ApprovalKind::Network,
            title: format!("Open {host}"),
            detail: format!("https://{host}/a"),
            same: Some(host.to_owned()),
            answer,
        };
        setup.order(Order::AskLeave(Box::new(leave)));
        allowed
    };
    let decide = async |decision: Decision| {
        loop {
            for update in setup.next().await {
                if let ThreadChange::Entry(entry) = update.change
                    && entry.status == EntryStatus::Waiting
                {
                    let message = String::new();
                    let reply = Reply::Decide { decision, message };
                    return setup.order(Order::Reply(entry.id, reply));
                }
            }
        }
    };
    // Without a turn nobody may ask.
    assert!(visit("a.example").await.is_err());
    setup.send(&message_id(1), "wait");
    let (no, once) = (visit("a.example"), async {
        decide(Decision::Deny).await;
        let once = visit("b.example");
        decide(Decision::Once).await;
        once.await
    });
    let (no, once) = tokio::join!(no, once);
    assert!(no.is_err() && once.is_ok());
    assert!(visit("b.example").await.is_ok());
    let always = visit("c.example");
    decide(Decision::Always).await;
    assert!(always.await.is_ok());
    setup.order(Order::Stop);
    setup.finish().await;
    setup.send(&message_id(2), "wait");
    assert!(visit("c.example").await.is_ok());
    let again = visit("b.example");
    decide(Decision::Deny).await;
    assert!(again.await.is_err());
}

#[test]
fn a_printed_secret_is_hidden() {
    let body = |text: &str| Body::Text { text: text.into() };
    let secrets = ["a\"b\\c".to_owned(), "key".to_owned()];
    let shown = hidden(body("it is a\"b\\c, key"), &secrets);
    assert_eq!(shown, body("it is \u{2022}\u{2022}\u{2022}\u{2022}, key"));
}

#[tokio::test]
async fn nothing_runs_outside_the_allowed_folders() {
    let setup = setup();
    std::fs::create_dir_all(&setup.host.paths.config).unwrap();
    let policy = r#"{"folders":["/nowhere"]}"#;
    std::fs::write(setup.host.paths.config.join("policy.json"), policy).unwrap();
    setup.send(&message_id(1), "go");
    let (entries, state) = setup.finish().await;
    assert_eq!(state.outcome, Some(Outcome::Failed));
    let Body::Turn { error, .. } = &entries[0].body else {
        panic!("{entries:?}");
    };
    assert!(error.contains("does not allow"), "{error}");
    assert!(!setup.work.join("made.txt").exists());
}

#[test]
fn entries_stay_within_their_limit() {
    let mut entry = Entry {
        id: String::new(),
        turn_id: String::new(),
        parent: None,
        sequence: 0,
        status: EntryStatus::Running,
        body: Body::Command {
            command: "x".into(),
            description: None,
            output: "\u{1b}".repeat(300_000) + "end",
            truncated: false,
            exit_code: None,
            background: false,
        },
        created_at: 0.0,
        modified_at: 0.0,
    };
    limit(&mut entry);
    assert!(serde_json::to_string(&entry).unwrap().len() <= MAX_ENTRY_BYTES);
    let Body::Command {
        output, truncated, ..
    } = &entry.body
    else {
        panic!();
    };
    assert!(*truncated && output.ends_with("end"));
}

/// A conversation with an agent of this PC, which costs usage. Approvals are allowed once.
/// `DAR_LIVE_MODEL=codex-model DAR_LIVE_SAY='first|second' cargo test -p dar-runner live -- --ignored --nocapture`
#[tokio::test]
#[ignore = "talks to a real agent"]
async fn live() {
    let mut setup = setup();
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    let dir = tempfile::tempdir_in(home.join(".cache")).unwrap();
    let work = dir.path().join("work");
    std::fs::create_dir(&work).unwrap();
    std::fs::write(work.join("read.me"), "one\n").unwrap();
    let environment: Arc<BTreeMap<OsString, OsString>> = Arc::new(std::env::vars_os().collect());
    let paths = Paths {
        config: dir.path().join("config"),
        state: dir.path().join("state"),
        home,
    };
    let account = Account {
        server: "http://localhost:1".into(),
        token: String::new(),
        runner_id: String::new(),
        account: String::new(),
    };
    let providers = Providers::new(environment.clone(), work.clone());
    let mut host = Host::new(paths, account, Git { environment }, providers);
    // `cargo build -p dar-runner` first: the test is not the runner.
    let built = std::env::current_exe().unwrap();
    host.tools.program = built.ancestors().nth(2).unwrap().join("dar-runner");
    setup.host = Arc::new(host);
    crate::tools::listen(&setup.host).unwrap();
    setup.work = work;
    for provider in setup.host.providers.detect().await {
        println!("{provider:#?}");
    }
    println!("{:#}", setup.host.providers.limits().await);
    let var = |name: &str| std::env::var(name).unwrap_or_default();
    let model = var("DAR_LIVE_MODEL");
    if model.is_empty() {
        return;
    }
    let provider = Provider::of(&model);
    let commands = setup.host.providers.commands(provider, &setup.work).await;
    println!("{}", head(&commands.unwrap().to_string(), 600));
    let permission = serde_json::from_value(var("DAR_LIVE_PERMISSION").into()).unwrap_or_default();
    let mut session = None;
    for (n, content) in var("DAR_LIVE_SAY").split('|').enumerate() {
        let message = Message {
            thread_id: THREAD.into(),
            id: message_id(n as u32 + 1),
            folder: setup.work.to_string_lossy().into_owned(),
            content: content.into(),
            settings: Settings {
                model: model.clone(),
                effort: Some("low".into()),
                permission,
                plan: !var("DAR_LIVE_PLAN").is_empty(),
            },
            attachments: Vec::new(),
            workspace: Workspace::default(),
            session: session.clone(),
            missed: String::new(),
        };
        setup.order(Order::Send(Box::new(message)));
        'turn: loop {
            let wait = tokio::time::timeout(Duration::from_secs(180), async {
                loop {
                    let updates = setup.host.outbox.take();
                    if !updates.is_empty() {
                        return updates;
                    }
                    setup.host.outbox.more.notified().await;
                }
            });
            for Update { change, .. } in wait.await.expect("the agent says something") {
                match change {
                    ThreadChange::Entry(entry) => {
                        if entry.status != EntryStatus::Running {
                            println!("{:?} {:#?}", entry.status, entry.body);
                        }
                        if entry.status == EntryStatus::Waiting {
                            let reply = match &entry.body {
                                Body::Question { questions, .. } => Reply::Answer {
                                    answers: questions
                                        .iter()
                                        .map(|q| (q.id.clone(), vec!["You choose".to_owned()]))
                                        .collect(),
                                },
                                _ => Reply::Decide {
                                    decision: dar_agent_protocol::Decision::Once,
                                    message: String::new(),
                                },
                            };
                            setup.order(Order::Reply(entry.id, reply));
                        }
                    }
                    ThreadChange::State(state) if state.status == ThreadStatus::Idle => {
                        println!("{state:#?}");
                        session = state.sessions.get(provider.id()).cloned();
                        break 'turn;
                    }
                    ThreadChange::State(_) => {}
                }
            }
        }
        if !var("DAR_LIVE_AGAIN").is_empty() {
            setup.host.threads.forget(THREAD);
        }
    }
}
