//! Other conversations on this PC.

use std::collections::BTreeMap;
use std::time::Duration;

use dar_agent_protocol::{
    Ask, How, NewThread, Organize, QueueChange, Reading, Reply, Spot, Wanted,
};
use serde_json::{Value, json};
use tokio::time::Instant;

use super::delegate::{active, wanted};
use super::{Call, Done, chosen, projects, time};
use crate::dialect::list;
use crate::state::{Result, fail};
use crate::thread::Order;

pub(super) const WAKES: &str = "Completion wakes this thread. Do not wait on it or poll it. Continue \
                                other work, and end your turn when none is left.";
const LOOK: Duration = Duration::from_millis(1500);
/// Parts of a conversation that are looked through for the end of a turn.
const PARTS: usize = 50;

pub(super) async fn run(call: &Call) -> Done {
    let args = &call.args;
    let answer = match call.name.as_str() {
        "create_threads" => create(call).await?,
        "thread_launch" => launch(call).await?,
        "thread_list" => {
            call.ask(Ask::Threads(Wanted {
                project_id: args.text("projectId"),
                all_projects: args.is("allProjects"),
                statuses: args.texts("statuses"),
                title_contains: args.text("titleContains").unwrap_or_default(),
                settled: args.maybe("settled"),
                snoozed: args.maybe("snoozed"),
                include_subagents: args.is("includeSubagents"),
                cursor: args.count("cursor").unwrap_or(0),
                limit: args.count("limit").unwrap_or(0),
            }))
            .await?
        }
        "thread_read" => {
            call.ask(Ask::Read(Reading {
                thread_id: call.named_thread("threadId")?,
                activity: args.text("view").as_deref() == Some("activity"),
                after: args.0["afterPosition"].as_i64(),
                before: args.count("beforePosition"),
                limit: args.count("limit").unwrap_or(0),
                max_chars: args.count("maxCharsPerItem").unwrap_or(0),
                item_id: args.text("itemId"),
                text_offset: args.count("textOffset").unwrap_or(0),
            }))
            .await?
        }
        "thread_search" => {
            let project = match args.text("projectId") {
                Some(project) => project,
                None => own_project(call).await?,
            };
            call.ask(Ask::Search {
                query: args.needed("query")?,
                project_id: Some(project),
                limit: args.count("limit").unwrap_or(0),
            })
            .await?
        }
        "thread_send" => send(call).await?,
        "thread_wait" => wait_for(call).await?,
        "thread_interrupt" => {
            let thread_id = call.named_thread("threadId")?;
            if let Some(run) = args.text("runId") {
                let ask = Ask::Status {
                    thread_id: thread_id.clone(),
                };
                let how = call.ask(ask).await?;
                if how["recentRuns"][0]["runId"] != *run || !active(&how) {
                    return Ok(json!({ "interrupted": false, "status": how["status"] }).into());
                }
            }
            let how = call.ask(Ask::Stop { thread_id }).await?;
            json!({ "interrupted": active(&how), "threadId": how["threadId"], "projectId": how["projectId"], "title": how["title"] })
        }
        "thread_update" => {
            call.ask(Ask::Rename {
                thread_id: Some(call.thread("threadId")?),
                title: args.needed("title")?,
            })
            .await?
        }
        "thread_organize" => {
            let action = args.one::<Organize>("action")?;
            let until = args.text("snoozedUntil");
            let Some(action) = action else {
                return fail("invalidInput", "action is missing.");
            };
            if action == Organize::Snooze && until.is_none() {
                return fail("invalidInput", "snoozedUntil is missing.");
            }
            call.ask(Ask::Organize {
                thread_id: call.thread("threadId")?,
                action,
                until: until.map(|t| time::read(&t)).transpose()?,
            })
            .await?
        }
        "thread_configure" => {
            let selection = args.inside("modelSelection");
            let model = match &selection {
                None => None,
                Some(s) => {
                    let options = s.inside("options");
                    let provider = s.text("instanceId");
                    Some(chosen(
                        &call.host,
                        provider,
                        s.text("model"),
                        options.as_ref(),
                    )?)
                }
            };
            call.ask(Ask::Configure {
                thread_id: call.thread("threadId")?,
                effort: model.as_ref().and_then(|m| m.effort.clone()),
                model: model.map(|m| m.model),
            })
            .await?
        }
        "thread_transfer" => transfer(call).await?,
        "queue" => queue(call).await?,
        "pending_request" => questions(call).await?,
        _ => return call.unknown(),
    };
    Ok(call.seen(answer).into())
}

async fn own_project(call: &Call) -> Result<String> {
    let all = call.ask(Ask::Projects {}).await?;
    let own = all["currentProjectId"].as_str();
    Ok(own.unwrap_or_default().to_owned())
}

async fn create(call: &Call) -> Result<Value> {
    let mut made = Vec::new();
    for (i, thread) in list(&call.args.0["threads"]).take(20).enumerate() {
        let args = super::Args(thread.clone());
        let new = NewThread {
            thread_id: call.id(&format!("thread {i}")),
            message_id: call.id(&format!("message {i}")),
            content: args.text("prompt").unwrap_or_default(),
            top: true,
            quiet: true,
            ..wanted(call, &args)?
        };
        // One that fails does not take back those before it.
        made.push(match call.ask(Ask::Start(new)).await {
            Ok(view) => view,
            Err(e) => json!({ "title": args.text("title"), "error": super::words(&e) }),
        });
    }
    if made.is_empty() {
        return fail("invalidInput", "threads is missing.");
    }
    Ok(json!({ "threads": made }))
}

async fn launch(call: &Call) -> Result<Value> {
    let args = &call.args;
    let mut new = NewThread {
        thread_id: call.id("thread"),
        message_id: call.id("message"),
        content: args.text("message").unwrap_or_default(),
        spot: Spot::Project,
        top: true,
        ..wanted(call, args)?
    };
    args.needed("title")?;
    if let Some(strategy) = args.inside("workspaceStrategy") {
        let folder = projects::folder(call, new.project_id.as_deref()).await?;
        new.spot = match strategy.needed("type")?.as_str() {
            "worktree" => {
                let base = strategy.text("baseRef");
                let base = match strategy.is("startFromOrigin") {
                    true => Some(projects::from_origin(call, &folder, base).await?),
                    false => base,
                };
                Spot::Worktree { base }
            }
            "existing_worktree" => {
                projects::existing(call, &folder, &strategy.needed("worktreePath")?).await?
            }
            _ => Spot::Project,
        };
    }
    let notify = args.is("notifyOnCompletion") && !new.content.is_empty();
    let (thread_id, message_id) = (new.thread_id.clone(), new.message_id.clone());
    if let Some(schema) = args.inside("outputSchema") {
        if new.content.is_empty() {
            return fail("invalidInput", "outputSchema needs message.");
        }
        let said = call.host.outputs.want(&message_id, schema.0);
        new.content.push_str(&said);
    }
    let mut view = call.ask(Ask::Start(new)).await?;
    if notify {
        call.ask(Ask::Hear { thread_id }).await?;
        view["next"] = json!(WAKES);
    }
    Ok(view)
}

async fn send(call: &Call) -> Result<Value> {
    let args = &call.args;
    let thread_id = call.named_thread("threadId")?;
    let message_id = call.id("message");
    let mut content = args.needed("message")?;
    let fresh = args.is("freshContext");
    let mut how = args.one::<How>("mode")?.unwrap_or_default();
    let schema = args.inside("outputSchema");
    if how == How::Steer && (fresh || schema.is_some()) {
        return fail(
            "invalidInput",
            "This starts a turn of its own, so it cannot steer one. Use queue or auto.",
        );
    }
    if let Some(schema) = schema {
        content.push_str(&call.host.outputs.want(&message_id, schema.0));
        if how == How::Auto {
            how = How::Queue;
        }
    }
    let mut sent = call
        .ask(Ask::Send {
            thread_id: thread_id.clone(),
            message_id: message_id.clone(),
            content,
            how,
            fresh,
        })
        .await?;
    let view = call
        .ask(Ask::Status {
            thread_id: thread_id.clone(),
        })
        .await?;
    sent["runId"] = json!(message_id);
    for name in ["threadId", "projectId", "title", "status"] {
        sent[name] = view[name].clone();
    }
    if view["relationshipToParent"] == "subagent" {
        sent["taskId"] = json!(thread_id);
    }
    if sent["hears"] == true {
        sent["next"] = json!(WAKES);
    }
    Ok(sent)
}

/// What a wait is for.
#[derive(Default)]
pub(super) struct Waited {
    pub limit: Duration,
    /// Without one it is the turn that goes on.
    pub run: Option<String>,
    pub children: bool,
    pub output: bool,
}

/// Waits for a thread; answers how it is then, and whether what was waited for has happened.
pub(super) async fn wait(call: &Call, thread_id: &str, wanted: &Waited) -> Result<(Value, bool)> {
    let until = Instant::now() + wanted.limit;
    loop {
        let how = call
            .ask(Ask::Status {
                thread_id: thread_id.to_owned(),
            })
            .await?;
        // The user has to do something first.
        let asks = how["status"] == "waiting";
        let over = match &wanted.run {
            Some(run) => {
                let known = list(&how["recentRuns"]).find(|r| r["runId"] == **run);
                match known {
                    Some(run) => !run["completedAt"].is_null(),
                    None => !active(&how) && how["queuedMessages"] == 0,
                }
            }
            None => !active(&how),
        };
        let run = wanted.run.clone().or_else(|| {
            let last = how["recentRuns"][0]["runId"].as_str();
            last.map(str::to_owned)
        });
        let settled = !wanted.children || how["workingChildren"] == 0 && !active(&how);
        let given = !wanted.output
            || run.is_none_or(|run| {
                !call.host.outputs.wanted(&run) || call.host.outputs.get(&run).is_some()
            });
        if asks || over && settled && given {
            return Ok((how, true));
        }
        if Instant::now() + LOOK > until {
            tokio::time::sleep_until(until).await;
            return Ok((how, false));
        }
        tokio::time::sleep(LOOK).await;
    }
}

async fn wait_for(call: &Call) -> Result<Value> {
    let args = &call.args;
    let thread_id = call.named_thread("threadId")?;
    if thread_id == call.thread_id {
        return fail("invalidInput", "This thread cannot wait for itself.");
    }
    let wanted = Waited {
        limit: args.within(30_000, 45_000),
        run: args.text("runId"),
        children: args.is("untilDelegatedWorkSettled"),
        output: args.is("untilOutput"),
    };
    let (mut how, ended) = wait(call, &thread_id, &wanted).await?;
    let run = wanted.run.or_else(|| {
        let last = how["recentRuns"][0]["runId"].as_str();
        last.map(str::to_owned)
    });
    let output = run.as_deref().and_then(|run| call.host.outputs.get(run));
    how["timedOut"] = json!(!ended);
    how["resultRun"] = json!(run);
    if let Some(output) = output {
        how["output"] = output;
    }
    if !ended {
        let hears = call.ask(Ask::Hear { thread_id }).await?;
        if hears["hears"] == true {
            how["next"] = json!(WAKES);
        }
    }
    Ok(how)
}

async fn transfer(call: &Call) -> Result<Value> {
    let args = &call.args;
    let thread_id = call.thread("threadId")?;
    let run = args.inside("sourcePoint").and_then(|p| p.text("runId"));
    let sequence = match run {
        Some(run) => Some(end_of(call, &thread_id, &run).await?),
        None => None,
    };
    match args.needed("action")?.as_str() {
        "fork" => {
            call.ask(Ask::Fork {
                thread_id,
                new_id: call.id("thread"),
                sequence,
                title: args.text("title"),
            })
            .await
        }
        "merge_back" => {
            call.ask(Ask::Merge {
                thread_id,
                target_id: call.named_thread("targetThreadId")?,
                sequence,
            })
            .await
        }
        _ => fail("invalidInput", "action is fork or merge_back."),
    }
}

/// The position of the last thing in a turn.
async fn end_of(call: &Call, thread_id: &str, run: &str) -> Result<u32> {
    let mut before = None;
    for _ in 0..PARTS {
        let part = call
            .ask(Ask::Read(Reading {
                thread_id: thread_id.to_owned(),
                activity: true,
                before,
                limit: 100,
                max_chars: 1,
                ..Reading::default()
            }))
            .await?;
        let last = list(&part["items"]).filter(|i| i["runId"] == *run).last();
        let at = |v: &Value| v.as_u64().and_then(|n| u32::try_from(n).ok());
        if let Some(at) = last.and_then(|i| at(&i["position"])) {
            return Ok(at);
        }
        before = at(&part["earlierPosition"]);
        if before.is_none() {
            break;
        }
    }
    fail("notFound", "There is no such run in this thread.")
}

async fn queue(call: &Call) -> Result<Value> {
    let args = &call.args;
    let thread_id = call.thread("threadId")?;
    let action = args.needed("action")?;
    let id = || args.needed("queuedRunId");
    let change = match action.as_str() {
        "list" | "read" => None,
        "edit" => Some(QueueChange::Edit {
            id: id()?,
            content: args.needed("text")?,
        }),
        "cancel" => Some(QueueChange::Remove { id: id()? }),
        "reorder" => Some(QueueChange::Move {
            id: id()?,
            before: args.text("beforeRunId"),
        }),
        "promote_to_steer" => Some(QueueChange::SendNow { id: id()? }),
        _ => return fail("invalidInput", format!("There is no action {action}.")),
    };
    let mut queue = call.ask(Ask::Queue { thread_id, change }).await?;
    if action == "read" {
        let id = id()?;
        let found = list(&queue["items"]).find(|q| q["messageId"] == *id);
        return match found {
            Some(found) => Ok(found.clone()),
            None => fail("notFound", "This message does not wait any more."),
        };
    }
    for item in queue["items"].as_array_mut().into_iter().flatten() {
        item["queuedRunId"] = item["messageId"].clone();
        let short = dar_agent_protocol::head(item["text"].as_str().unwrap_or_default(), 500);
        item["text"] = json!(short);
    }
    Ok(queue)
}

async fn questions(call: &Call) -> Result<Value> {
    let args = &call.args;
    let thread_id = call.thread("threadId")?;
    let asked = Ask::Questions {
        thread_id: thread_id.clone(),
    };
    let asked = call.ask(asked).await?;
    let action = args.needed("action")?;
    if action == "list" {
        return Ok(asked);
    }
    let id = args.needed("requestId")?;
    let Some(request) = list(&asked["items"]).find(|q| q["requestId"] == *id) else {
        return fail("notFound", "This question does not wait any more.");
    };
    if action == "read" {
        return Ok(request.clone());
    }
    if asked["mayAnswer"] != true || thread_id == call.thread_id {
        return fail("forbidden", "Only the user can answer this question.");
    }
    let answers = args.inside("answers").map(|a| a.0).unwrap_or_default();
    let mut given = BTreeMap::new();
    for question in list(&request["questions"]) {
        let id = question["id"].as_str().unwrap_or_default();
        let texts: Vec<String> = match &answers[id] {
            Value::String(text) => vec![text.clone()],
            Value::Array(texts) => texts
                .iter()
                .filter_map(|t| t.as_str().map(str::to_owned))
                .collect(),
            _ => Vec::new(),
        };
        if texts.is_empty() {
            return fail("invalidInput", format!("answers has nothing for {id}."));
        }
        given.insert(id.to_owned(), texts);
    }
    let reply = Reply::Answer { answers: given };
    let threads = &call.host.threads;
    threads.order(&call.host, &thread_id, Order::Reply(id.clone(), reply));
    Ok(json!({ "requestId": id, "answered": true }))
}
