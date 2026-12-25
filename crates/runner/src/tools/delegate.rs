//! Agents that work for this one.

use dar_agent_protocol::{Ask, NewThread, Permission, Spot};
use serde_json::{Value, json};

use super::threads::{WAKES, Waited, wait};
use super::{Args, Call, Done, chosen};
use crate::state::{Result, fail};

/// Models of each agent that are named without a search.
const SHORT: usize = 8;

pub(super) async fn run(call: &Call) -> Done {
    match call.name.as_str() {
        "orchestrator_capabilities" => capabilities(call).await,
        "delegate_task" => start(call).await,
        "task_status" => {
            let id = call.named_thread("taskId")?;
            let how = call.ask(Ask::Status { thread_id: id }).await?;
            Ok(call.seen(task(&how)).into())
        }
        _ => {
            let id = call.named_thread("taskId")?;
            let ends = Ask::Stop {
                thread_id: id.clone(),
            };
            let how = call.ask(ends).await?;
            crate::watch::forget(&call.host, &id);
            let mut task = task(&how);
            let ended = !active(&how);
            task["cancelled"] = json!(!ended);
            Ok(call.seen(task).into())
        }
    }
}

async fn capabilities(call: &Call) -> Done {
    let about = call.about().await?;
    let search = call.args.text("search").map(|s| s.to_lowercase());
    let providers: Vec<Value> = call
        .host
        .providers
        .known()
        .iter()
        .map(|p| {
            let fits = |m: &&dar_agent_protocol::ModelInfo| {
                search.as_ref().is_none_or(|s| {
                    m.id.to_lowercase().contains(s) || m.name.to_lowercase().contains(s)
                })
            };
            let found: Vec<_> = p.models.iter().filter(fits).collect();
            let some = if search.is_some() { usize::MAX } else { SHORT };
            let models: Vec<Value> = found
                .iter()
                .take(some)
                .map(|m| {
                    let options = match m.efforts.is_empty() {
                        true => json!([]),
                        false => json!([{
                            "id": "effort", "values": m.efforts, "default": m.default_effort,
                        }]),
                    };
                    json!({ "model": m.id, "name": m.name, "default": m.is_default, "options": options })
                })
                .collect();
            json!({
                "providerInstanceId": p.id, "name": p.name, "version": p.version,
                "ready": p.ready, "message": p.message, "models": models,
                "moreModels": found.len().saturating_sub(models.len()),
            })
        })
        .collect();
    let modes = Permission::ALL.into_iter();
    let modes: Vec<&str> = modes
        .filter(|p| *p <= about.settings.permission)
        .map(Permission::id)
        .collect();
    Ok(json!({
        "providers": providers,
        "runtimeModes": modes,
        "interactionModes": ["default", "plan"],
        "inherited": {
            "model": about.settings.model, "options": { "effort": about.settings.effort },
            "runtimeMode": about.settings.permission.id(),
            "interactionMode": if about.settings.plan { "plan" } else { "default" },
        },
    })
    .into())
}

/// The model, modes and project that a new thread is asked to have.
pub(super) fn wanted(call: &Call, args: &Args) -> Result<NewThread> {
    let target = args.inside("target").or(args.inside("modelSelection"));
    let options = target.as_ref().and_then(|t| t.inside("options"));
    let named = |name: &str| target.as_ref().and_then(|t| t.text(name));
    let provider = ["providerInstanceId", "instanceId", "driverKind"];
    let provider = provider.iter().find_map(|n| named(n));
    let model = chosen(&call.host, provider, named("model"), options.as_ref())?;
    let permission = match args.text("runtimeMode").as_deref() {
        None | Some("inherit") => None,
        Some(id) => match Permission::from_id(id) {
            Some(permission) => Some(permission),
            None => return fail("invalidInput", format!("There is no runtimeMode {id}.")),
        },
    };
    let plan = match args.text("interactionMode").as_deref() {
        None | Some("inherit") => None,
        Some(mode) => Some(mode == "plan"),
    };
    Ok(NewThread {
        title: args.text("title"),
        model: model.model,
        effort: model.effort,
        permission,
        plan,
        project_id: named("projectId").or(args.text("projectId")),
        ..NewThread::default()
    })
}

async fn start(call: &Call) -> Done {
    let args = &call.args;
    let task = args.needed("task")?;
    let content = match args.text("role").as_deref() {
        None | Some("general") => task,
        Some(role) => format!("Act as the {role} sub-agent for this task.\n\n{task}"),
    };
    let waits = args.text("mode").as_deref() == Some("wait");
    let spot = match args.text("isolation").as_deref() {
        Some("worktree") => {
            let work = call.about().await?.work;
            let base = call.host.git.run(&work, &["rev-parse", "HEAD"]).await;
            Spot::Worktree { base: base.ok() }
        }
        _ => Spot::Here,
    };
    let thread_id = call.id("thread");
    let new = NewThread {
        thread_id: thread_id.clone(),
        message_id: call.id("message"),
        content,
        spot,
        // Who waits here need not be told as well.
        quiet: waits,
        ..wanted(call, args)?
    };
    let started = call.ask(Ask::Start(new)).await?;
    if waits {
        let limit = args.within(45_000, 45_000);
        let waited = Waited {
            limit,
            children: true,
            ..Waited::default()
        };
        let (how, ended) = wait(call, &thread_id, &waited).await?;
        if ended {
            return Ok(call.seen(self::task(&how)).into());
        }
        let hears = Ask::Hear {
            thread_id: thread_id.clone(),
        };
        call.ask(hears).await?;
        // It may have ended just before.
        let how = call.ask(Ask::Status { thread_id }).await?;
        return Ok(call.seen(self::task(&how)).into());
    }
    Ok(call.seen(self::task(&started)).into())
}

pub(super) fn active(how: &Value) -> bool {
    matches!(
        how["status"].as_str(),
        Some("queued" | "running" | "waiting")
    )
}

/// A thread that works for this one, as a task.
pub(super) fn task(how: &Value) -> Value {
    let id = &how["threadId"];
    let state = match (how["status"].as_str(), how["workingChildren"].as_u64()) {
        (Some("waiting"), _) => "waiting_for_user",
        _ if active(how) => "working",
        (_, Some(1..)) => "waiting_for_children",
        _ => "result_available",
    };
    let mut task = json!({
        "taskId": id, "childThreadId": id, "threadId": id, "projectId": how["projectId"],
        "title": how["title"], "status": how["status"], "workState": state,
        "model": how["model"], "branch": how["branch"], "worktreePath": how["worktreePath"],
    });
    match state {
        "result_available" => task["summary"] = how["summary"].clone(),
        _ => task["next"] = json!(WAKES),
    }
    task
}
