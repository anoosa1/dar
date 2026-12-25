//! What a program on a PC may do, such as the app `aagent`: see and use the threads of that PC,
//! as their owner. The PC's runner passes it on, so nothing else has to sign in.

use super::*;
use crate::agent::agent_operation;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NewThread {
    id: String,
    folder: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Rename {
    thread_id: String,
    title: String,
}

/// Runs one operation; `document` also names the runner.
pub(super) fn operation(ctx: &ReducerContext, operation: &str, document: &str) -> Res<Value> {
    let runner: Info = parse(document)?;
    let runner = ctx
        .db
        .agent_runners()
        .id()
        .find(runner.runner_id)
        .ok_or("notFound")?;
    let owner = runner.owner_id.as_str();
    let of_agent = |operation: &str, document: Value| {
        let map = document.as_object().cloned().unwrap_or_default();
        agent_operation(ctx, owner, operation, &map, &|_| false, "")
    };
    match operation {
        "threads" => Ok(threads(ctx, &runner)),
        "newThread" => {
            let p: NewThread = parse(document)?;
            let source = format!("{}:{}", runner.id, p.folder);
            let known = ctx
                .db
                .agent_projects()
                .owner_id()
                .filter(owner)
                .find(|x| x.source_type == PC_SOURCE && x.source_ref == source);
            let project_id = match known {
                Some(project) => project.id,
                None => {
                    let id = crate::unused_uuid(ctx);
                    let name = p.folder.rsplit('/').find(|n| !n.is_empty());
                    let name: String = name.unwrap_or("/").chars().take(100).collect();
                    of_agent(
                        "createProject",
                        json!({ "id": id, "name": name, "sourceType": PC_SOURCE, "sourceRef": source }),
                    )?;
                    id
                }
            };
            of_agent(
                "createThread",
                json!({ "id": p.id, "projectId": project_id }),
            )?;
            Ok(own_thread(ctx, owner, &p.id)?.result(ctx, Vec::new()))
        }
        "rename" => {
            let p: Rename = parse(document)?;
            runner_thread(ctx, &runner.id, &p.thread_id)?;
            of_agent(
                "renameThread",
                json!({ "threadId": p.thread_id, "title": p.title }),
            )?;
            Ok(own_thread(ctx, owner, &p.thread_id)?.result(ctx, Vec::new()))
        }
        "open" | "entries" | "send" | "queue" | "configure" | "waiting" => {
            let p: ThreadId = parse(document)?;
            runner_thread(ctx, &runner.id, &p.thread_id)?;
            page_operation(ctx, owner, operation, document)
        }
        _ => fail("invalidInput"),
    }
}

/// The projects in folders of this PC, and their threads, the newest first.
fn threads(ctx: &ReducerContext, runner: &AgentRunner) -> Value {
    let mut projects = Vec::new();
    let mut items = Vec::new();
    for project in ctx
        .db
        .agent_projects()
        .owner_id()
        .filter(runner.owner_id.as_str())
    {
        let folder = match split_source(&project.source_ref) {
            Some((id, folder)) if project.source_type == PC_SOURCE && id == runner.id => folder,
            _ => continue,
        };
        projects.push(json!({ "id": project.id, "name": project.name, "folder": folder }));
        for t in ctx
            .db
            .agent_threads()
            .project_id()
            .filter(project.id.as_str())
        {
            let row = ctx.db.agent_pc_threads().thread_id().find(t.id.clone());
            let state: ThreadState = row
                .and_then(|r| parse(&r.document).ok())
                .unwrap_or_default();
            items.push(json!({
                "id": t.id, "projectId": t.project_id, "title": t.title, "revision": t.revision,
                "modifiedAt": t.modified_at, "status": state.status, "outcome": state.outcome,
                "sideOf": state.side_of.map(|s| s.thread_id), "childOf": state.child_of,
            }));
        }
    }
    let name = |v: &Value| crate::text_of(v.get("name"));
    projects.sort_by(|a, b| crate::locale_compare(&name(a), &name(b)));
    let at = |v: &Value| v["modifiedAt"].as_f64().unwrap_or_default();
    items.sort_by(|a, b| at(b).total_cmp(&at(a)));
    json!({ "projects": projects, "threads": items })
}
