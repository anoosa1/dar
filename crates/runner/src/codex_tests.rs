use super::*;

fn settings(permission: Permission) -> Settings {
    Settings {
        model: "gpt-x".into(),
        effort: Some("high".into()),
        permission,
        plan: false,
    }
}

fn say(id: &str, permission: Permission) -> Say {
    Say {
        id: id.into(),
        text: "hi".into(),
        images: Vec::new(),
        settings: settings(permission),
    }
}

fn note(method: &str, mut params: Value) -> Value {
    params["threadId"] = json!("th");
    json!({ "method": method, "params": params })
}

fn feed(codex: &mut Codex, lines: &[Value]) -> Out {
    let mut out = Out::default();
    for line in lines {
        codex.line(line.clone(), &mut out);
    }
    out
}

/// Opens a conversation with a first message under way.
fn running(permission: Permission) -> Codex {
    let mut codex = Codex::new(Path::new("/work"), &settings(permission), None, &[]);
    let mut out = Out::default();
    codex.start(&mut out);
    codex.say(say("m1", permission), &mut out);
    assert_eq!(out.lines.len(), 1, "only the handshake at first");
    let out = feed(&mut codex, &[json!({ "id": 1, "result": {} })]);
    assert_eq!(out.lines[0]["method"], "initialized");
    assert_eq!(out.lines[1]["method"], "thread/start");
    let out = feed(
        &mut codex,
        &[json!({ "id": 2, "result": { "thread": { "id": "th" } } })],
    );
    assert_eq!(out.lines[0]["method"], "turn/start");
    assert_eq!(out.lines[0]["params"]["effort"], "high");
    assert_eq!(out.events[0], Event::Session(Some("th".into())));
    let out = feed(
        &mut codex,
        &[json!({ "id": 3, "result": { "turn": { "id": "tu" } } })],
    );
    assert_eq!(
        out.events[0],
        Event::Began {
            message: Some("m1".into())
        }
    );
    codex
}

fn entry(event: &Event) -> (&str, EntryStatus, &Body) {
    match event {
        Event::Entry {
            id, status, body, ..
        } => (id, *status, body),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_turn_from_start_to_end() {
    let mut codex = running(Permission::Workspace);
    let command = json!({ "type": "commandExecution", "id": "c", "command": "/bin/bash -lc 'ls -a'",
        "status": "inProgress", "commandActions": [], "cwd": "/work" });
    let mut done = command.clone();
    done["status"] = json!("completed");
    done["aggregatedOutput"] = json!("a\nb\n");
    done["exitCode"] = json!(0);
    let out = feed(
        &mut codex,
        &[
            note("item/started", json!({ "item": command })),
            note(
                "item/commandExecution/outputDelta",
                json!({ "itemId": "c", "delta": "a\n" }),
            ),
            note("item/completed", json!({ "item": done })),
            note(
                "item/started",
                json!({ "item": { "type": "agentMessage", "id": "a", "text": "" } }),
            ),
            note(
                "item/agentMessage/delta",
                json!({ "itemId": "a", "delta": "Do" }),
            ),
            note(
                "item/agentMessage/delta",
                json!({ "itemId": "a", "delta": "ne" }),
            ),
            note(
                "item/completed",
                json!({ "item": { "type": "agentMessage", "id": "a", "text": "Done" } }),
            ),
            note(
                "thread/tokenUsage/updated",
                json!({ "tokenUsage": { "modelContextWindow": 1000,
                "last": { "totalTokens": 30, "inputTokens": 20, "cachedInputTokens": 5, "outputTokens": 10 } } }),
            ),
            note(
                "turn/completed",
                json!({ "turn": { "id": "tu", "status": "completed" } }),
            ),
        ],
    );
    let (id, status, body) = entry(&out.events[1]);
    assert_eq!(status, EntryStatus::Running);
    let Body::Command {
        command, output, ..
    } = body
    else {
        panic!()
    };
    assert_eq!((command.as_str(), output.as_str()), ("ls -a", "a\n"));
    let (same, status, _) = entry(&out.events[2]);
    assert_eq!((same, status), (id, EntryStatus::Completed));
    let (_, status, body) = entry(&out.events[5]);
    assert_eq!(
        (status, body),
        (
            EntryStatus::Completed,
            &Body::Text {
                text: "Done".into()
            }
        )
    );
    let usage = Usage {
        input: 20,
        cached: 5,
        output: 10,
    };
    assert_eq!(
        out.events.last(),
        Some(&Event::Ended {
            outcome: Outcome::Completed,
            error: String::new(),
            usage: Some(usage)
        })
    );
}

#[test]
fn a_message_joins_the_turn_or_starts_the_next() {
    let mut codex = running(Permission::Workspace);
    let mut out = Out::default();
    codex.say(say("m2", Permission::Workspace), &mut out);
    assert_eq!(out.lines[0]["method"], "turn/steer");
    assert_eq!(out.lines[0]["params"]["expectedTurnId"], "tu");
    // The turn ended before the message arrived.
    let out = feed(
        &mut codex,
        &[
            json!({ "id": 4, "error": { "message": "no active turn" } }),
            note(
                "turn/completed",
                json!({ "turn": { "status": "completed" } }),
            ),
        ],
    );
    assert_eq!(out.lines[0]["method"], "turn/start");
    let out = feed(
        &mut codex,
        &[json!({ "id": 5, "result": { "turn": { "id": "t2" } } })],
    );
    assert_eq!(
        out.events[0],
        Event::Began {
            message: Some("m2".into())
        }
    );
}

#[test]
fn modes_become_policies() {
    let start = |permission| {
        let mut codex = running(permission);
        feed(
            &mut codex,
            &[note(
                "turn/completed",
                json!({ "turn": { "status": "completed" } }),
            )],
        );
        let mut out = Out::default();
        codex.say(say("m", permission), &mut out);
        let params = &out.lines[0]["params"];
        let text = |v: &Value| v.as_str().unwrap().to_owned();
        (
            text(&params["approvalPolicy"]),
            text(&params["sandboxPolicy"]["type"]),
        )
    };
    let expect = |a: &str, b: &str| (a.to_owned(), b.to_owned());
    assert_eq!(
        start(Permission::Supervised),
        expect("untrusted", "readOnly")
    );
    assert_eq!(
        start(Permission::Edits),
        expect("untrusted", "workspaceWrite")
    );
    assert_eq!(
        start(Permission::Workspace),
        expect("on-request", "workspaceWrite")
    );
    assert_eq!(start(Permission::Full), expect("never", "dangerFullAccess"));
}

#[test]
fn approvals_reach_the_user_and_go_back() {
    let mut codex = running(Permission::Workspace);
    let mut line = note(
        "item/commandExecution/requestApproval",
        json!({ "itemId": "c", "command": "curl x", "reason": "Needs the network" }),
    );
    line["id"] = json!(70);
    let out = feed(&mut codex, &[line]);
    let (id, status, body) = entry(&out.events[0]);
    assert_eq!(status, EntryStatus::Waiting);
    assert!(matches!(body, Body::Approval { detail, .. } if detail == "curl x"));
    let reply = Reply::Decide {
        decision: Decision::Deny,
        message: "Use the cache".into(),
    };
    let mut out = Out::default();
    codex.reply(id, reply, &mut out);
    assert_eq!(
        out.lines[0],
        json!({ "id": 70, "result": { "decision": "decline" } })
    );
    assert_eq!(out.lines[1]["method"], "turn/steer");
    assert_eq!(out.lines[1]["params"]["input"][0]["text"], "Use the cache");
}

#[test]
fn edits_in_the_workspace_pass_in_the_edits_mode() {
    let request = |root: Value| {
        let mut line = note(
            "item/fileChange/requestApproval",
            json!({ "itemId": "f", "grantRoot": root }),
        );
        line["id"] = json!(8);
        line
    };
    let mut codex = running(Permission::Edits);
    let out = feed(&mut codex, &[request(Value::Null)]);
    assert_eq!(out.lines[0]["result"]["decision"], "accept");
    let out = feed(&mut codex, &[request(json!("/etc"))]);
    assert!(out.lines.is_empty());
    assert_eq!(entry(&out.events[0]).1, EntryStatus::Waiting);
    let mut codex = running(Permission::Supervised);
    assert!(feed(&mut codex, &[request(Value::Null)]).lines.is_empty());
}

#[test]
fn files_are_shown_as_diffs() {
    let mut codex = running(Permission::Workspace);
    let changes = json!([
        { "path": "/work/new.txt", "kind": { "type": "add" }, "diff": "one\ntwo\n" },
        { "path": "/work/old.txt", "kind": { "type": "update" }, "diff": "@@ -1 +1 @@\n-a\n+b\n" },
    ]);
    let item =
        json!({ "type": "fileChange", "id": "f", "status": "completed", "changes": changes });
    let out = feed(
        &mut codex,
        &[note("item/completed", json!({ "item": item }))],
    );
    let Body::Edit { files } = entry(&out.events[0]).2 else {
        panic!()
    };
    assert_eq!(
        (files[0].path.as_str(), files[0].diff.as_str()),
        ("new.txt", "@@ -0,0 +1,2 @@\n+one\n+two\n")
    );
    assert_eq!((files[1].added, files[1].removed), (1, 1));
}

#[test]
fn a_lost_conversation_and_a_used_up_plan_are_failures() {
    let mut codex = Codex::new(
        Path::new("/w"),
        &settings(Permission::Full),
        Some("old"),
        &[],
    );
    codex.start(&mut Out::default());
    let out = feed(&mut codex, &[json!({ "id": 1, "result": {} })]);
    assert_eq!(out.lines[1]["method"], "thread/resume");
    let out = feed(
        &mut codex,
        &[json!({ "id": 2, "error": { "message": "no rollout" } })],
    );
    assert_eq!(out.events[0], Event::Session(None));
    assert!(matches!(
        &out.events[2],
        Event::Ended {
            outcome: Outcome::Failed,
            ..
        }
    ));

    let mut codex = running(Permission::Workspace);
    let turn = json!({ "turn": { "status": "failed", "error": { "message": "Usage limit" } } });
    let out = feed(&mut codex, &[note("turn/completed", turn)]);
    assert!(matches!(&out.events[0], Event::Ended { error, .. } if error == "Usage limit"));
}

#[test]
fn shells_are_left_out_of_commands() {
    assert_eq!(plain_command("/bin/zsh -lc 'a b'"), "a b");
    assert_eq!(plain_command("bash -c \"echo 'x'\""), "echo 'x'");
    assert_eq!(plain_command("bash -lc 'a' && 'b'"), "'a' && 'b'");
    assert_eq!(plain_command("ls -c x"), "ls -c x");
}
