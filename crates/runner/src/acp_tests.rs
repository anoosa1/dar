use super::*;

fn settings(permission: Permission, plan: bool) -> Settings {
    Settings {
        model: "antigravity/gemini-4-neon".into(),
        effort: Some("low".into()),
        permission,
        plan,
    }
}

fn say(id: &str, settings: Settings) -> Say {
    Say {
        id: id.into(),
        text: "hi".into(),
        images: Vec::new(),
        settings,
    }
}

fn feed(acp: &mut Acp, lines: &[Value]) -> Out {
    let mut out = Out::default();
    for line in lines {
        acp.line(line.clone(), &mut out);
    }
    out
}

fn update(update: Value) -> Value {
    json!({ "jsonrpc": "2.0", "method": "session/update", "params": { "sessionId": "s", "update": update } })
}

fn options(model: &str, effort: &str, mode: &str) -> Value {
    json!({ "configOptions": [
        { "id": "model", "currentValue": model }, { "id": "thought_level", "currentValue": effort },
        { "id": "mode", "currentValue": mode },
    ] })
}

fn opened(session: Option<&str>, settings: Settings) -> (Acp, Out) {
    let tools = Tools {
        program: "/bin/dar-runner".into(),
        socket: "/run/tools".into(),
    };
    let mut acp = Acp::new(Path::new("/work"), &settings, session, &tools);
    let mut out = Out::default();
    acp.start(&mut out);
    acp.say(say("m1", settings), &mut out);
    assert_eq!(out.lines.len(), 1, "only the handshake at first");
    let can = json!({ "agentCapabilities": { "sessionCapabilities": { "resume": {} } } });
    let out = feed(&mut acp, &[json!({ "id": 1, "result": can })]);
    (acp, out)
}

/// A conversation whose first message is under way.
fn running(permission: Permission, plan: bool) -> Acp {
    let (mut acp, _) = opened(None, settings(permission, plan));
    let mode = match (plan, permission) {
        (true, _) => "plan",
        (_, Permission::Supervised) => "default",
        _ => "accept-edits",
    };
    let mut result = options("gemini-4-neon", "low", mode);
    result["sessionId"] = json!("s");
    let out = feed(&mut acp, &[json!({ "id": 2, "result": result })]);
    assert_eq!(out.lines[0]["method"], "session/prompt");
    acp
}

fn command(status: &str) -> Value {
    json!({
        "sessionUpdate": "tool_call_update", "toolCallId": "t1", "name": "run_command", "status": status,
        "kind": "execute", "title": "wc -l a", "rawInput": { "CommandLine": "wc -l a", "toolSummary": "Count" },
    })
}

fn ask(id: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "method": "session/request_permission", "params": {
        "sessionId": "s", "toolCall": command("pending"), "options": [
            { "optionId": "allow", "name": "Allow", "kind": "allow_once" },
            { "optionId": "deny", "name": "Deny", "kind": "reject_once" } ] } })
}

#[test]
fn options_are_set_before_the_message() {
    let (mut acp, out) = opened(None, settings(Permission::Workspace, false));
    assert_eq!(out.lines[0]["method"], "session/new");
    let mut result = options("other", "high", "default");
    result["sessionId"] = json!("s");
    let out = feed(&mut acp, &[json!({ "id": 2, "result": result })]);
    assert_eq!(out.events, [Event::Session(Some("s".into()))]);
    let wanted = [
        (
            "model",
            "gemini-4-neon",
            options("gemini-4-neon", "high", "default"),
        ),
        (
            "thought_level",
            "low",
            options("gemini-4-neon", "low", "default"),
        ),
        (
            "mode",
            "accept-edits",
            options("gemini-4-neon", "low", "accept-edits"),
        ),
    ];
    let mut out = out;
    for (i, (option, value, answer)) in wanted.into_iter().enumerate() {
        assert_eq!(out.lines[0]["params"]["configId"], option);
        assert_eq!(out.lines[0]["params"]["value"], value);
        out = feed(&mut acp, &[json!({ "id": i + 3, "result": answer })]);
    }
    assert_eq!(out.lines[0]["method"], "session/prompt");
    let began = Event::Began {
        message: Some("m1".into()),
    };
    assert_eq!(out.events, [began]);
}

#[test]
fn a_mode_that_cannot_be_set_stops_the_turn() {
    let (mut acp, _) = opened(None, settings(Permission::Supervised, true));
    let mut result = options("gemini-4-neon", "low", "accept-edits");
    result["sessionId"] = json!("s");
    feed(&mut acp, &[json!({ "id": 2, "result": result })]);
    let error = json!({ "code": 1, "message": "no such mode" });
    let out = feed(&mut acp, &[json!({ "id": 3, "error": error })]);
    assert!(out.lines.is_empty());
    assert!(
        matches!(&out.events[1], Event::Ended { outcome: Outcome::Failed, error, .. } if error == "no such mode")
    );
}

#[test]
fn a_conversation_goes_on_or_is_gone() {
    let (mut acp, out) = opened(Some("old"), settings(Permission::Workspace, false));
    assert_eq!(out.lines[0]["method"], "session/resume");
    assert_eq!(out.lines[0]["params"]["sessionId"], "old");
    // Earlier turns are not said again.
    let chunk = json!({ "sessionUpdate": "agent_message_chunk", "content": { "text": "before" } });
    assert!(feed(&mut acp, &[update(chunk)]).events.is_empty());
    let out = feed(
        &mut acp,
        &[json!({ "id": 2, "error": { "message": "unknown" } })],
    );
    assert_eq!(out.events[0], Event::Session(None));
}

#[test]
fn text_and_tools_become_entries() {
    let mut acp = running(Permission::Workspace, false);
    let chunk = |id: &str, t: &str| {
        update(
            json!({ "sessionUpdate": "agent_message_chunk", "messageId": id, "content": { "type": "text", "text": t } }),
        )
    };
    let mut done = command("completed");
    done["rawOutput"] = json!({ "exit_code": 0 });
    done["content"] = json!([{ "type": "content", "content": { "type": "text",
        "text": "Command exited with code 0.\n\nCommand output:\n2 a\r\n" } }]);
    let edit = json!({ "sessionUpdate": "tool_call", "toolCallId": "t2", "status": "completed", "kind": "edit",
        "title": "File a", "locations": [{ "path": "/work/a" }],
        "content": [{ "type": "diff", "path": "/work/a", "oldText": "one\n", "newText": "one\ntwo\n" }] });
    let out = feed(
        &mut acp,
        &[
            chunk("1", "\n\nI'll"),
            chunk("1", " look.\n"),
            update(command("in_progress")),
            update(done),
            update(edit),
            chunk("2", "Two."),
            json!({ "id": 3, "result": { "stopReason": "end_turn", "usage": {
                "inputTokens": 5, "outputTokens": 2, "cachedReadTokens": 10 } } }),
        ],
    );
    let last: Vec<&Body> = out
        .events
        .iter()
        .filter_map(|e| match e {
            Event::Entry {
                status: EntryStatus::Completed,
                body,
                ..
            } => Some(body),
            _ => None,
        })
        .collect();
    assert_eq!(
        *last[0],
        Body::Text {
            text: "I'll look.".into()
        }
    );
    let Body::Command {
        command,
        output,
        exit_code,
        ..
    } = last[1]
    else {
        panic!("{:?}", last[1]);
    };
    assert_eq!(
        (command.as_str(), output.as_str(), *exit_code),
        ("wc -l a", "2 a\n", Some(0))
    );
    let Body::Edit { files } = last[2] else {
        panic!("{:?}", last[2]);
    };
    assert_eq!(
        (files[0].path.as_str(), files[0].added, files[0].removed),
        ("a", 1, 0)
    );
    assert_eq!(files[0].diff, "@@ -1 +1,2 @@\n one\n+two\n");
    assert_eq!(
        *last[3],
        Body::Text {
            text: "Two.".into()
        }
    );
    let usage = Some(Usage {
        input: 15,
        cached: 10,
        output: 2,
    });
    let ended = Event::Ended {
        outcome: Outcome::Completed,
        error: String::new(),
        usage,
    };
    assert_eq!(out.events.last(), Some(&ended));
}

#[test]
fn commands_wait_for_the_user_until_always() {
    let mut acp = running(Permission::Workspace, false);
    let out = feed(&mut acp, &[ask("1")]);
    let Event::Entry {
        id,
        status: EntryStatus::Waiting,
        body: Body::Approval { detail, .. },
        ..
    } = &out.events[0]
    else {
        panic!("{:?}", out.events);
    };
    assert_eq!(detail, "wc -l a");
    let mut said = Out::default();
    let always = Reply::Decide {
        decision: Decision::Always,
        message: String::new(),
    };
    acp.reply(id, always, &mut said);
    let allow = json!({ "outcome": { "outcome": "selected", "optionId": "allow" } });
    assert_eq!(said.lines[0]["id"], "1");
    assert_eq!(said.lines[0]["result"], allow);
    let out = feed(&mut acp, &[ask("2")]);
    assert!(out.events.is_empty());
    assert_eq!(out.lines[0]["result"], allow);
}

#[test]
fn full_access_does_not_ask() {
    let out = feed(&mut running(Permission::Full, false), &[ask("1")]);
    assert!(out.events.is_empty());
    assert_eq!(out.lines[0]["result"]["outcome"]["optionId"], "allow");
    let out = feed(&mut running(Permission::Full, true), &[ask("1")]);
    assert_eq!(out.events.len(), 1, "a plan changes nothing by itself");
}

#[test]
fn tools_of_dar_do_not_ask() {
    let mut acp = running(Permission::Supervised, false);
    let ask = |server: &str| {
        let input = json!({ "Arguments": { "prompt": "Look" }, "ServerName": server, "ToolName": "start_agent" });
        let call = json!({ "sessionUpdate": "tool_call", "toolCallId": "t", "name": "call_mcp_tool", "status": "pending",
            "kind": "execute", "title": "MCP Tool start_agent", "rawInput": input });
        let options = json!([{ "optionId": "allow", "kind": "allow_once" }, { "optionId": "deny", "kind": "reject_once" }]);
        json!({ "id": "p", "method": "session/request_permission", "params": { "toolCall": call, "options": options } })
    };
    let out = feed(&mut acp, &[ask("dar")]);
    assert_eq!(out.lines[0]["result"]["outcome"]["optionId"], "allow");
    let out = feed(&mut acp, &[ask("other")]);
    assert!(out.lines.is_empty());
    assert!(matches!(
        &out.events[..],
        [Event::Entry {
            body: Body::Approval { .. },
            ..
        }]
    ));
}

#[test]
fn a_refusal_with_words_and_a_stop() {
    let mut acp = running(Permission::Edits, false);
    let out = feed(&mut acp, &[ask("1")]);
    let Event::Entry { id, .. } = &out.events[0] else {
        panic!();
    };
    let mut said = Out::default();
    let deny = Reply::Decide {
        decision: Decision::Deny,
        message: "Use rg".into(),
    };
    acp.reply(id, deny, &mut said);
    assert_eq!(said.lines[0]["result"]["outcome"]["optionId"], "deny");
    let end = json!({ "id": 3, "result": { "stopReason": "end_turn" } });
    let out = feed(&mut acp, &[end]);
    assert_eq!(out.lines[0]["params"]["prompt"][0]["text"], "Use rg");
    feed(&mut acp, &[ask("2")]);
    let mut stopped = Out::default();
    acp.stop(&mut stopped);
    assert_eq!(
        stopped.lines[0]["result"]["outcome"]["outcome"],
        "cancelled"
    );
    assert_eq!(stopped.lines[1]["method"], "session/cancel");
}

#[test]
fn a_plan_and_a_message_for_the_next_turn() {
    let mut acp = running(Permission::Workspace, true);
    let mut out = Out::default();
    acp.say(say("m2", settings(Permission::Workspace, true)), &mut out);
    assert!(out.lines.is_empty());
    let chunk =
        json!({ "sessionUpdate": "agent_message_chunk", "content": { "text": "1. Do it" } });
    let end = json!({ "id": 3, "result": { "stopReason": "end_turn" } });
    let out = feed(&mut acp, &[update(chunk), end]);
    let plan = Body::Plan {
        text: "1. Do it".into(),
    };
    assert!(
        out.events
            .iter()
            .any(|e| matches!(e, Event::Entry { body, .. } if *body == plan))
    );
    assert_eq!(out.lines[0]["method"], "session/prompt");
    assert_eq!(
        out.events.last(),
        Some(&Event::Began {
            message: Some("m2".into())
        })
    );
}

#[test]
fn models_and_their_efforts() {
    let session = json!({
        "models": { "availableModels": [ { "modelId": "a-low" }, { "modelId": "a-high" }, { "modelId": "a-b" } ] },
        "configOptions": [
            { "id": "model", "currentValue": "a", "options": [ { "value": "a", "name": "A" }, { "value": "a-b", "name": "B" } ] },
            { "id": "thought_level", "currentValue": "high" } ],
    });
    let found = models(&session);
    assert_eq!(found[0].id, "antigravity/a");
    assert_eq!(found[0].efforts, ["low", "high"]);
    assert_eq!(found[0].default_effort.as_deref(), Some("high"));
    assert!(found[0].is_default && !found[1].is_default);
    assert!(found[1].efforts.is_empty() && found[1].default_effort.is_none());
}

#[test]
fn a_question_ends_the_prompt_but_not_the_turn() {
    let mut acp = running(Permission::Workspace, true);
    let call = json!({ "sessionUpdate": "tool_call", "toolCallId": "q", "name": "ask_question", "status": "pending",
        "kind": "other", "rawInput": { "questions": [
            { "question": "Colors?", "options": ["Red", "Blue"], "is_multi_select": true },
            { "question": "Name?", "options": [] } ] } });
    let repeated =
        json!({ "sessionUpdate": "agent_message_chunk", "content": { "text": "Colors? 1" } });
    let end = |id: u32| json!({ "id": id, "result": { "stopReason": "end_turn", "usage": { "outputTokens": 2 } } });
    let out = feed(&mut acp, &[update(call.clone()), update(repeated), end(3)]);
    let Some(Event::Entry {
        id,
        status: EntryStatus::Waiting,
        body: Body::Question { questions, .. },
        ..
    }) = out.events.last()
    else {
        panic!("{:?}", out.events);
    };
    assert!(questions[0].multiple && questions[0].options.len() == 2);
    let answers = [
        ("0".into(), vec!["Red".into(), "Blue".into()]),
        ("1".into(), vec!["Sam".into()]),
    ];
    let mut said = Out::default();
    let answers = Reply::Answer {
        answers: answers.into(),
    };
    acp.reply(id, answers, &mut said);
    let prompt = &said.lines[0]["params"]["prompt"][0]["text"];
    assert_eq!(prompt, "Colors?\nRed, Blue\n\nName?\nSam");
    let mut late = call;
    late["status"] = json!("completed");
    let out = feed(&mut acp, &[update(late), end(4)]);
    assert_eq!(out.events.len(), 1);
    assert!(matches!(&out.events[0], Event::Ended { usage: Some(u), .. } if u.output == 4));
}

#[test]
fn a_plan_can_be_a_file() {
    let mut acp = running(Permission::Workspace, true);
    let path = "/home/u/.gemini/antigravity-cli/brain/s/plan.md";
    let write = json!({ "sessionUpdate": "tool_call", "toolCallId": "t", "status": "completed", "kind": "edit",
        "locations": [{ "path": path }], "content": [{ "type": "diff", "path": path, "newText": "# Plan" }] });
    let chunk =
        json!({ "sessionUpdate": "agent_message_chunk", "content": { "text": "I wrote it." } });
    let end = json!({ "id": 3, "result": { "stopReason": "end_turn" } });
    let out = feed(&mut acp, &[update(write), update(chunk), end]);
    let plans: Vec<_> = out
        .events
        .iter()
        .filter_map(|e| match e {
            Event::Entry {
                body: Body::Plan { text },
                ..
            } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(plans, ["# Plan"]);
}
