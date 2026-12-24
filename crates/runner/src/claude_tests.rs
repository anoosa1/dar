use super::*;

fn settings(permission: Permission) -> Settings {
    Settings {
        model: "claude/haiku".into(),
        permission,
        ..Settings::default()
    }
}

/// The last version of each entry, in the order they appeared.
fn feed(claude: &mut Claude, lines: &[Value]) -> (Vec<(EntryStatus, Body)>, Out) {
    let mut all = Out::default();
    for line in lines {
        claude.line(line.clone(), &mut all);
    }
    (last(&all), all)
}

fn last(out: &Out) -> Vec<(EntryStatus, Body)> {
    let mut order: Vec<String> = Vec::new();
    let mut found = HashMap::new();
    for event in &out.events {
        if let Event::Entry {
            id, status, body, ..
        } = event
        {
            if !order.contains(id) {
                order.push(id.clone());
            }
            found.insert(id.clone(), (*status, body.clone()));
        }
    }
    order.iter().map(|id| found[id].clone()).collect()
}

fn delta(kind: &str, text: &str) -> Value {
    json!({ "type": "stream_event", "parent_tool_use_id": null, "event": {
        "type": "content_block_delta", "delta": { kind: text } } })
}

fn start(block: Value) -> Value {
    json!({ "type": "stream_event", "parent_tool_use_id": null, "event": {
        "type": "content_block_start", "content_block": block } })
}

fn assistant(content: Value) -> Value {
    json!({ "type": "assistant", "parent_tool_use_id": null, "message": {
        "model": "claude-haiku-5-5", "content": [content],
        "usage": { "input_tokens": 2, "cache_read_input_tokens": 98, "output_tokens": 10 } } })
}

fn result(id: &str, content: &str, error: bool, extra: Value) -> Value {
    json!({ "type": "user", "parent_tool_use_id": null, "tool_use_result": extra, "message": {
        "content": [{ "type": "tool_result", "tool_use_id": id, "content": content, "is_error": error }] } })
}

fn end(subtype: &str) -> Value {
    json!({ "type": "result", "subtype": subtype, "is_error": subtype != "success", "result": "",
        "usage": { "input_tokens": 2, "cache_creation_input_tokens": 3, "cache_read_input_tokens": 5, "output_tokens": 7 },
        "modelUsage": { "claude-haiku-5-5": { "contextWindow": 200_000 } } })
}

fn new(permission: Permission) -> Claude {
    Claude::new(Path::new("/work"), &settings(permission))
}

#[test]
fn text_grows_and_a_command_gets_its_output() {
    let mut claude = new(Permission::Workspace);
    let (entries, out) = feed(
        &mut claude,
        &[
            json!({ "type": "command_lifecycle", "state": "started", "command_uuid": "m1" }),
            json!({ "type": "system", "subtype": "init", "session_id": "s" }),
            start(json!({ "type": "thinking" })),
            assistant(json!({ "type": "thinking", "thinking": "" })),
            start(json!({ "type": "text" })),
            delta("text", "Hel"),
            delta("text", "lo"),
            assistant(json!({ "type": "text", "text": "Hello" })),
            start(json!({ "type": "tool_use", "id": "t1", "name": "Bash", "input": {} })),
            assistant(
                json!({ "type": "tool_use", "id": "t1", "name": "Bash", "input": { "command": "false" } }),
            ),
            result("t1", "Exit code 1\noops", true, Value::Null),
            end("success"),
        ],
    );
    assert_eq!(
        entries.len(),
        2,
        "an empty thought is not shown: {entries:?}"
    );
    assert_eq!(
        entries[0],
        (
            EntryStatus::Completed,
            Body::Text {
                text: "Hello".into()
            }
        )
    );
    let (
        status,
        Body::Command {
            command, exit_code, ..
        },
    ) = &entries[1]
    else {
        panic!("{entries:?}");
    };
    assert_eq!(
        (*status, command.as_str(), *exit_code),
        (EntryStatus::Failed, "false", Some(1))
    );
    assert_eq!(
        out.events[0],
        Event::Began {
            message: Some("m1".into())
        }
    );
    assert!(out.events.contains(&Event::Session(Some("s".into()))));
    assert!(out.events.contains(&Event::Context(Context {
        used: 110,
        window: 200_000
    })));
    let usage = Usage {
        input: 10,
        cached: 5,
        output: 7,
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
fn an_edit_shows_the_patch_of_the_program() {
    let mut claude = new(Permission::Workspace);
    let (entries, _) = feed(
        &mut claude,
        &[
            assistant(
                json!({ "type": "tool_use", "id": "e", "name": "Edit", "input": {
                "file_path": "/work/src/a.rs", "old_string": "a", "new_string": "b\nc" } }),
            ),
            result(
                "e",
                "done",
                false,
                json!({ "filePath": "/work/src/a.rs", "structuredPatch": [
                { "oldStart": 4, "oldLines": 2, "newStart": 4, "newLines": 3, "lines": [" x", "-a", "+b", "+c"] }] }),
            ),
            assistant(
                json!({ "type": "tool_use", "id": "w", "name": "Write", "input": {
                "file_path": "/etc/x", "content": "1\n2\n" } }),
            ),
            result("w", "no", true, Value::Null),
        ],
    );
    let Body::Edit { files } = &entries[0].1 else {
        panic!()
    };
    assert_eq!(files[0].path, "src/a.rs");
    assert_eq!(files[0].diff, "@@ -4,2 +4,3 @@\n x\n-a\n+b\n+c\n");
    assert_eq!((files[0].added, files[0].removed), (2, 1));
    let (EntryStatus::Failed, Body::Edit { files }) = &entries[1] else {
        panic!()
    };
    assert_eq!((files[0].path.as_str(), files[0].added), ("/etc/x", 2));
}

#[test]
fn work_in_the_background_outlives_the_turn() {
    let mut claude = new(Permission::Workspace);
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), "bg\n").unwrap();
    let (entries, _) = feed(
        &mut claude,
        &[
            assistant(
                json!({ "type": "tool_use", "id": "b", "name": "Bash", "input": {
                "command": "sleep 3", "run_in_background": true } }),
            ),
            json!({ "type": "system", "subtype": "task_started", "tool_use_id": "b", "is_backgrounded": true }),
            result(
                "b",
                "Command running in background",
                false,
                json!({ "stdout": "" }),
            ),
            assistant(
                json!({ "type": "tool_use", "id": "a", "name": "Agent", "input": {
                "description": "Look", "prompt": "Look around" } }),
            ),
            json!({ "type": "assistant", "parent_tool_use_id": "a", "message": { "content": [
                { "type": "tool_use", "id": "inner", "name": "Read", "input": { "file_path": "/work/x" } }] } }),
            end("success"),
        ],
    );
    assert_eq!(entries[0].0, EntryStatus::Running);
    assert_eq!(entries[1].0, EntryStatus::Cancelled);
    assert!(claude.busy());
    let (entries, _) = feed(
        &mut claude,
        &[
            json!({ "type": "system", "subtype": "task_notification", "tool_use_id": "b", "status": "completed",
            "output_file": file.path(), "summary": "Background command \"x\" completed (exit code 0)" }),
        ],
    );
    let (
        EntryStatus::Completed,
        Body::Command {
            output, exit_code, ..
        },
    ) = &entries[0]
    else {
        panic!("{entries:?}");
    };
    assert_eq!((output.as_str(), *exit_code), ("bg\n", Some(0)));
    assert!(!claude.busy());
}

#[test]
fn a_subagents_work_names_its_entry() {
    let mut claude = new(Permission::Workspace);
    let (_, out) = feed(
        &mut claude,
        &[
            assistant(
                json!({ "type": "tool_use", "id": "a", "name": "Agent", "input": { "prompt": "x" } }),
            ),
            json!({ "type": "assistant", "parent_tool_use_id": "a", "message": { "content": [
                { "type": "text", "text": "found" }] } }),
        ],
    );
    let ids: Vec<(String, Option<String>)> = out
        .events
        .iter()
        .filter_map(|e| match e {
            Event::Entry { id, parent, .. } => Some((id.clone(), parent.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(ids[1].1.as_ref(), Some(&ids[0].0));
}

fn ask(tool: &str, input: Value, suggestions: Value) -> Value {
    json!({ "type": "control_request", "request_id": "r", "request": {
        "subtype": "can_use_tool", "tool_name": tool, "input": input, "permission_suggestions": suggestions } })
}

#[test]
fn an_approval_waits_and_always_lasts_for_the_session() {
    let mut claude = new(Permission::Workspace);
    let rule = json!([{ "type": "addDirectories", "directories": ["/etc"], "destination": "localSettings" }]);
    let (entries, out) = feed(
        &mut claude,
        &[ask("Write", json!({ "file_path": "/etc/x" }), rule)],
    );
    let (
        EntryStatus::Waiting,
        Body::Approval {
            detail, remember, ..
        },
    ) = &entries[0]
    else {
        panic!();
    };
    assert_eq!(
        (detail.as_str(), remember.as_deref()),
        ("/etc/x", Some("Files in /etc"))
    );
    let Event::Entry { id, .. } = &out.events[0] else {
        panic!()
    };
    let mut out = Out::default();
    let reply = Reply::Decide {
        decision: Decision::Always,
        message: String::new(),
    };
    claude.reply(id, reply, &mut out);
    let response = &out.lines[0]["response"]["response"];
    assert_eq!(response["behavior"], "allow");
    // Never written to the user's own settings.
    assert_eq!(response["updatedPermissions"][0]["destination"], "session");
    assert_eq!(last(&out)[0].0, EntryStatus::Completed);
}

#[test]
fn an_allowed_host_is_not_asked_about_again() {
    let mut claude = new(Permission::Workspace);
    let network = ask(
        "SandboxNetworkAccess",
        json!({ "host": "a.example" }),
        Value::Null,
    );
    let (_, out) = feed(&mut claude, std::slice::from_ref(&network));
    let Event::Entry { id, .. } = &out.events[0] else {
        panic!()
    };
    let reply = Reply::Decide {
        decision: Decision::Always,
        message: String::new(),
    };
    claude.reply(id, reply, &mut Out::default());
    let (entries, out) = feed(&mut claude, &[network]);
    assert!(entries.is_empty());
    assert_eq!(out.lines[0]["response"]["response"]["behavior"], "allow");
    let other = ask(
        "SandboxNetworkAccess",
        json!({ "host": "b.example" }),
        Value::Null,
    );
    assert_eq!(feed(&mut claude, &[other]).0.len(), 1);
}

#[test]
fn questions_are_answered_by_their_text() {
    let mut claude = new(Permission::Workspace);
    let input = json!({ "questions": [{ "question": "Which?", "header": "H", "multiSelect": true,
        "options": [{ "label": "A", "description": "" }, { "label": "B", "description": "" }] }] });
    let (_, out) = feed(&mut claude, &[ask("AskUserQuestion", input, Value::Null)]);
    let Event::Entry { id, .. } = &out.events[0] else {
        panic!()
    };
    let mut out = Out::default();
    let answers = [("0".to_owned(), vec!["A".to_owned(), "B".to_owned()])].into();
    claude.reply(id, Reply::Answer { answers }, &mut out);
    let input = &out.lines[0]["response"]["response"]["updatedInput"];
    assert_eq!(input["answers"]["Which?"], "A, B");
    assert_eq!(input["questions"][0]["header"], "H");
}

#[test]
fn a_plan_ends_the_turn_well() {
    let mut claude = new(Permission::Workspace);
    let (entries, out) = feed(
        &mut claude,
        &[
            assistant(json!({ "type": "text", "text": "Here is it" })),
            ask("ExitPlanMode", json!({ "plan": "1. Do" }), Value::Null),
            end("error_during_execution"),
        ],
    );
    assert_eq!(
        entries[1].1,
        Body::Plan {
            text: "1. Do".into()
        }
    );
    assert_eq!(out.lines[0]["response"]["response"]["interrupt"], true);
    assert!(matches!(
        out.events.last(),
        Some(Event::Ended {
            outcome: Outcome::Completed,
            ..
        })
    ));
}

#[test]
fn stopping_cancels_what_waits() {
    let mut claude = new(Permission::Supervised);
    feed(
        &mut claude,
        &[
            assistant(json!({ "type": "text", "text": "x" })),
            ask("Bash", json!({ "command": "ls" }), Value::Null),
        ],
    );
    let mut out = Out::default();
    claude.stop(&mut out);
    assert_eq!(last(&out)[0].0, EntryStatus::Cancelled);
    assert_eq!(out.lines[0]["request"]["subtype"], "interrupt");
    let (_, out) = feed(&mut claude, &[end("error_during_execution")]);
    assert!(matches!(
        out.events.last(),
        Some(Event::Ended {
            outcome: Outcome::Cancelled,
            ..
        })
    ));
}

#[test]
fn a_forgotten_conversation_is_reported() {
    let mut claude = new(Permission::Workspace);
    let line = json!({ "type": "result", "subtype": "error_during_execution", "is_error": true,
        "errors": ["No conversation found with session ID: x"], "usage": {} });
    let (_, out) = feed(&mut claude, &[line]);
    assert!(out.events.contains(&Event::Session(None)));
}

#[test]
fn only_the_workspace_mode_runs_in_the_sandbox() {
    let args = |permission, plan| {
        let settings = Settings {
            plan,
            ..settings(permission)
        };
        let hidden = [PathBuf::from("/run/user/1000")];
        let launch = Launch {
            settings: &settings,
            session: Some("s"),
            git: &[],
            hidden: &hidden,
            tools: &Tools {
                program: "/bin/dar-runner".into(),
                socket: "/run/tools".into(),
            },
        };
        launch.args()
    };
    let after = |args: &[String], name: &str| {
        let at = args.iter().position(|a| a == name).unwrap();
        args[at + 1].clone()
    };
    let workspace = args(Permission::Workspace, false);
    assert_eq!(after(&workspace, "--permission-mode"), "acceptEdits");
    let given: Value = serde_json::from_str(&after(&workspace, "--settings")).unwrap();
    assert_eq!(given["sandbox"]["failIfUnavailable"], true);
    assert_eq!(
        given["sandbox"]["filesystem"]["denyRead"][0],
        "/run/user/1000"
    );
    assert_eq!(after(&workspace, "--model"), "haiku");
    assert_eq!(after(&workspace, "--resume"), "s");
    for permission in [Permission::Supervised, Permission::Edits, Permission::Full] {
        assert!(!after(&args(permission, false), "--settings").contains("sandbox"));
    }
    assert_eq!(
        after(&args(Permission::Supervised, false), "--permission-mode"),
        "manual"
    );
    // A plan changes nothing, whatever the mode.
    assert_eq!(
        after(&args(Permission::Full, true), "--permission-mode"),
        "plan"
    );
}

#[test]
fn another_model_is_chosen_without_a_new_program() {
    let mut claude = new(Permission::Workspace);
    let mut out = Out::default();
    let settings = Settings {
        model: "claude/opus".into(),
        plan: true,
        ..settings(Permission::Workspace)
    };
    let say = Say {
        id: "m".into(),
        text: "hi".into(),
        images: Vec::new(),
        settings,
    };
    claude.say(say, &mut out);
    assert_eq!(out.lines[0]["request"]["mode"], "plan");
    assert_eq!(out.lines[1]["request"]["model"], "opus");
    assert_eq!(out.lines[2]["message"]["content"][0]["text"], "hi");
}

#[test]
fn a_subagents_report_stands_alone() {
    let framed = "[Subagent hand-back] The text below is ... The report follows:\n  One.\n    - two\nagentId: a5 (use SendMessage)\n<usage>x</usage>";
    assert_eq!(report(framed), "One.\n  - two");
    assert_eq!(report("Plain.\nagentId: a5"), "Plain.");
    assert_eq!(report("Plain."), "Plain.");
}
