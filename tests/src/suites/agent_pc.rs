//! Agents on the user's PCs: the real `dar-runner` with a stand-in for Claude Code.

use super::agent_git_support::create_user;
use super::agent_pc_support::{Page, Pc, Program, Thread, as_program, repository};
use dar_acceptance::prelude::*;
use dar_acceptance::session::client;
use std::fs;
use std::path::Path;

pub const SUITE: Suite = Suite {
    name: "agent-pc",
    cases: &[
        case!(only_the_owner_reaches_a_pc),
        case!(turns_ask_steer_queue_and_stop),
        case!(changes_are_reviewed_committed_and_undone),
        case!(lost_connections_lose_nothing),
        case!(files_terminals_and_worktrees),
        case!(repositories_in_dar_are_cloned_and_pushed),
        case!(threads_are_edited_forked_and_talked_about),
        case!(agents_start_others_and_prompts_start_by_themselves),
        case!(agents_use_the_tools_of_dar),
        case!(a_program_on_the_pc_needs_no_page),
        case!(devices_are_told_while_no_page_is_open),
    ],
};

/// Entries as text, with every number as a float: a stored time comes back without its ".0".
fn whole(entries: &[Value]) -> String {
    fn floats(value: &mut Value) {
        match value {
            Value::Number(n) => *value = json!(n.as_f64()),
            Value::Array(list) => list.iter_mut().for_each(floats),
            Value::Object(map) => map.values_mut().for_each(floats),
            _ => {}
        }
    }
    let mut value = json!(entries);
    floats(&mut value);
    value.to_string()
}

async fn confirm(session: &Session) -> Result<()> {
    session
        .post("/api/v1/agent/confirm", &json!({ "password": PASSWORD }))
        .await?
        .expect(200)?;
    Ok(())
}

/// A connected, running PC with its folder `work` as a project.
struct Desk {
    pc: Pc,
    session: Session,
    runner: String,
    project: String,
}

impl Desk {
    async fn new(t: &Ctx) -> Result<Self> {
        let instance = t.fixture().await?;
        let session = login(&instance.base).await?;
        confirm(&session).await?;
        let mut pc = Pc::new(t)?;
        let runner = pc.connect(&session).await?;
        pc.start()?;
        online(&session, &runner, true).await?;
        let project = uuid();
        let desk = Self {
            pc,
            session,
            runner,
            project,
        };
        desk.session
            .post(
                "/api/v1/agent/projects",
                &json!({
                    "id": desk.project, "name": "work", "sourceType": "pc",
                    "sourceRef": format!("{}:{}", desk.runner, desk.pc.work.display()),
                }),
            )
            .await?
            .expect(201)?;
        Ok(desk)
    }

    async fn thread(&self) -> Result<Thread<'_>> {
        let id = uuid();
        self.session
            .post(
                "/api/v1/agent/threads",
                &json!({ "id": id, "projectId": self.project }),
            )
            .await?
            .expect(201)?;
        Ok(Thread {
            session: &self.session,
            id,
        })
    }
}

/// Waits until the PC is seen (or no more seen) by Dar, ready to work.
async fn online(session: &Session, runner: &str, wanted: bool) -> Result<Value> {
    for _ in 0..200 {
        let list = session.get_json("/api/v1/agent/runners").await?;
        let items = list["items"].as_array().context("PCs")?;
        let item = items.iter().find(|r| r["id"] == runner).context("the PC")?;
        let ready = item["info"]["providers"][0]["ready"] == true;
        if item["online"] == wanted && (!wanted || ready) {
            return Ok(item.clone());
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    bail!("the PC did not become online={wanted}")
}

async fn only_the_owner_reaches_a_pc(t: &Ctx) -> Result<()> {
    let instance = t.fixture().await?;
    let session = login(&instance.base).await?;
    // Nothing runs as the user before the password was typed in this session.
    let refused = session
        .post("/api/v1/agent/pair/ABCDEFGH", &json!({}))
        .await?
        .expect(403)?;
    assert_eq!(refused.json()?["error"]["code"], "passwordRequired");
    session
        .post(
            "/api/v1/agent/confirm",
            &json!({ "password": "wrong password" }),
        )
        .await?
        .expect(401)?;
    confirm(&session).await?;
    let unknown = session.get("/api/v1/agent/pair/ABCDEFGH").await?;
    assert_eq!(unknown.status, 404);

    let desk = Desk::new(t).await?;
    let runner = online(&desk.session, &desk.runner, true).await?;
    assert_eq!(runner["name"], "Desk");
    let claude = &runner["info"]["providers"][0];
    assert_eq!(claude["models"][0]["id"], "claude/fixture");
    assert_eq!(runner["info"]["providers"][1]["ready"], false);

    let route = format!("/api/v1/agent/runners/{}/request", desk.runner);
    let ask = json!({ "method": "folders", "params": { "path": "" } });
    let folders = desk.session.post(&route, &ask).await?.expect(200)?.json()?;
    assert_eq!(folders["items"][0]["path"], json!(desk.pc.home));
    let ask = json!({ "method": "folders", "params": { "path": "/etc" } });
    assert_ne!(desk.session.post(&route, &ask).await?.status, 200);
    let ask = json!({ "method": "inspect", "params": { "path": desk.pc.work } });
    let work = desk.session.post(&route, &ask).await?.expect(200)?.json()?;
    assert_eq!(
        (&work["name"], &work["branch"]),
        (&json!("work"), &json!("main"))
    );
    // Only what a page needs to choose a folder.
    let ask = json!({ "method": "terminalClose", "params": { "threadId": uuid() } });
    assert_eq!(desk.session.post(&route, &ask).await?.status, 400);

    let thread = desk.thread().await?;
    let name = format!("other-{}", &uuid()[..8]);
    create_user(&desk.session, &name, "Other", PASSWORD).await?;
    let other = login_as(&instance.base, &name, PASSWORD).await?;
    confirm(&other).await?;
    let list = other.get_json("/api/v1/agent/runners").await?;
    assert_eq!(list["items"], json!([]));
    let ask = json!({ "method": "folders", "params": { "path": "" } });
    // The same answer as for a PC that is off.
    assert_eq!(other.post(&route, &ask).await?.status, 409);
    assert_eq!(other.get(&thread.route("/entries")).await?.status, 404);
    let message =
        json!({ "id": uuid(), "content": "Hi", "settings": { "model": "claude/fixture" } });
    assert_eq!(
        other.post(&thread.route("/send"), &message).await?.status,
        404
    );

    // A token of nobody, and the PC's token for a thread that is not its own.
    let path = format!("/api/v1/agent/runner/attachments/{}/{}", thread.id, uuid());
    assert_eq!(as_program(&instance.base, &path, "nothing").await?, 401);

    // Removed: the runner learns that it has no Dar any more and ends.
    desk.session
        .delete(&format!("/api/v1/agent/runners/{}", desk.runner))
        .await?
        .expect(200)?;
    let list = desk.session.get_json("/api/v1/agent/runners").await?;
    let left = list["items"].as_array().context("PCs")?;
    assert!(left.iter().all(|r| r["id"] != desk.runner.as_str()));
    assert_ne!(
        thread
            .session
            .post(&thread.route("/send"), &message)
            .await?
            .status,
        200
    );
    Ok(())
}

async fn turns_ask_steer_queue_and_stop(t: &Ctx) -> Result<()> {
    let desk = Desk::new(t).await?;
    let thread = desk.thread().await?;
    let mut page = Page::open(&desk.session, &thread.id).await?;

    thread.send("Hello there my friend", json!({})).await?;
    let turn = page.turns(1).await?;
    assert_eq!(turn["status"], "completed", "{turn:#}");
    assert_eq!(turn["body"]["usage"]["output"], 7);
    assert_eq!(page.texts(), ["[new] Hello there my friend"]);
    assert!(page.appended > 0, "text arrives while it is written");
    assert_eq!(page.state["context"]["window"], 200_000);
    // What is stored is what the page saw arriving.
    let stored = Page::open(&desk.session, &thread.id).await?;
    assert_eq!(whole(&stored.entries), whole(&page.entries));

    thread.send("ask", json!({})).await?;
    let card = page.waiting().await?;
    assert_eq!(card["body"]["detail"], "touch run.txt");
    assert!(!desk.pc.work.join("run.txt").exists());
    let no = json!({ "kind": "decide", "decision": "deny", "message": "not now" });
    thread.reply(&card, no.clone()).await?;
    page.turns(2).await?;
    assert_eq!(
        page.texts()[1],
        "Not run: The user refused this and said: not now"
    );
    assert!(!desk.pc.work.join("run.txt").exists());
    assert_ne!(
        desk.session
            .post(
                &thread.route(&format!("/entries/{}/reply", card["id"].as_str().unwrap())),
                &no
            )
            .await?
            .status,
        200,
        "a decision is made once"
    );
    thread.send("ask", json!({})).await?;
    let card = page.waiting().await?;
    thread
        .reply(&card, json!({ "kind": "decide", "decision": "once" }))
        .await?;
    page.turns(3).await?;
    assert_eq!(fs::read_to_string(desk.pc.work.join("run.txt"))?, "ran\n");
    let command = page.of("command").pop().context("a command")?;
    assert_eq!(command["body"]["output"], "ran");

    thread.send("question", json!({})).await?;
    let card = page.waiting().await?;
    let id = card["body"]["questions"][0]["id"].as_str().context("ID")?;
    thread
        .reply(&card, json!({ "kind": "answer", "answers": { id: ["B"] } }))
        .await?;
    page.turns(4).await?;
    assert_eq!(page.texts().pop(), Some("You chose \"B\"."));

    // A message joins the running turn.
    thread.send("wait", json!({})).await?;
    page.until(|p| p.texts().last() == Some(&"Waiting for you."))
        .await?;
    thread.send("hurry", json!({})).await?;
    page.turns(5).await?;
    assert_eq!(page.texts().pop(), Some("Also: hurry"));
    assert_eq!(
        page.of("user").pop().context("message")?["body"]["steered"],
        true
    );

    // Or waits for the next one; after a stop it waits until the user goes on.
    thread.send("wait", json!({})).await?;
    page.until(|p| p.texts().last() == Some(&"Waiting for you."))
        .await?;
    let queue = json!({ "queue": true });
    thread.send("Later", queue.clone()).await?;
    thread.send("Never", queue).await?;
    page.until(|p| p.state["queue"].as_array().is_some_and(|q| q.len() == 2))
        .await?;
    let never = page.state["queue"][1]["id"].clone();
    thread
        .post("/queue", json!({ "action": "remove", "id": never }))
        .await?;
    thread.post("/stop", json!({})).await?;
    let turn = page.turns(6).await?;
    assert_eq!(turn["status"], "cancelled");
    assert_eq!(page.state["held"], true);
    thread.post("/queue", json!({ "action": "resume" })).await?;
    page.turns(7).await?;
    assert_eq!(page.texts().pop(), Some("[new] Later"));
    assert_eq!(page.state["queue"].as_array().map_or(0, Vec::len), 0);

    let commands = thread
        .ask("commands", json!({ "provider": "claude" }))
        .await?;
    assert_eq!(commands["items"][0]["name"], "review");
    Ok(())
}

async fn changes_are_reviewed_committed_and_undone(t: &Ctx) -> Result<()> {
    let desk = Desk::new(t).await?;
    let thread = desk.thread().await?;
    let mut page = Page::open(&desk.session, &thread.id).await?;
    let made = desk.pc.work.join("made.txt");
    fs::write(desk.pc.work.join("read.me"), "two\n")?;

    let sent = thread.send("edit", json!({})).await?;
    let id = sent["entries"][0]["id"].clone();
    let turn = page.turns(1).await?;
    assert_eq!(
        turn["body"]["changed"],
        json!({ "files": 1, "added": 1, "removed": 0, "checkpoint": true })
    );
    let scope = json!({ "scope": { "kind": "turn", "turnId": id } });
    let changes = thread.ask("changes", scope).await?;
    assert_eq!(changes["files"].as_array().map(Vec::len), Some(1));
    assert_eq!(changes["files"][0]["path"], "made.txt");
    let all = json!({ "scope": { "kind": "uncommitted" } });
    let changes = thread.ask("changes", all.clone()).await?;
    assert_eq!(changes["files"].as_array().map(Vec::len), Some(2));

    // Undoing the turn leaves the user's own change.
    thread.ask("restore", json!({ "turnId": id })).await?;
    assert!(!made.exists());
    assert_eq!(fs::read_to_string(desk.pc.work.join("read.me"))?, "two\n");

    thread.send("edit", json!({})).await?;
    page.turns(2).await?;
    let commit =
        json!({ "action": { "kind": "commit", "message": "Make it", "paths": ["made.txt"] } });
    thread.ask("gitAction", commit).await?;
    assert_eq!(desk.pc.git(&["log", "-1", "--format=%s"])?, "Make it");
    assert_eq!(
        desk.pc.git(&["show", "--name-only", "--format="])?,
        "made.txt"
    );
    let discard = json!({ "action": { "kind": "discard", "paths": ["read.me"] } });
    thread.ask("gitAction", discard).await?;
    assert_eq!(desk.pc.git(&["status", "--porcelain"])?, "");
    assert_eq!(thread.ask("changes", all).await?["files"], json!([]));

    let remote = desk.pc.home.join("remote.git");
    let place = remote.display().to_string();
    desk.pc.git(&["init", "-q", "--bare", &place])?;
    desk.pc.git(&["remote", "add", "origin", &place])?;
    let branch = json!({ "action": { "kind": "branch", "name": "try/it" } });
    thread.ask("gitAction", branch).await?;
    thread
        .ask("gitAction", json!({ "action": { "kind": "push" } }))
        .await?;
    let status = thread.ask("gitStatus", json!({})).await?;
    assert_eq!(status["branch"], "try/it", "{status}");
    let pushed = desk.pc.git(&["ls-remote", "origin", "try/it"])?;
    assert!(pushed.starts_with(&desk.pc.git(&["rev-parse", "HEAD"])?));
    Ok(())
}

async fn agents_start_others_and_prompts_start_by_themselves(t: &Ctx) -> Result<()> {
    let desk = Desk::new(t).await?;
    let session = &desk.session;
    let thread = desk.thread().await?;
    let mut page = Page::open(session, &thread.id).await?;
    let origin = |entry: &Value| entry["body"]["origin"].clone();

    // An agent starts another one and hears its last words.
    let start = r#"use delegate_task {"task":"where","title":"Look around"}"#;
    thread.send(start, json!({})).await?;
    page.turns(2).await?;
    let result = page.of("user").pop().context("the result")?.clone();
    assert_eq!(origin(&result)["kind"], "result", "{result:#}");
    assert_eq!(result["body"]["text"], json!(desk.pc.work));
    let child = origin(&result)["threadId"]
        .as_str()
        .context("ID")?
        .to_owned();
    let threads = session.get_json("/api/v1/agent/threads").await?;
    let listed = threads["items"].as_array().context("threads")?.iter();
    let listed = listed.clone().find(|t| t["id"] == child.as_str());
    let listed = listed.context("the started thread")?;
    assert_eq!(listed["title"], "Look around");
    assert_eq!(listed["childOf"], thread.id.as_str(), "{listed:#}");
    let told = Page::open(session, &child).await?;
    assert_eq!(origin(told.of("user")[0])["threadId"], thread.id.as_str());

    // A secret is typed on the page and no one reads it there again.
    let ask = r#"use request_secret {"label":"Token","reason":"To sign in"}"#;
    thread.send(ask, json!({})).await?;
    let card = page.waiting().await?;
    assert_eq!(card["body"]["questions"][0]["secret"], true, "{card:#}");
    let answers = json!({ "kind": "answer", "answers": { "value": ["hunter2!"] } });
    thread.reply(&card, answers).await?;
    page.turns(3).await?;
    let text = page.texts().pop().context("text")?;
    assert!(text.contains("stored"), "{text}");
    let stored = session.get(&thread.route("/entries")).await?;
    assert!(!stored.text().contains("hunter2"));

    // A schedule of the agent, and one of the page that is due at once.
    let every = r#"use schedule_task {"title":"Triage","prompt":"where","schedule":{"type":"interval","everyMs":3600000}}"#;
    thread.send(every, json!({})).await?;
    page.turns(4).await?;
    let list = session.get_json("/api/v1/agent/schedules").await?;
    let made = &list["items"][0];
    assert_eq!(made["title"], "Triage", "{list:#}");
    assert_eq!(made["settings"]["model"], "claude/fixture");
    assert!(made["nextAt"].as_f64() > Some(0.0));
    let route = format!("/api/v1/agent/schedules/{}", uuid());
    let soon = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?;
    let schedule = json!({
        "projectId": desk.project, "title": "Soon", "prompt": "where", "enabled": true,
        "threadId": thread.id, "settings": { "model": "claude/fixture" },
        "when": { "kind": "once", "at": soon.as_millis() as f64 + 500.0 },
    });
    session.put(&route, &schedule).await?.expect(200)?;
    page.turns(5).await?;
    let started = page.of("user").pop().context("the prompt")?.clone();
    assert_eq!(origin(&started)["title"], "Soon");
    let list = session.get_json("/api/v1/agent/schedules").await?;
    let once = list["items"].as_array().context("schedules")?.iter();
    let once = once
        .clone()
        .find(|s| s["title"] == "Soon")
        .context("Soon")?;
    assert_eq!(once["enabled"], false);
    assert_eq!(once["lastThread"], thread.id.as_str());
    let run = format!("{route}/start");
    session.post(&run, &json!({})).await?.expect(200)?;
    page.turns(6).await?;
    session.delete(&route).await?.expect(200)?;
    session.post(&run, &json!({})).await?.expect(404)?;
    Ok(())
}

/// Has the thread's agent use a tool of Dar's and answers what the tool said.
async fn used(thread: &Thread<'_>, page: &mut Page, name: &str, input: Value) -> Result<Value> {
    let turns = page.of("turn").len();
    thread
        .send(&format!("use {name} {input}"), json!({}))
        .await?;
    page.turns(turns + 1).await?;
    let said = page.texts().pop().context("text")?;
    let answer = serde_json::from_str(said).ok();
    answer.context(format!("{name} said {said}"))
}

async fn agents_use_the_tools_of_dar(t: &Ctx) -> Result<()> {
    let desk = Desk::new(t).await?;
    let session = &desk.session;
    let thread = desk.thread().await?;
    let mut page = Page::open(session, &thread.id).await?;

    // A page, which its address gives without any rights.
    let html = "<h1>Sales</h1><script>document.title = 'ran'</script>";
    let input = json!({ "title": "Sales", "html": html, "height": 300 });
    used(&thread, &mut page, "html_render", input).await?;
    let entry = page.of("page").pop().context("the page")?.clone();
    assert_eq!(entry["body"]["title"], "Sales", "{entry:#}");
    let id = entry["id"].as_str().context("ID")?;
    let shown = session.get(&thread.route(&format!("/shown/{id}"))).await?;
    assert!(shown.text().contains(html));
    let policy = shown.header("content-security-policy").unwrap_or_default();
    assert!(
        policy.starts_with("sandbox allow-scripts; default-src 'none'"),
        "{policy}"
    );
    let other = {
        let name = format!("shown-{}", &uuid()[..8]);
        create_user(session, &name, "Other", PASSWORD).await?;
        login_as(&t.fixture().await?.base, &name, PASSWORD).await?
    };
    let theirs = other.get(&thread.route(&format!("/shown/{id}"))).await?;
    assert_eq!(theirs.status, 404);

    // Its own thread, projects and links.
    let own = used(
        &thread,
        &mut page,
        "thread_read",
        json!({ "threadId": thread.id }),
    )
    .await?;
    assert!(own.to_string().contains("html_render"), "{own:#}");
    let projects = used(&thread, &mut page, "project_list", json!({})).await?;
    assert!(
        projects.to_string().contains(desk.project.as_str()),
        "{projects:#}"
    );
    let url = "https://github.com/a/b/pull/7";
    used(
        &thread,
        &mut page,
        "link_pull_request",
        json!({ "url": url }),
    )
    .await?;
    assert_eq!(page.state["links"][0]["url"], url, "{:#}", page.state);
    let listed = used(&thread, &mut page, "list_thread_pull_requests", json!({})).await?;
    assert!(listed.to_string().contains(url), "{listed:#}");

    // Another thread, waited for within the turn.
    let task = json!({ "task": "where", "mode": "wait" });
    let task = used(&thread, &mut page, "delegate_task", task).await?;
    assert_eq!(task["workState"], "result_available", "{task:#}");
    assert!(
        task["summary"]
            .to_string()
            .contains(&*desk.pc.work.to_string_lossy())
    );
    let status = json!({ "taskId": task["taskId"] });
    let status = used(&thread, &mut page, "task_status", status).await?;
    assert_eq!(status["summary"], task["summary"]);
    let found = json!({ "query": "delegate_task" });
    let found = used(&thread, &mut page, "thread_search", found).await?;
    assert!(found.to_string().contains(&thread.id), "{found:#}");

    // Pinned and settled threads are the user's preferences.
    let pin = json!({ "threadId": thread.id, "action": "pin" });
    used(&thread, &mut page, "thread_organize", pin).await?;
    let preferences = session.get("/api/v1/pim/preferences").await?;
    assert!(preferences.text().contains(&thread.id));
    Ok(())
}

async fn a_program_on_the_pc_needs_no_page(t: &Ctx) -> Result<()> {
    let desk = Desk::new(t).await?;
    // Something else of the user, which the program must not see.
    let elsewhere = uuid();
    desk.session
        .post(
            "/api/v1/agent/projects",
            &json!({ "id": elsewhere, "name": "Notes", "sourceType": "scratch", "sourceRef": "scratch" }),
        )
        .await?
        .expect(201)?;
    let mut program = Program::open(&desk.pc)?;
    let hello = program.until(|e| e["type"] == "pc")?;
    assert_eq!(hello["online"], true);
    assert_eq!(hello["info"]["providers"][0]["id"], "claude");

    let id = uuid();
    let folder = desk.pc.work.display().to_string();
    program.ask("dar", "newThread", json!({ "id": id, "folder": folder }))?;
    let list = program.ask("dar", "threads", json!({}))?;
    assert_eq!(list["projects"].as_array().map(Vec::len), Some(1));
    assert_eq!(list["projects"][0]["id"], desk.project.as_str());
    assert_eq!(list["threads"][0]["id"], id.as_str());

    // A page sees the whole turn too, with the answer the program gave.
    let mut page = Page::open(&desk.session, &id).await?;
    program.ask("dar", "watch", json!({ "threadId": id }))?;
    let settings = json!({ "model": "claude/haiku", "permission": "supervised", "plan": false });
    let message = json!({ "threadId": id, "id": uuid(), "content": "ask", "settings": settings });
    program.ask("dar", "send", message)?;
    let entry = program
        .until(|e| e["event"]["type"] == "entry" && e["event"]["entry"]["status"] == "waiting")?;
    let entry = entry["event"]["entry"]["id"].clone();
    let reply = json!({ "kind": "decide", "decision": "once" });
    program.ask(
        "dar",
        "reply",
        json!({ "threadId": id, "entryId": entry, "reply": reply }),
    )?;
    program.until(|e| e["event"]["type"] == "state" && e["event"]["state"]["status"] == "idle")?;
    page.turns(1).await?;
    let entries = program.ask("dar", "entries", json!({ "threadId": id }))?;
    let kinds: Vec<&str> = entries["entries"]
        .as_array()
        .context("entries")?
        .iter()
        .filter_map(|e| e["body"]["kind"].as_str())
        .collect();
    assert_eq!(kinds.first(), Some(&"user"));
    assert_eq!(kinds.last(), Some(&"turn"));

    let place = json!({ "threadId": id, "folder": folder });
    let status = program.ask("pc", "gitStatus", json!({ "place": place }))?;
    assert!(status["branch"].is_string(), "{status}");
    let refused = program.ask("dar", "entries", json!({ "threadId": uuid() }));
    assert!(refused.is_err(), "a thread that is not there");
    Ok(())
}

async fn threads_are_edited_forked_and_talked_about(t: &Ctx) -> Result<()> {
    let desk = Desk::new(t).await?;
    let thread = desk.thread().await?;
    let mut page = Page::open(&desk.session, &thread.id).await?;
    let made = desk.pc.work.join("made.txt");
    thread.send("First", json!({})).await?;
    page.turns(1).await?;
    let sent = thread.send("edit", json!({})).await?;
    let old = sent["entries"][0]["id"].clone();
    page.turns(2).await?;
    assert!(made.exists());

    // Another message in place of the second: the files go back, and the agent forgets.
    thread.ask("restore", json!({ "turnId": old })).await?;
    assert!(!made.exists());
    thread.send("Other", json!({ "replaces": old })).await?;
    page.until(|p| p.of("turn").len() == 1).await?;
    page.turns(2).await?;
    let answer = page.texts()[1].to_owned();
    assert!(answer.starts_with("[new] <earlier-messages>"), "{answer}");
    assert!(answer.contains("User:\nFirst") && answer.ends_with("Other"));
    assert!(!answer.contains("made a file"));
    let stored = Page::open(&desk.session, &thread.id).await?;
    assert_eq!(whole(&stored.entries), whole(&page.entries));

    let fork = async |body: Value| -> Result<Thread<'_>> {
        let id = uuid();
        let mut body = body;
        body["id"] = json!(id);
        let route = thread.route("/fork");
        desk.session.post(&route, &body).await?.expect(201)?;
        Ok(Thread {
            session: &desk.session,
            id,
        })
    };
    // A side chat starts while the thread works, and both go on.
    thread.send("wait", json!({})).await?;
    page.until(|p| p.texts().last() == Some(&"Waiting for you."))
        .await?;
    let side = fork(json!({ "side": true })).await?;
    let mut beside = Page::open(&desk.session, &side.id).await?;
    assert_eq!(beside.state["sideOf"]["threadId"], thread.id.as_str());
    side.send("What is this about?", json!({})).await?;
    beside.turns(1).await?;
    let answer = beside.texts()[0];
    assert!(answer.contains("User:\nFirst") && answer.contains("Waiting for you."));
    assert!(answer.contains("This is a side chat"), "{answer}");
    assert_eq!(page.state["status"], "running");
    thread.send("enough", json!({})).await?;
    page.turns(3).await?;

    let first = page.of("turn")[0]["sequence"].clone();
    let copy = fork(json!({ "sequence": first })).await?;
    let mut copied = Page::open(&desk.session, &copy.id).await?;
    assert_eq!(copied.texts(), ["[new] First"]);
    copy.send("Go on", json!({})).await?;
    copied.turns(2).await?;
    assert!(copied.texts()[1].contains("User:\nFirst"));
    assert_eq!(page.of("turn").len(), 3);
    Ok(())
}

/// A browser maker's notification service: what it was sent, head and body.
pub async fn service() -> Result<(
    String,
    tokio::sync::mpsc::UnboundedReceiver<(String, usize)>,
)> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = format!("http://{}/device", listener.local_addr()?);
    let (send, sent) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut bytes = Vec::new();
            while !bytes.windows(4).any(|w| w == b"\r\n\r\n") {
                if !matches!(socket.read_buf(&mut bytes).await, Ok(n) if n > 0) {
                    break;
                }
            }
            let at = bytes.windows(4).position(|w| w == b"\r\n\r\n").unwrap_or(0);
            let head = String::from_utf8_lossy(&bytes[..at]).to_lowercase();
            let length = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length: "))
                .and_then(|n| n.parse().ok())
                .unwrap_or(0);
            while bytes.len() < at + 4 + length {
                if !matches!(socket.read_buf(&mut bytes).await, Ok(n) if n > 0) {
                    break;
                }
            }
            let gone = "HTTP/1.1 201 Created\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";
            let _ = socket.write_all(gone.as_bytes()).await;
            let _ = send.send((head, bytes.len() - at - 4));
        }
    });
    Ok((address, sent))
}

async fn devices_are_told_while_no_page_is_open(t: &Ctx) -> Result<()> {
    let desk = Desk::new(t).await?;
    let thread = desk.thread().await?;
    let (endpoint, mut sent) = service().await?;
    let key = desk.session.get_json("/api/v1/agent/push").await?;
    assert_eq!(key["key"].as_str().map(str::len), Some(87));
    // The keys of the standard's example; any browser's would do.
    let keys = json!({ "auth": "BTBZMqHH6r4Tts7J_aSIgg",
        "p256dh": "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4" });
    let device = json!({ "endpoint": endpoint, "keys": keys });
    let push = "/api/v1/agent/push";
    desk.session.post(push, &device).await?.expect(200)?;
    let bad = json!({ "endpoint": "ftp://example.test/", "keys": keys });
    assert_eq!(desk.session.post(push, &bad).await?.status, 400);

    let next = async |sent: &mut tokio::sync::mpsc::UnboundedReceiver<_>| {
        let wait = std::time::Duration::from_secs(20);
        tokio::time::timeout(wait, sent.recv())
            .await
            .context("a notification")?
            .context("the service")
    };
    let mut page = Page::open(&desk.session, &thread.id).await?;
    thread.send("ask", json!({})).await?;
    let card = page.waiting().await?;
    let (head, length): (String, usize) = next(&mut sent).await?;
    assert!(head.starts_with("post /device"), "{head}");
    assert!(
        head.contains("content-encoding: aes128gcm") && head.contains("authorization: vapid t=")
    );
    let topic = |head: &str| {
        let topic = head.lines().find_map(|l| l.strip_prefix("topic: "));
        topic.map(str::to_owned)
    };
    assert_eq!(topic(&head).map(|t| t.len()), Some(24));
    assert!(length > 150, "{length}");
    thread
        .reply(&card, json!({ "kind": "decide", "decision": "once" }))
        .await?;
    page.turns(1).await?;
    // The same topic: it takes the place of the first one.
    let second: (String, usize) = next(&mut sent).await?;
    assert_eq!(topic(&second.0), topic(&head));
    // Stopped by the user: nobody has to be told.
    thread.send("wait", json!({})).await?;
    page.until(|p| p.texts().last() == Some(&"Waiting for you."))
        .await?;
    thread.post("/stop", json!({})).await?;
    page.turns(2).await?;
    // After signing out this browser hears nothing.
    let other = login(&desk.session.base).await?;
    desk.session
        .post("/api/v1/auth/logout", &json!({}))
        .await?
        .expect(200)?;
    confirm(&other).await?;
    let thread = Thread {
        session: &other,
        id: thread.id,
    };
    let mut page = Page::open(&other, &thread.id).await?;
    thread.send("Hello", json!({})).await?;
    page.turns(3).await?;
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(sent.try_recv().is_err());
    Ok(())
}

async fn lost_connections_lose_nothing(t: &Ctx) -> Result<()> {
    let mut desk = Desk::new(t).await?;
    let thread_id = desk.thread().await?.id;
    let session = desk.session.clone();
    let thread = Thread {
        session: &session,
        id: thread_id,
    };
    let mut page = Page::open(&session, &thread.id).await?;
    thread.send("First", json!({})).await?;
    page.turns(1).await?;

    // The PC fails in the middle of a turn. When it is back, the turn has ended.
    thread.send("wait", json!({})).await?;
    page.until(|p| p.texts().last() == Some(&"Waiting for you."))
        .await?;
    desk.pc.kill()?;
    online(&session, &desk.runner, false).await?;
    desk.pc.start()?;
    page.until(|p| p.state["status"] == "idle").await?;
    assert_eq!(page.state["outcome"], "interrupted");
    online(&session, &desk.runner, true).await?;

    // A message while the PC is away waits for it, and the conversation goes on.
    desk.pc.stop();
    online(&session, &desk.runner, false).await?;
    thread.send("Second", json!({})).await?;
    page.until(|p| p.state["status"] == "queued").await?;
    let ended = page.of("turn").len();
    desk.pc.start()?;
    page.turns(ended + 1).await?;
    assert_eq!(page.texts().pop(), Some("[again] Second"));

    // It can also be taken back.
    desk.pc.stop();
    online(&session, &desk.runner, false).await?;
    thread.send("Third", json!({})).await?;
    let stopped = thread.post("/stop", json!({})).await?;
    assert_eq!(stopped["state"]["status"], "idle");
    let refused = session
        .post(
            &thread.route("/request"),
            &json!({ "method": "gitStatus", "params": {} }),
        )
        .await?;
    assert_eq!(refused.status, 409);
    desk.pc.start()?;
    online(&session, &desk.runner, true).await?;

    // Claude forgot the conversation: the next message tells it what was said.
    fs::write(desk.pc.home.join("claude-session"), "another")?;
    thread.send("Fourth", json!({})).await?;
    let count = page.of("turn").len() + 1;
    page.until(|p| p.state["status"] == "idle" && p.of("turn").len() >= count)
        .await?;
    if page.texts().pop().is_none_or(|t| !t.contains("Fourth")) {
        thread.send("Fourth", json!({})).await?;
        page.turns(count + 1).await?;
    }
    let told = page.texts().pop().context("text")?;
    assert!(
        told.starts_with("[new]") && told.contains("Second"),
        "{told}"
    );

    // Dar restarts while a turn runs: the runner tells it what it missed.
    let instance = t.fixture().await?;
    let turns = page.of("turn").len();
    thread
        .send(
            "one two three four five six seven eight nine ten eleven twelve thirteen fourteen",
            json!({}),
        )
        .await?;
    page.until(|p| p.state["status"] == "running").await?;
    instance.restart().await?;
    online(&session, &desk.runner, true).await?;
    let mut page = Page::open(&session, &thread.id).await?;
    let turn = page.turns(turns + 1).await?;
    assert_eq!(turn["status"], "completed", "{turn:#}");
    assert!(
        page.texts()
            .pop()
            .is_some_and(|t| t.ends_with("thirteen fourteen"))
    );
    // The password is asked for again.
    let refused = session
        .post(
            &thread.route("/request"),
            &json!({ "method": "gitStatus", "params": {} }),
        )
        .await?;
    assert_eq!(refused.status, 403);
    Ok(())
}

async fn files_terminals_and_worktrees(t: &Ctx) -> Result<()> {
    let desk = Desk::new(t).await?;
    let thread = desk.thread().await?;
    let mut page = Page::open(&desk.session, &thread.id).await?;

    let files = desk
        .session
        .get_json(&thread.route("/files?query=read"))
        .await?;
    assert_eq!(files["items"][0], "read.me", "{files}");
    let file = desk
        .session
        .get_json(&thread.route("/file?path=read.me"))
        .await?;
    assert_eq!(file["content"], "one\n", "{file}");
    let out = desk
        .session
        .get(&thread.route("/file?path=../bin/claude"))
        .await?;
    assert_ne!(out.status, 200);

    // An attachment is a file on the PC that the agent can read.
    let attachment = uuid();
    desk.session
        .request(
            "PUT",
            &thread.route(&format!("/attachments/{attachment}?name=notes.csv")),
        )
        .header("content-type", "text/csv")
        .body("a,b\n")
        .send()
        .await?
        .error_for_status()?;
    let attachments = json!([{ "id": attachment, "name": "x", "mediaType": "x/y", "size": 0 }]);
    thread
        .send("See this", json!({ "attachments": attachments }))
        .await?;
    page.turns(1).await?;
    let said = page.texts().pop().context("text")?.to_owned();
    let path = said
        .split_whitespace()
        .find(|w| w.contains("notes.csv"))
        .context(said.clone())?
        .trim_matches(|c: char| !c.is_alphanumeric() && c != '/');
    assert_eq!(fs::read_to_string(path)?, "a,b\n");

    let open = json!({ "rows": 24, "cols": 80 });
    thread.post("/terminal", open).await?;
    thread
        .post("/terminal/input", json!({ "data": "echo $((6*7))-$PWD\n" }))
        .await?;
    let here = format!("42-{}", desk.pc.work.display());
    thread.terminal(&here).await?;
    desk.session
        .delete(&thread.route("/terminal"))
        .await?
        .expect(200)?;

    // A thread in its own worktree does not touch the project's folder.
    let apart = desk.thread().await?;
    let workspace = json!({ "workspace": { "worktree": true, "base": "main" } });
    desk.session
        .patch(&apart.route("/state"), &workspace)
        .await?
        .expect(200)?;
    let mut page = Page::open(&desk.session, &apart.id).await?;
    apart.send("edit", json!({})).await?;
    page.turns(1).await?;
    assert!(!desk.pc.work.join("made.txt").exists());
    let path = page.state["workspace"]["path"]
        .as_str()
        .context("a path")?
        .to_owned();
    let branch = page.state["workspace"]["branch"]
        .as_str()
        .context("a branch")?
        .to_owned();
    assert_eq!(
        fs::read_to_string(Path::new(&path).join("made.txt"))?,
        "new\n"
    );
    assert!(
        desk.pc
            .git(&["branch", "--list", &branch])?
            .contains(&branch)
    );
    desk.session.delete(&apart.route("")).await?.expect(200)?;
    for _ in 0..50 {
        if !Path::new(&path).exists() {
            return Ok(());
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    bail!("the worktree of a deleted thread is still there")
}

async fn repositories_in_dar_are_cloned_and_pushed(t: &Ctx) -> Result<()> {
    let desk = Desk::new(t).await?;
    let id = repository(t, &desk.session, "Big project").await?;
    let route = format!("/api/v1/agent/runners/{}/repository", desk.runner);
    let clone = async |body: Value| desk.session.post(&route, &body).await;

    assert_eq!(clone(json!({ "folderId": uuid() })).await?.status, 404);
    let made = clone(json!({ "folderId": id })).await?.expect(200)?;
    let made = made.json()?;
    let path = made["path"].as_str().context("a path")?.to_owned();
    let folder = Path::new(&path).to_owned();
    assert_eq!(folder, desk.pc.home.join("dar-repos/Big-project"));
    assert!(folder.join("file-229.txt").exists());
    let git = |args: &[&str]| {
        let mut all = vec!["-C", &path];
        all.extend(args);
        desk.pc.git(&all)
    };

    // The password is not in the clone, and opens nothing but this repository.
    let config = fs::read_to_string(folder.join(".git/config"))?;
    let file = desk.pc.home.join("state/dar-runner/repositories").join(&id);
    let secret = fs::read_to_string(&file)?;
    let secret = secret.lines().find_map(|l| l.strip_prefix("password="));
    let secret = secret.context("a password")?.to_owned();
    assert!(!config.contains(&secret));
    let other = repository(t, &desk.session, "Other").await?;
    let base = &desk.session.base;
    let reach = async |path: &str| -> Result<u16> {
        let request = client().get(format!("{base}{path}"));
        let answer = request.basic_auth("admin", Some(&secret)).send().await?;
        Ok(answer.status().as_u16())
    };
    let refs = "info/refs?service=git-upload-pack";
    assert_eq!(reach(&format!("/dav/git/{id}.git/{refs}")).await?, 200);
    assert_eq!(reach(&format!("/dav/git/{other}.git/{refs}")).await?, 403);
    assert_eq!(reach("/dav/files/admin/").await?, 403);

    // An agent works in it like in any folder, and its commit goes to Dar.
    let project = uuid();
    desk.session
        .post(
            "/api/v1/agent/projects",
            &json!({
                "id": project, "name": "Big project", "sourceType": "pc",
                "sourceRef": format!("{}:{path}", desk.runner),
            }),
        )
        .await?
        .expect(201)?;
    let thread = async || -> Result<Thread<'_>> {
        let id = uuid();
        let new = json!({ "id": id, "projectId": project });
        let made = desk.session.post("/api/v1/agent/threads", &new).await?;
        made.expect(201)?;
        Ok(Thread {
            session: &desk.session,
            id,
        })
    };
    let first = thread().await?;
    let mut page = Page::open(&desk.session, &first.id).await?;
    first.send("edit", json!({})).await?;
    page.turns(1).await?;
    let commit = json!({ "action": { "kind": "commit", "message": "By an agent" } });
    first.ask("gitAction", commit).await?;
    let push = json!({ "action": { "kind": "push" } });
    first.ask("gitAction", push).await?;
    let head = git(&["rev-parse", "HEAD"])?;
    let remote = git(&["ls-remote", "origin", "refs/heads/main"])?;
    assert!(remote.starts_with(&head), "{remote}");

    // A new thread in its own worktree starts from what Dar has now.
    git(&["reset", "-q", "--hard", "HEAD~1"])?;
    let second = thread().await?;
    let workspace = json!({ "workspace": { "worktree": true } });
    desk.session
        .patch(&second.route("/state"), &workspace)
        .await?
        .expect(200)?;
    let mut page = Page::open(&desk.session, &second.id).await?;
    second.send("Hello", json!({})).await?;
    page.turns(1).await?;
    let tree = page.state["workspace"]["path"].as_str().context("a path")?;
    assert!(Path::new(tree).join("made.txt").exists());

    // Again: the clone that is there is used, with a new password. The old one is over.
    let again = clone(json!({ "folderId": id })).await?.expect(200)?;
    assert_eq!(again.json()?["path"], json!(path));
    assert_eq!(reach(&format!("/dav/git/{id}.git/{refs}")).await?, 401);
    git(&["fetch", "-q"])?;
    // Another folder's files are never replaced.
    let taken = json!({ "folderId": id, "path": desk.pc.work });
    assert_ne!(clone(taken).await?.status, 200);
    let outside = json!({ "folderId": id, "path": "/tmp/dar-outside" });
    assert_ne!(clone(outside).await?.status, 200);

    // Without the PC its passwords are over too.
    desk.session
        .delete(&format!("/api/v1/agent/runners/{}", desk.runner))
        .await?
        .expect(200)?;
    assert!(git(&["fetch", "-q"]).is_err());
    Ok(())
}
