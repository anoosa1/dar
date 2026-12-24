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
