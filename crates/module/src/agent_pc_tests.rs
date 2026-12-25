//! The life of a message to a PC: sent, confirmed, joined, queued, interrupted.

use serde_json::{Value, json};
use spacetimedb::ReducerContext;
use spacetimedb::test_utils::TestContext;

use crate::agent::agent_operation;
use crate::agent_pc::{page_operation, runner_operation};
use crate::tests::{ACCOUNT, account_with_password, setup, tx};
use crate::{Res, stringify};

const RUNNER: &str = "77777777-7777-4777-8777-777777777777";
const PROJECT: &str = "88888888-8888-4888-8888-888888888888";
const THREAD: &str = "99999999-9999-4999-8999-999999999999";

fn uuid(n: u32) -> String {
    format!("{n:08x}-0000-4000-8000-000000000000")
}

fn old_api(ctx: &ReducerContext, operation: &str, document: Value) -> Res<Value> {
    let map = document.as_object().unwrap().clone();
    agent_operation(ctx, ACCOUNT, operation, &map, &|_| true, "session")
}

struct Pc {
    test: TestContext,
}

impl Pc {
    fn new() -> Self {
        let test = setup();
        account_with_password(&test, "v2 files:read files:write");
        let pc = Self { test };
        pc.page(
            "addRunner",
            json!({ "id": RUNNER, "name": "desk", "digest": "ab".repeat(32) }),
        )
        .unwrap();
        tx(&pc.test, |ctx| {
            old_api(
                ctx,
                "createProject",
                json!({ "id": PROJECT, "name": "dar", "sourceType": "pc", "sourceRef": format!("{RUNNER}:/home/a/dar") }),
            )?;
            old_api(ctx, "createThread", json!({ "id": THREAD, "projectId": PROJECT }))
        })
        .unwrap();
        pc
    }

    fn page(&self, operation: &str, document: Value) -> Result<Value, String> {
        tx(&self.test, |ctx| {
            page_operation(ctx, ACCOUNT, operation, &stringify(&document))
        })
    }

    fn runner(&self, operation: &str, mut document: Value) -> Result<Value, String> {
        document["runnerId"] = json!(RUNNER);
        tx(&self.test, |ctx| {
            runner_operation(ctx, operation, &stringify(&document))
        })
    }

    fn send(&self, n: u32, text: &str, queue: bool) -> Value {
        self.page(
            "send",
            json!({ "threadId": THREAD, "id": uuid(n), "content": text, "queue": queue,
                "settings": { "model": "claude/haiku", "permission": "workspace", "plan": false } }),
        )
        .unwrap()
    }

    fn accept(&self, n: u32) -> Value {
        self.runner(
            "accepted",
            json!({ "threadId": THREAD, "messageId": uuid(n) }),
        )
        .unwrap()
    }

    fn text(&self, n: u32, text: &str, status: &str) -> Value {
        self.runner(
            "report",
            json!({ "threadId": THREAD, "entries": [{ "id": uuid(n), "turnId": uuid(1), "status": status,
                "body": { "kind": "text", "text": text }, "createdAt": 1, "modifiedAt": 1 }] }),
        )
        .unwrap()
    }

    fn finish(&self, outcome: &str) -> Value {
        self.runner(
            "report",
            json!({ "threadId": THREAD, "state": { "status": "idle", "outcome": outcome, "sessions": { "claude": "s-1" } } }),
        )
        .unwrap()
    }
}

fn texts(value: &Value) -> Vec<String> {
    value["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            e["body"]["text"]
                .as_str()
                .unwrap_or_else(|| e["body"]["kind"].as_str().unwrap())
                .to_owned()
        })
        .collect()
}

#[test]
fn a_message_is_sent_until_the_runner_confirms_it() {
    let pc = Pc::new();
    let sent = pc.send(1, "Fix the bug", false);
    assert_eq!(sent["state"]["status"], "queued");
    assert_eq!(sent["title"], "Fix the bug");
    assert_eq!(sent["deliver"][0]["folder"], "/home/a/dar");
    assert_eq!(sent["deliver"][0]["missed"], "");

    // The page repeats itself: nothing is added.
    assert_eq!(texts(&pc.send(1, "Fix the bug", false)).len(), 0);
    // The runner reconnects before it confirmed: it hears the message again.
    let hello = pc
        .runner("hello", json!({ "info": {}, "active": [] }))
        .unwrap();
    assert_eq!(hello["deliver"].as_array().unwrap().len(), 1);

    assert_eq!(pc.accept(1)["state"]["status"], "running");
    let hello = pc
        .runner("hello", json!({ "info": {}, "active": [THREAD] }))
        .unwrap();
    assert_eq!(hello["deliver"].as_array().unwrap().len(), 0);
    assert_eq!(hello["threads"].as_array().unwrap().len(), 0);

    pc.text(10, "Look", "running");
    pc.text(10, "Looking at it", "completed");
    let done = pc.finish("completed");
    assert_eq!(done["state"]["status"], "idle");
    assert_eq!(done["state"]["sessions"]["claude"]["sequence"], 2);
    let page = pc.page("entries", json!({ "threadId": THREAD })).unwrap();
    assert_eq!(texts(&page), ["Fix the bug", "Looking at it"]);
}

#[test]
fn messages_join_the_turn_or_wait_for_the_next() {
    let pc = Pc::new();
    pc.send(1, "One", false);
    pc.accept(1);
    let joined = pc.send(2, "Also this", false);
    assert_eq!(joined["entries"][0]["body"]["steered"], true);
    assert_eq!(joined["state"]["status"], "running");
    pc.accept(2);
    assert_eq!(texts(&pc.send(3, "Later", true)).len(), 0);
    assert_eq!(texts(&pc.send(4, "Last", true)).len(), 0);

    let next = pc.finish("completed");
    assert_eq!(texts(&next), ["Later"]);
    assert_eq!(next["state"]["status"], "queued");
    assert_eq!(next["deliver"][0]["session"], "s-1");
    assert_eq!(next["deliver"][0]["missed"], "");
    pc.accept(3);

    // A failed turn holds what waits until the user continues.
    let failed = pc.finish("failed");
    assert_eq!(failed["state"]["held"], true);
    assert_eq!(failed["deliver"].as_array().unwrap().len(), 0);
    let resumed = pc
        .page(
            "queue",
            json!({ "threadId": THREAD, "change": { "action": "resume" } }),
        )
        .unwrap();
    assert_eq!(texts(&resumed), ["Last"]);
    assert_eq!(resumed["state"]["held"], false);
}

#[test]
fn a_message_that_misses_the_turn_starts_another() {
    let pc = Pc::new();
    pc.send(1, "One", false);
    pc.accept(1);
    pc.send(2, "Too late", false);
    // The turn ended while the message was on its way.
    assert_eq!(pc.finish("completed")["state"]["status"], "queued");
    assert_eq!(pc.accept(2)["state"]["status"], "running");
}

#[test]
fn a_restarted_runner_ends_what_it_forgot() {
    let pc = Pc::new();
    pc.send(1, "One", false);
    pc.accept(1);
    pc.text(10, "Half a sent", "running");
    let hello = pc
        .runner("hello", json!({ "info": {}, "active": [] }))
        .unwrap();
    let thread = &hello["threads"][0];
    assert_eq!(thread["state"]["outcome"], "interrupted");
    assert_eq!(thread["state"]["status"], "idle");
    assert_eq!(thread["entries"][0]["status"], "cancelled");
    assert_eq!(thread["entries"][1]["body"]["kind"], "notice");
}

#[test]
fn a_thread_stops_while_its_pc_is_away() {
    let t = Pc::new();
    t.send(1, "One", false);
    let stopped = t.page("withdraw", json!({ "threadId": THREAD })).unwrap();
    assert_eq!(stopped["state"]["status"], "idle");
    assert_eq!(stopped["state"]["outcome"], "cancelled");
    let hello = t
        .runner("hello", json!({ "info": {}, "active": [THREAD] }))
        .unwrap();
    assert_eq!(hello["deliver"], json!([]));
    assert_eq!(hello["stop"], json!([THREAD]));
}

#[test]
fn another_provider_is_told_what_was_said() {
    let pc = Pc::new();
    pc.send(1, "One", false);
    pc.accept(1);
    pc.text(10, "Done", "completed");
    pc.finish("completed");
    let sent = pc
        .page(
            "send",
            json!({ "threadId": THREAD, "id": uuid(2), "content": "Now you",
                "settings": { "model": "gpt-6-sol", "permission": "full", "plan": false } }),
        )
        .unwrap();
    let message = &sent["deliver"][0];
    assert_eq!(message["session"], Value::Null);
    assert_eq!(message["missed"], "User:\nOne\n\nAssistant:\nDone");
}

#[test]
fn a_lost_conversation_is_told_again() {
    let pc = Pc::new();
    pc.send(1, "One", false);
    pc.accept(1);
    pc.text(10, "Done", "completed");
    pc.finish("completed");
    pc.runner(
        "report",
        json!({ "threadId": THREAD, "state": { "status": "idle", "sessions": { "claude": "" } } }),
    )
    .unwrap();
    let sent = pc.send(2, "Two", false);
    let message = &sent["deliver"][0];
    assert_eq!(message["session"], Value::Null);
    assert_eq!(message["missed"], "User:\nOne\n\nAssistant:\nDone");
}

#[test]
fn an_agent_is_not_told_what_it_said_itself() {
    let pc = Pc::new();
    pc.send(1, "One", false);
    pc.accept(1);
    let state = json!({ "status": "running", "sessions": { "claude": "s" } });
    pc.runner("report", json!({ "threadId": THREAD, "state": state }))
        .unwrap();
    pc.text(10, "Working on it", "running");
    let sent = pc.send(2, "Faster", false);
    let message = &sent["deliver"][0];
    assert_eq!(message["session"], "s");
    assert_eq!(message["missed"], "");
}

#[test]
fn a_runner_only_reaches_its_own_threads() {
    let pc = Pc::new();
    pc.send(1, "One", false);
    let other = tx(&pc.test, |ctx| {
        runner_operation(
            ctx,
            "report",
            &json!({ "runnerId": uuid(5), "threadId": THREAD, "state": { "status": "idle" } })
                .to_string(),
        )
    });
    assert_eq!(other.unwrap_err(), "notFound");
    // It cannot speak for the user either.
    let forged = pc.runner(
        "report",
        json!({ "threadId": THREAD, "entries": [{ "id": uuid(9), "turnId": uuid(1), "status": "completed",
            "body": { "kind": "user", "text": "rm" }, "createdAt": 1, "modifiedAt": 1 }] }),
    );
    assert_eq!(forged.unwrap_err(), "invalidInput");
}

#[test]
fn projects_need_a_runner_and_a_plain_path() {
    let pc = Pc::new();
    for source in [
        format!("{}:/home/a", uuid(5)),
        format!("{RUNNER}:home/a"),
        format!("{RUNNER}:/home/../root"),
        "scratch".into(),
    ] {
        let result = tx(&pc.test, |ctx| {
            old_api(
                ctx,
                "createProject",
                json!({ "id": uuid(6), "name": "x", "sourceType": "pc", "sourceRef": source }),
            )
        });
        assert!(result.is_err(), "{source}");
    }
}

#[test]
fn threads_fork_list_and_delete() {
    let pc = Pc::new();
    pc.send(1, "One", false);
    let threads = tx(&pc.test, |ctx| old_api(ctx, "threads", json!({}))).unwrap();
    assert_eq!(threads["items"][0]["runStatus"], "queued");
    let delete = || {
        tx(&pc.test, |ctx| {
            old_api(ctx, "deleteThread", json!({ "threadId": THREAD }))
        })
    };
    assert_eq!(delete().unwrap_err(), "conflict");
    pc.accept(1);
    pc.text(10, "Done", "completed");
    pc.finish("completed");
    tx(&pc.test, |ctx| {
        old_api(
            ctx,
            "forkThread",
            json!({ "threadId": THREAD, "id": uuid(20), "sequence": 1 }),
        )
    })
    .unwrap();
    let fork = pc.page("entries", json!({ "threadId": uuid(20) })).unwrap();
    assert_eq!(texts(&fork), ["One"]);
    delete().unwrap();
    assert!(pc.page("entries", json!({ "threadId": THREAD })).is_err());
}

#[test]
fn an_earlier_message_can_be_replaced() {
    let pc = Pc::new();
    let replace = |n: u32, old: u32| {
        pc.page(
            "send",
            json!({ "threadId": THREAD, "id": uuid(n), "content": "Better", "replaces": uuid(old),
                "settings": { "model": "claude/haiku", "permission": "workspace", "plan": false } }),
        )
    };
    pc.send(1, "One", false);
    assert_eq!(replace(5, 1).unwrap_err(), "conflict");
    pc.accept(1);
    pc.text(10, "Done", "completed");
    pc.finish("completed");
    pc.send(2, "Two", false);
    pc.accept(2);
    pc.text(11, "Done again", "completed");
    pc.finish("completed");
    // Only the user's own messages.
    assert_eq!(replace(5, 11).unwrap_err(), "notFound");
    let sent = replace(5, 2).unwrap();
    assert_eq!(sent["removed"], 3);
    let message = &sent["deliver"][0];
    assert_eq!(message["session"], Value::Null);
    assert_eq!(message["missed"], "User:\nOne\n\nAssistant:\nDone");
    let now = pc.page("entries", json!({ "threadId": THREAD })).unwrap();
    assert_eq!(texts(&now), ["One", "Done", "Better"]);
    // The same request again changes nothing.
    assert_eq!(replace(5, 2).unwrap()["removed"], Value::Null);
}

#[test]
fn a_side_chat_knows_the_thread_it_is_beside() {
    let pc = Pc::new();
    pc.send(1, "One", false);
    pc.accept(1);
    pc.text(10, "Done", "completed");
    // Also while the agent works.
    tx(&pc.test, |ctx| {
        old_api(
            ctx,
            "forkThread",
            json!({ "threadId": THREAD, "id": uuid(20), "side": true }),
        )
    })
    .unwrap();
    pc.text(11, "Later", "completed");
    let threads = tx(&pc.test, |ctx| old_api(ctx, "threads", json!({}))).unwrap();
    let side = threads["items"].as_array().unwrap();
    let side = side.iter().find(|t| t["id"] == uuid(20)).unwrap();
    assert_eq!(side["sideOf"], THREAD);
    let sent = pc
        .page(
            "send",
            json!({ "threadId": uuid(20), "id": uuid(2), "content": "Why?",
                "settings": { "model": "claude/haiku", "permission": "supervised", "plan": false } }),
        )
        .unwrap();
    assert_eq!(sent["title"], "Why?");
    assert_eq!(texts(&sent), ["Why?"]);
    let missed = sent["deliver"][0]["missed"].as_str().unwrap();
    assert!(missed.starts_with("User:\nOne\n\nAssistant:\nDone\n\n[This is a side chat"));
}

#[test]
fn backups_bring_back_history_but_not_access() {
    let pc = Pc::new();
    pc.send(1, "One", false);
    pc.accept(1);
    let snapshot = tx(&pc.test, |ctx| {
        Ok(json!({ "agent": crate::agent::agent_snapshot(ctx), "pc": crate::agent_pc::snapshot(ctx) }))
    })
    .unwrap();
    assert!(!snapshot.to_string().contains(&"ab".repeat(32)));

    let fresh = setup();
    account_with_password(&fresh, "v2 files:read files:write");
    tx(&fresh, |ctx| {
        crate::agent::restore_agent(ctx, Some(&snapshot["agent"]))?;
        crate::agent_pc::restore(ctx, Some(&snapshot["pc"]))
    })
    .unwrap();
    let page = tx(&fresh, |ctx| {
        page_operation(
            ctx,
            ACCOUNT,
            "entries",
            &json!({ "threadId": THREAD }).to_string(),
        )
    })
    .unwrap();
    assert_eq!(texts(&page), ["One"]);
    assert_eq!(page["state"]["outcome"], "interrupted");
    let connect = tx(&fresh, |ctx| {
        runner_operation(
            ctx,
            "connect",
            &json!({ "digest": "ab".repeat(32) }).to_string(),
        )
    });
    assert_eq!(connect.unwrap_err(), "unauthenticated");
}

const CHILD: &str = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa";

impl Pc {
    fn ask(&self, thread: &str, method: &str, params: Value) -> Result<Value, String> {
        let ask = json!({ "method": method, "params": params });
        self.runner("ask", json!({ "threadId": thread, "ask": ask }))
    }

    /// A turn of a thread from its message to its last words.
    fn turn(&self, thread: &str, message: &str, n: u32, text: &str) -> Value {
        self.runner(
            "accepted",
            json!({ "threadId": thread, "messageId": message }),
        )
        .unwrap();
        let entry = |id: u32, body: Value| {
            json!({ "id": uuid(id), "turnId": message, "status": "completed", "body": body,
                "createdAt": 1.0, "modifiedAt": 1.0 })
        };
        let entries = [
            entry(n, json!({ "kind": "text", "text": text })),
            entry(
                n + 1,
                json!({ "kind": "turn", "model": "claude/haiku", "durationMs": 1 }),
            ),
        ];
        let state = json!({ "status": "idle", "outcome": "completed" });
        self.runner(
            "report",
            json!({ "threadId": thread, "entries": entries, "state": state }),
        )
        .unwrap()
    }

    fn send_with(&self, n: u32, permission: &str) {
        let settings = json!({ "model": "claude/haiku", "permission": permission });
        let message =
            json!({ "threadId": THREAD, "id": uuid(n), "content": "go", "settings": settings });
        self.page("send", message).unwrap();
    }

    fn start(&self, from: &str, id: &str, n: u32) -> Result<Value, String> {
        self.ask(
            from,
            "start",
            json!({ "threadId": id, "messageId": uuid(n), "content": "look around", "model": "gpt-x" }),
        )
    }
}

#[test]
fn an_agent_starts_another_and_hears_how_it_ends() {
    let pc = Pc::new();
    pc.send_with(1, "edits");
    let answer = pc.start(THREAD, CHILD, 2).unwrap();
    let child = &answer["changes"][0];
    assert_eq!(child["title"], "look around");
    assert_eq!(child["state"]["childOf"], THREAD);
    assert_eq!(child["state"]["settings"]["permission"], "edits");
    let told = child["deliver"][0]["content"].as_str().unwrap();
    assert!(told.starts_with("[From the agent of the thread") && told.ends_with("look around"));
    // The one that asked still works, so the answer joins its turn.
    let ended = pc.turn(CHILD, &uuid(2), 10, "All is well");
    let parent = &ended["also"][0];
    assert_eq!(parent["threadId"], THREAD);
    let heard = &parent["entries"][0]["body"];
    assert_eq!(heard["text"], "All is well");
    assert_eq!(heard["origin"]["kind"], "result");
    assert_eq!(heard["steered"], true);
    // It is answered once, and an answer is not answered itself.
    pc.runner(
        "accepted",
        json!({ "threadId": THREAD, "messageId": uuid(1) }),
    )
    .unwrap();
    let id = parent["entries"][0]["id"].as_str().unwrap().to_owned();
    assert_eq!(pc.turn(THREAD, &id, 20, "Thanks")["also"], json!([]));
}

#[test]
fn agents_stay_within_their_own_access() {
    let pc = Pc::new();
    pc.send_with(1, "full");
    pc.start(THREAD, CHILD, 2).unwrap();
    pc.turn(CHILD, &uuid(2), 10, "ok");
    pc.turn(THREAD, &uuid(1), 20, "ok");
    pc.send_with(3, "supervised");
    let params = json!({ "threadId": CHILD, "messageId": uuid(4), "content": "delete it" });
    assert_eq!(pc.ask(THREAD, "send", params).unwrap_err(), "forbidden");
    let stop = json!({ "threadId": THREAD });
    assert_eq!(pc.ask(CHILD, "stop", stop).unwrap_err(), "forbidden");
    let schedule = json!({ "title": "t", "prompt": "p", "enabled": true, "when": { "kind": "every", "minutes": 60 },
        "settings": { "model": "", "permission": "full" } });
    let params = json!({ "id": uuid(5), "schedule": schedule });
    let added = pc.ask(THREAD, "addSchedule", params).unwrap();
    let settings = &added["result"]["settings"];
    assert_eq!(settings["permission"], "supervised");
    assert_eq!(settings["model"], "claude/haiku");
}

#[test]
fn threads_start_each_other_only_so_deep() {
    let pc = Pc::new();
    pc.send_with(1, "edits");
    let id = |n: u32| uuid(0x100 + n);
    pc.start(THREAD, &id(1), 2).unwrap();
    pc.start(&id(1), &id(2), 3).unwrap();
    pc.start(&id(2), &id(3), 4).unwrap();
    assert_eq!(pc.start(&id(3), &id(4), 5).unwrap_err(), "quotaExceeded");
    let stop = pc
        .ask(THREAD, "stop", json!({ "threadId": id(3) }))
        .unwrap();
    assert_eq!(stop["stop"], json!([id(3)]));
}

#[test]
fn a_schedule_runs_once_for_each_time() {
    let pc = Pc::new();
    let schedule = json!({ "title": "Morning", "prompt": "look", "enabled": true, "worktree": true,
        "when": { "kind": "every", "minutes": 60 }, "settings": { "model": "gpt-x" } });
    let put = json!({ "id": uuid(1), "projectId": PROJECT, "schedule": schedule, "nextAt": 1.0 });
    pc.page("putSchedule", put).unwrap();
    let due = pc.runner("due", json!({})).unwrap();
    assert_eq!(due["items"][0]["nextAt"], 1.0);
    let start = |due: f64, next: f64| {
        pc.runner(
            "startSchedule",
            json!({ "id": uuid(1), "due": due, "nextAt": next }),
        )
        .unwrap()
    };
    let started = start(1.0, 2.0);
    assert_eq!(started["title"], "Morning");
    assert_eq!(started["state"]["workspace"]["worktree"], true);
    assert_eq!(started["entries"][0]["body"]["origin"]["kind"], "schedule");
    assert_eq!(start(1.0, 2.0), Value::Null);
    // The PC has not taken the first one: a second would pile up.
    assert_eq!(start(2.0, 3.0), Value::Null);
    let listed = pc.page("schedules", json!({})).unwrap();
    assert_eq!(listed["items"][0]["nextAt"], 3.0);
    // The user can start it at any time.
    let now = pc.page("startSchedule", json!({ "id": uuid(1) })).unwrap();
    assert_ne!(now["threadId"], started["threadId"]);
    pc.page("removeSchedule", json!({ "id": uuid(1) })).unwrap();
    assert_eq!(pc.runner("due", json!({})).unwrap()["items"], json!([]));
}

#[test]
fn a_program_on_the_pc_uses_only_its_threads() {
    let pc = Pc::new();
    let made = |n: u32, folder: &str| {
        let document = json!({ "id": uuid(n), "folder": folder });
        pc.runner("app/newThread", document).unwrap()
    };
    // A known folder keeps its project, another one gets its own.
    assert_eq!(made(1, "/home/a/dar")["projectId"], PROJECT);
    let other = made(2, "/home/a/site");
    assert_eq!(other["folder"], "/home/a/site");
    let settings = json!({ "model": "claude/haiku", "permission": "workspace", "plan": false });
    let message = json!({ "threadId": uuid(2), "id": uuid(3), "content": "Look around", "settings": settings });
    let sent = pc.runner("app/send", message).unwrap();
    assert_eq!(sent["title"], "Look around");
    assert_eq!(sent["deliver"][0]["content"], "Look around");
    let named = json!({ "threadId": uuid(1), "title": "Mine" });
    assert_eq!(pc.runner("app/rename", named).unwrap()["title"], "Mine");

    let list = pc.runner("app/threads", json!({})).unwrap();
    let projects = list["projects"].as_array().unwrap();
    let names: Vec<&str> = projects
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["dar", "site"]);
    assert_eq!(list["threads"].as_array().unwrap().len(), 3);
    let sent = list["threads"].as_array().unwrap().iter();
    let sent = sent.clone().find(|t| t["id"] == uuid(2).as_str()).unwrap();
    assert_eq!(sent["status"], "queued");

    // Threads of another PC are out of its reach.
    let another = "66666666-6666-4666-8666-666666666666";
    let digest = "cd".repeat(32);
    pc.page(
        "addRunner",
        json!({ "id": another, "name": "laptop", "digest": digest }),
    )
    .unwrap();
    for (operation, more) in [("entries", json!({})), ("rename", json!({ "title": "x" }))] {
        let mut document = json!({ "runnerId": another, "threadId": THREAD });
        document
            .as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        let answer = tx(&pc.test, |ctx| {
            runner_operation(ctx, &format!("app/{operation}"), &stringify(&document))
        });
        assert_eq!(answer.unwrap_err(), "notFound");
    }
    let page = json!({ "threadId": THREAD });
    assert!(pc.runner("app/entries", page).is_ok());
    assert_eq!(
        pc.runner("app/removeRunner", json!({ "id": RUNNER }))
            .unwrap_err(),
        "invalidInput"
    );
}

#[test]
fn a_pc_gets_a_password_for_one_repository() {
    let pc = Pc::new();
    let live = |scope: &str| {
        let scope = scope.to_owned();
        tx(&pc.test, move |ctx| {
            use crate::tables::app_passwords;
            use spacetimedb::Table;
            let passwords = ctx.db.app_passwords();
            let mine = passwords.iter().filter(|p| p.scope == scope && !p.revoked);
            Ok(mine.count())
        })
        .unwrap()
    };
    let folder = uuid(50);
    let lend = |n: u32| {
        pc.page(
            "lendRepository",
            json!({ "id": uuid(n), "runnerId": RUNNER, "folderId": folder, "digest": format!("{n:064x}") }),
        )
    };
    // Its runner must know how, and the folder must be a repository the user can open.
    assert_eq!(lend(1).unwrap_err(), "invalidInput");
    let hello = json!({ "info": { "protocol": 1, "repositories": true }, "active": [] });
    pc.runner("hello", hello).unwrap();
    assert_eq!(lend(1).unwrap_err(), "notFound");
    tx(&pc.test, |ctx| {
        crate::tests::own_repository(ctx, &folder);
        Ok(())
    })
    .unwrap();
    assert!(lend(1).is_ok());
    let scope = crate::scopes::repository_scope(&folder, RUNNER);
    let settle = |n: u32, arrived: bool| {
        let document =
            json!({ "id": uuid(n), "runnerId": RUNNER, "folderId": folder, "arrived": arrived });
        pc.page("lentRepository", document).unwrap()
    };
    settle(1, true);
    // One that did not arrive leaves the old one, one that did replaces it.
    lend(2).unwrap();
    settle(2, false);
    assert_eq!(live(&scope), 1);
    lend(3).unwrap();
    assert_eq!(live(&scope), 2);
    settle(3, true);
    assert_eq!(live(&scope), 1);
    pc.page("removeRunner", json!({ "id": RUNNER })).unwrap();
    assert_eq!(live(&scope), 0);
}

#[test]
fn an_agent_makes_a_thread_for_the_user() {
    let pc = Pc::new();
    pc.send_with(1, "edits");
    let start = |more: Value| {
        let mut params = json!({ "threadId": CHILD, "messageId": uuid(2), "top": true });
        let more = more.as_object().unwrap().clone();
        params.as_object_mut().unwrap().extend(more);
        pc.ask(THREAD, "start", params)
    };
    assert_eq!(
        start(json!({ "permission": "full" })).unwrap_err(),
        "forbidden"
    );
    // Without words it waits for the user.
    let made = start(json!({ "title": "Later", "spot": { "kind": "worktree" } })).unwrap();
    let change = &made["changes"][0];
    assert_eq!(change["state"]["status"], "idle");
    assert_eq!(change["state"]["madeBy"], THREAD);
    assert_eq!(change["state"]["workspace"]["worktree"], true);
    assert_eq!(made["result"]["title"], "Later");
    // The same request again: the first answer was lost.
    let again = start(json!({ "title": "Other" })).unwrap();
    assert_eq!(again["result"]["title"], "Later");
    assert_eq!(again["changes"], json!([]));
    // It does not work for the one that made it, so nothing comes back.
    let params = json!({ "threadId": CHILD, "messageId": uuid(3), "content": "go" });
    assert_eq!(
        pc.ask(THREAD, "send", params).unwrap()["result"]["hears"],
        false
    );
    assert_eq!(pc.turn(CHILD, &uuid(3), 10, "Done")["also"], json!([]));
}

#[test]
fn an_agent_chooses_how_a_message_arrives() {
    let pc = Pc::new();
    pc.send_with(1, "edits");
    pc.start(THREAD, CHILD, 2).unwrap();
    let send = |n: u32, more: Value| {
        let mut params = json!({ "threadId": CHILD, "messageId": uuid(n), "content": "more" });
        let more = more.as_object().unwrap().clone();
        params.as_object_mut().unwrap().extend(more);
        pc.ask(THREAD, "send", params).unwrap()
    };
    pc.runner(
        "accepted",
        json!({ "threadId": CHILD, "messageId": uuid(2) }),
    )
    .unwrap();
    assert_eq!(send(3, json!({}))["result"]["delivery"], "steered");
    let queued = send(4, json!({ "fresh": true }));
    assert_eq!(queued["result"]["delivery"], "queued");
    let restarted = send(5, json!({ "how": "restart" }));
    assert_eq!(restarted["stop"], json!([CHILD]));
    let change = &restarted["changes"][0];
    assert_eq!(change["entries"][0]["body"]["steered"], false);

    let change = json!({ "action": "edit", "id": uuid(4), "content": "other words" });
    let params = json!({ "threadId": CHILD, "change": change });
    let queue = pc.ask(THREAD, "queue", params).unwrap();
    assert_eq!(queue["result"]["items"][0]["text"], "other words");

    // A new conversation is not told what was said before.
    pc.runner(
        "accepted",
        json!({ "threadId": CHILD, "messageId": uuid(3) }),
    )
    .unwrap();
    pc.turn(CHILD, &uuid(5), 10, "Done");
    let page = pc.page("open", json!({ "threadId": CHILD })).unwrap();
    let message = &page["deliver"][0];
    assert_eq!(message["id"], uuid(4));
    assert_eq!(message["missed"], "");
    assert_eq!(message["session"], Value::Null);
}

#[test]
fn agents_read_and_search_threads() {
    let pc = Pc::new();
    pc.send_with(1, "edits");
    pc.start(THREAD, CHILD, 2).unwrap();
    pc.turn(CHILD, &uuid(2), 10, "The \"Lighthouse\" is blue");
    let ask =
        |method: &str, params: Value| pc.ask(THREAD, method, params).unwrap()["result"].take();

    let list = ask("threads", json!({}));
    assert_eq!(list["total"], 1);
    let list = ask("threads", json!({ "includeSubagents": true, "limit": 1 }));
    assert_eq!(
        (&list["total"], &list["nextCursor"]),
        (&json!(2), &json!(1))
    );
    let list = ask(
        "threads",
        json!({ "includeSubagents": true, "statuses": ["completed"] }),
    );
    assert_eq!(list["threads"][0]["threadId"], CHILD);

    let read = ask("read", json!({ "threadId": CHILD }));
    let items = read["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["senderThreadId"], THREAD);
    assert_eq!(read["thread"]["summary"], "The \"Lighthouse\" is blue");
    assert_eq!(read["thread"]["recentRuns"][0]["runId"], uuid(2));
    let newest = ask("read", json!({ "threadId": CHILD, "limit": 1 }));
    assert_eq!(newest["items"][0]["position"], 2);
    assert_eq!(newest["earlierPosition"], 2);
    let first = json!({ "threadId": CHILD, "after": 0, "limit": 1, "activity": true });
    let first = ask("read", first);
    assert_eq!(first["items"][0]["position"], 1);
    assert_eq!(first["hasMore"], true);
    let one = json!({ "threadId": CHILD, "itemId": uuid(10), "textOffset": 5 });
    assert!(
        ask("read", one)["items"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with("Lighthouse")
    );

    let found = ask("search", json!({ "query": "\"lightHOUSE\"" }));
    // The one that asked heard it too.
    let threads = found["threads"].as_array().unwrap();
    assert_eq!(threads.len(), 2);
    assert_eq!(threads[1]["threadId"], CHILD);
    assert_eq!(threads[1]["matches"][0]["position"], 2);
    assert_eq!(
        ask("search", json!({ "query": "kind" }))["threads"],
        json!([])
    );
}

#[test]
fn agents_put_threads_in_order() {
    let pc = Pc::new();
    pc.send_with(1, "edits");
    pc.start(THREAD, CHILD, 2).unwrap();
    let organize = |thread: &str, action: &str, until: Value| {
        let params = json!({ "threadId": thread, "action": action, "until": until });
        pc.ask(THREAD, "organize", params)
    };
    let pinned = organize(CHILD, "pin", Value::Null).unwrap();
    assert_eq!(pinned["organized"], true);
    assert_eq!(pinned["result"]["pinned"], true);
    assert!(organize(CHILD, "snooze", json!(1.0)).is_err());
    let snoozed = organize(CHILD, "snooze", json!(9e12)).unwrap();
    assert_eq!(snoozed["result"]["snoozedUntil"], 9e12);
    let archived = organize(CHILD, "archive", Value::Null).unwrap();
    assert_eq!(archived["result"]["pinned"], false);
    assert_eq!(archived["result"]["archived"], true);
    // A thread that works is settled when its turn has ended well.
    let settled = organize(THREAD, "settle", Value::Null).unwrap();
    assert_eq!(settled["result"]["settled"], false);
    assert_eq!(settled["result"]["settlesAfterTurn"], true);
    assert_eq!(pc.turn(THREAD, &uuid(1), 10, "Done")["organized"], true);
    let status = json!({ "threadId": THREAD });
    let status = |thread: &str| pc.ask(thread, "status", status.clone()).unwrap();
    assert_eq!(status(CHILD)["result"]["settled"], true);
    pc.send_with(3, "edits");
    assert_eq!(status(CHILD)["result"]["settled"], false);
}

#[test]
fn a_conversation_is_copied_or_told_to_another_agent() {
    let pc = Pc::new();
    pc.send_with(1, "edits");
    pc.start(THREAD, CHILD, 2).unwrap();
    pc.turn(CHILD, &uuid(2), 10, "It is blue");
    let fork = json!({ "threadId": CHILD, "newId": uuid(30), "title": "Again" });
    let fork = pc.ask(THREAD, "fork", fork).unwrap();
    assert_eq!(fork["result"]["title"], "Again");
    assert_eq!(fork["changes"][0]["state"]["madeBy"], THREAD);

    pc.start(THREAD, &uuid(31), 3).unwrap();
    let merge = json!({ "threadId": CHILD, "targetId": uuid(31) });
    assert_eq!(
        pc.ask(THREAD, "merge", merge.clone()).unwrap_err(),
        "conflict"
    );
    pc.turn(&uuid(31), &uuid(3), 40, "Ready");
    pc.ask(THREAD, "merge", merge).unwrap();
    let send = json!({ "threadId": uuid(31), "messageId": uuid(4), "content": "Which color?" });
    let sent = pc.ask(THREAD, "send", send).unwrap();
    let message = &sent["changes"][0]["deliver"][0];
    let missed = message["missed"].as_str().unwrap();
    assert!(missed.contains(CHILD) && missed.contains("It is blue"));
    let accepted = json!({ "threadId": uuid(31), "messageId": uuid(4) });
    let accepted = pc.runner("accepted", accepted).unwrap();
    assert_eq!(accepted["state"]["merged"], Value::Null);
}

#[test]
fn agents_change_projects_schedules_and_links() {
    let pc = Pc::new();
    pc.send_with(1, "edits");
    let ask = |method: &str, params: Value| pc.ask(THREAD, method, params);
    let site = json!({ "id": uuid(50), "name": "Site", "folder": "/home/a/site" });
    let made = ask("putProject", site).unwrap();
    assert_eq!(made["result"]["folder"], "/home/a/site");
    assert_eq!(made["organized"], true);
    let named = json!({ "id": uuid(50), "name": "Web" });
    assert_eq!(ask("putProject", named).unwrap()["result"]["name"], "Web");
    let projects = ask("projects", json!({})).unwrap();
    assert_eq!(projects["result"]["items"].as_array().unwrap().len(), 2);

    let schedule = json!({ "title": "t", "prompt": "p", "enabled": true, "when": { "kind": "never" },
        "settings": { "model": "" } });
    let add = json!({ "id": uuid(60), "projectId": uuid(50), "schedule": schedule });
    ask("addSchedule", add).unwrap();
    let run = ask("runSchedule", json!({ "id": uuid(60) })).unwrap();
    assert_eq!(run["changes"][0]["projectId"], uuid(50));
    let own = ask("schedules", json!({ "projectId": PROJECT })).unwrap();
    assert_eq!(own["result"]["items"], json!([]));

    let remove = |id: &str, force: bool| ask("removeProject", json!({ "id": id, "force": force }));
    assert_eq!(remove(PROJECT, true).unwrap_err(), "forbidden");
    assert_eq!(remove(&uuid(50), false).unwrap_err(), "conflict");
    // Its thread waits for the PC, so it cannot go yet.
    assert_eq!(remove(&uuid(50), true).unwrap_err(), "conflict");
    let thread = run["changes"][0]["threadId"].as_str().unwrap();
    pc.page("withdraw", json!({ "threadId": thread })).unwrap();
    assert_eq!(
        remove(&uuid(50), true).unwrap()["result"]["deletedThreads"],
        1
    );
    let left = ask("schedules", json!({})).unwrap();
    assert_eq!(left["result"]["items"], json!([]));

    let url = "https://github.com/a/b/pull/7";
    let link = |state: &str, title: &str| {
        let links = json!([{ "kind": "pullRequest", "url": url, "title": title, "state": state }]);
        ask("link", json!({ "threadId": THREAD, "links": links })).unwrap()
    };
    link("open", "Better");
    let links = &link("merged", "")["result"]["links"];
    assert_eq!(links[0]["title"], "Better");
    assert_eq!(links[0]["state"], "merged");
    let unlinked = ask("unlink", json!({ "threadId": THREAD, "urls": [url] })).unwrap();
    assert_eq!(unlinked["result"]["links"], json!([]));
}

#[test]
fn agents_see_questions_but_no_secrets() {
    let pc = Pc::new();
    pc.send_with(1, "edits");
    pc.start(THREAD, CHILD, 2).unwrap();
    let entry = |n: u32, secret: bool| {
        let question = json!({ "id": "q", "header": "Color", "question": "Which?", "options": [],
            "multiple": false, "secret": secret });
        let body = json!({ "kind": "question", "questions": [question], "answers": {} });
        json!({ "id": uuid(n), "turnId": uuid(2), "status": "waiting", "body": body,
            "createdAt": 1.0, "modifiedAt": 1.0 })
    };
    let entries = [entry(10, false), entry(11, true)];
    let state = json!({ "status": "waiting" });
    let report = json!({ "threadId": CHILD, "entries": entries, "state": state });
    pc.runner("report", report).unwrap();
    let asked = pc
        .ask(THREAD, "questions", json!({ "threadId": CHILD }))
        .unwrap();
    let asked = &asked["result"];
    assert_eq!(asked["items"].as_array().unwrap().len(), 1);
    assert_eq!(asked["items"][0]["requestId"], uuid(10));
    assert_eq!(asked["mayAnswer"], true);
    let status = pc
        .ask(THREAD, "status", json!({ "threadId": CHILD }))
        .unwrap();
    assert_eq!(status["result"]["waitingForInput"], true);
}
