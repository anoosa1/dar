//! The copy of Chat that a PC keeps for reading offline: it has everything Dar has, follows what
//! changes there, obeys its settings, and goes when it is no longer wanted.

use crate::suites::chat_app::App;
use crate::suites::chat_files::{add, link};
use crate::suites::chat_live::WAIT;
use crate::suites::chat_more::{encode, get, now_ms, post};
use crate::suites::comms_support::{make_png, until, write_control};
use dar_acceptance::prelude::*;
use dar_acceptance::stack::{stack, terminate};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

pub const SUITE: Suite = Suite {
    name: "chat-copy",
    cases: &[case!(a_pc_keeps_a_copy, 240)],
};

/// A PC with the desktop service.
struct Pc {
    home: PathBuf,
    service: Option<Child>,
}

impl Drop for Pc {
    fn drop(&mut self) {
        if let Some(service) = self.service.take() {
            terminate(service, Duration::from_secs(5));
        }
    }
}

impl Pc {
    fn command(home: &Path) -> Command {
        let mut c = Command::new(stack().artifacts.runtime.with_file_name("dar-desktop"));
        c.env("HOME", home)
            .env("XDG_RUNTIME_DIR", home.join("run"))
            .env("XDG_STATE_HOME", home.join("state"))
            .env("XDG_DATA_HOME", home.join("data"));
        c
    }

    fn start(&mut self) -> Result<()> {
        let log = std::fs::File::create(self.home.join("log"))?;
        let mut serve = Self::command(&self.home);
        self.service = Some(serve.arg("serve").stderr(log).spawn()?);
        Ok(())
    }

    fn chat(&self, args: &[&str], input: &str) -> Result<Value> {
        let mut command = Self::command(&self.home);
        command.arg("chat").args(args).stdin(Stdio::piped());
        let mut child = command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let mut stdin = child.stdin.take().context("stdin")?;
        stdin.write_all(input.as_bytes())?;
        drop(stdin);
        let out = child.wait_with_output()?;
        if !out.status.success() {
            bail!("{}", String::from_utf8_lossy(&out.stderr));
        }
        Ok(serde_json::from_slice(&out.stdout)?)
    }

    /// Asks for the copy to go on, and waits until `is_there`.
    async fn follows(&self, what: &str, is_there: impl Fn() -> bool) -> Result<()> {
        until(
            WAIT,
            what,
            || async {
                self.chat(&["sync"], "")?;
                tokio::time::sleep(Duration::from_millis(400)).await;
                Ok::<_, Error>(is_there())
            },
            |there| *there,
        )
        .await?;
        Ok(())
    }
}

/// The messages in the copy of a chat, the newest last.
fn copied(chat: &Path) -> Vec<Value> {
    let entries = std::fs::read_dir(chat).into_iter().flatten().flatten();
    let mut files: Vec<PathBuf> = entries.map(|e| e.path()).collect();
    files.retain(|p| p.extension().is_some_and(|e| e == "jsonl"));
    files.sort();
    let texts = files.iter().filter_map(|p| std::fs::read_to_string(p).ok());
    let lines: Vec<String> = texts
        .flat_map(|t| t.lines().map(str::to_owned).collect::<Vec<_>>())
        .collect();
    lines
        .iter()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

pub async fn a_pc_keeps_a_copy(t: &Ctx) -> Result<()> {
    let root = t.temp("chat-copy")?;
    let control = t.temp("chat-copy-control")?;
    let bridge = instance::fixture_command(
        &control,
        "chat-bridge",
        &[("DAR_FAKE_CHAT_CONTROL", &control.to_string_lossy())],
    )?;
    let config = InstanceConfig {
        chat_bridge: Some(bridge),
        ..InstanceConfig::default()
    };
    let runtime = Instance::isolated(&root, "dar-chat-copy", config, true).await?;
    session::setup_admin(&runtime.base).await?;
    let session = login(&runtime.base).await?;
    until(
        WAIT,
        "the bridge",
        || get(&session, "/overview"),
        |o| o["bridge"]["available"] == json!(true),
    )
    .await?;
    let whatsapp = link(&session, &control, "whatsapp").await?;
    let sara_jid = "15550002222@s.whatsapp.net";
    let sara = format!("{whatsapp}/{sara_jid}");
    let arrives = |messages: Value| {
        let news = json!({ "messages": messages });
        write_control(&control, &whatsapp, "incoming", Some(&news))
    };
    let mut many = Vec::new();
    for i in 0..450 {
        many.push(
            json!({ "id": format!("OLD{i}"), "chat": sara_jid, "sender": sara_jid,
            "fromMe": false, "at": now_ms() - (450 - i) * 6 * 3_600_000, "kind": "text",
            "text": format!("Message number {i}") }),
        );
    }
    arrives(json!(many))?;
    let found = |words: &'static str| {
        let session = session.clone();
        async move { get(&session, &format!("/search?q={}", encode(words))).await }
    };
    until(
        WAIT,
        "the old messages",
        || found("message NUMBER 449"),
        |f| f["items"][0]["message"]["messageId"] == json!("OLD449"),
    )
    .await?;
    let png = make_png(64, 48);
    let photo = add(&session, "photo.png", "image/png", "", png).await?;
    let body = json!({ "threadId": sara, "text": "Look", "uploads": [photo["uploadId"]] });
    let sent = post(&session, "/send", body).await?;
    let sent = sent["messageId"].as_str().context("messageId")?.to_owned();

    let home = t.temp("chat-copy-pc")?;
    let mut pc = Pc {
        home,
        service: None,
    };
    pc.start()?;
    until(
        WAIT,
        "the service",
        || async { Ok::<_, Error>(pc.chat(&["status"], "").is_ok()) },
        |up| *up,
    )
    .await?;
    let reader = App::new(&session, "v2 chat:read").await?;
    assert!(
        pc.chat(&["connect", &runtime.base, "admin"], "wrong")
            .is_err()
    );
    let base = runtime.base.as_str();
    pc.chat(&["connect", base, "admin"], &reader.secret)?;
    let is_whole = || pc.chat(&["status"], "").is_ok_and(|s| s["whole"] == true);
    pc.follows("the copy", is_whole).await?;

    // Every message that Dar has is there, once, and in order.
    let folder = pc.home.join("data/chat");
    let chat = folder.join(format!("accounts/{whatsapp}/chats/{sara_jid}"));
    let page = |ids: &str| {
        let route = format!("/messages?threadId={}&ids={ids}", encode(&sara));
        let session = session.clone();
        async move { get(&session, &route).await }
    };
    let all = copied(&chat);
    let old = all.iter().filter(|m| {
        let id = m["messageId"].as_str().unwrap_or_default();
        id.starts_with("OLD")
    });
    assert_eq!(old.count(), 450);
    assert!(all.is_sorted_by_key(|m| m["at"].as_f64().map(|at| at as i64)));
    let now = page("OLD7").await?;
    assert_eq!(
        all.iter().find(|m| m["messageId"] == "OLD7"),
        now["messages"].get(0)
    );
    let threads =
        std::fs::read_to_string(folder.join(format!("accounts/{whatsapp}/threads.json")))?;
    assert!(threads.contains(sara_jid));
    // Nobody else on the PC can read it.
    use std::os::unix::fs::PermissionsExt;
    for path in [&folder, &chat, &folder.join("overview.json")] {
        assert_eq!(path.metadata()?.permissions().mode() & 0o077, 0);
    }

    // The files that Dar has are there too.
    let file = chat.join(format!("files/{sent}-0"));
    pc.follows("the photo", || file.exists()).await?;
    let media = format!("/media?threadId={}&messageId={sent}&index=0", encode(&sara));
    let there = reqwest::Client::new()
        .get(format!("{base}/api/v1/chat{media}"))
        .header("authorization", &reader.header)
        .send()
        .await?
        .bytes()
        .await?;
    assert_eq!(std::fs::read(&file)?, there);

    // It follows new, changed and deleted messages, also far back.
    let one = |id: &str, kind: &str, target: &str, text: &str| {
        json!({ "id": id, "chat": sara_jid, "sender": sara_jid, "fromMe": false, "at": now_ms(),
            "kind": kind, "target": target, "text": text })
    };
    arrives(json!([
        { "id": "N1", "chat": sara_jid, "sender": sara_jid, "fromMe": false, "at": now_ms(), "kind": "text", "text": "Newest" },
        one("N2", "reaction", "OLD9", "👍"),
        one("N3", "revoke", "OLD11", ""),
    ]))?;
    let of = |id: &str| copied(&chat).into_iter().find(|m| m["messageId"] == id);
    pc.follows("the changes", || {
        of("N1").is_some_and(|m| m["text"] == "Newest")
            && of("OLD9").is_some_and(|m| m["reactions"][0]["emoji"] == "👍")
            && of("OLD11").is_some_and(|m| m["deleted"] == true && m["text"] == "")
    })
    .await?;
    for id in [sent.as_str(), "OLD20"] {
        let body = json!({ "threadId": sara, "messageId": id });
        post(&session, "/deleteForMe", body).await?;
    }
    pc.follows("what is gone", || {
        of(&sent).is_none() && of("OLD20").is_none() && !file.exists()
    })
    .await?;

    // Files can be left out, and come back.
    let photo = add(&session, "b.png", "image/png", "", make_png(20, 20)).await?;
    let body = json!({ "threadId": sara, "text": "", "uploads": [photo["uploadId"]] });
    let sent = post(&session, "/send", body).await?;
    let id = sent["messageId"].as_str().context("messageId")?;
    let file = chat.join(format!("files/{id}-0"));
    pc.follows("the second photo", || file.exists()).await?;
    pc.chat(&["set", "files=none"], "")?;
    pc.follows("no files", || !file.exists()).await?;
    pc.chat(
        &["set", "--account", &whatsapp, "files=30d", "largest=5M"],
        "",
    )?;
    pc.follows("the files again", || file.exists()).await?;
    assert!(pc.chat(&["set", "files=some"], "").is_err());

    // It goes on after the service was off, and says so when the password is gone.
    if let Some(service) = pc.service.take() {
        terminate(service, Duration::from_secs(5));
    }
    arrives(
        json!([{ "id": "N9", "chat": sara_jid, "sender": sara_jid, "fromMe": false,
        "at": now_ms(), "kind": "text", "text": "While it was off" }]),
    )?;
    pc.start()?;
    until(
        WAIT,
        "the service again",
        || async { Ok::<_, Error>(pc.chat(&["status"], "").is_ok()) },
        |up| *up,
    )
    .await?;
    pc.follows("what came meanwhile", || of("N9").is_some())
        .await?;
    let revoke = format!("/api/v1/auth/app-passwords/{}", reader.id);
    session.delete(&revoke).await?;
    pc.follows("the refusal", || {
        let status = pc.chat(&["status"], "");
        status.is_ok_and(|s| {
            s["problem"]
                .as_str()
                .is_some_and(|p| p.contains("app password"))
        })
    })
    .await?;
    assert!(of("N9").is_some());
    pc.chat(&["forget"], "")?;
    assert!(!folder.exists());
    Ok(())
}
