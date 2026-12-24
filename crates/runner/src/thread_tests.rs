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

struct Setup {
    _dir: tempfile::TempDir,
    host: Arc<Host>,
    work: PathBuf,
}

fn setup() -> Setup {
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
    setup.host = Arc::new(Host::new(paths, account, Git { environment }, providers));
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
