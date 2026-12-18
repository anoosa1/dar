//! Native Git uses the Files folder as the access boundary. The runtime proves
//! reachability in Git. This transaction log owns reservations and tracker effects.
use crate::files::{Role, Unlock};
use crate::history::{self, HistoryFiles};
use crate::tables::*;
use crate::{Res, fail, now, run_json, service};
use serde_json::{Map, Value, json};
use spacetimedb::{ProcedureContext, ReducerContext, Table};
use std::collections::BTreeMap;

type Refs = BTreeMap<String, String>;
type Doc = Map<String, Value>;

pub fn refs(repo: &NativeRepo) -> Res<Refs> {
    serde_json::from_str(&repo.refs).map_err(|_| "contentUnavailable".into())
}

fn valid_refs(refs: &Refs) -> bool {
    refs.iter().all(|(name, sha)| {
        crate::git::valid_sha(sha)
            && sha != &"0".repeat(40)
            && (crate::git::valid_ref(name) || name == &format!("refs/dar/keep/{sha}"))
    })
}

/// A move, trash or change of access on an ancestor affects publication too.
pub fn idle(ctx: &ReducerContext, id: &str) -> Res<()> {
    for pending in ctx.db.native_writes().iter() {
        let mut current = pending.id;
        for _ in 0..128 {
            if current == id {
                return fail("conflict");
            }
            let Some(entry) = ctx.db.file_entries().id().find(current) else {
                break;
            };
            current = entry.parent_id;
            if current.is_empty() {
                break;
            }
        }
    }
    Ok(())
}

pub fn create(ctx: &ReducerContext, files: &HistoryFiles, p: &Doc) -> Res<Value> {
    let id = history::id(p.get("folderId"))?;
    let generation = history::id(p.get("generation"))?;
    let parent = p
        .get("parentId")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let name = p
        .get("name")
        .and_then(Value::as_str)
        .ok_or("invalidInput")?;
    if history::containing_repo(ctx, parent).is_some()
        || ctx.db.file_entries().id().find(id.clone()).is_some()
        || crate::files::destination(ctx, parent, files.user_id, files.unlock)? != files.user_id
    {
        return fail("forbidden");
    }
    crate::files::create_folder_for(ctx, files.user_id, &id, parent, name, files.unlock)?;
    history::history_operation(
        ctx,
        files,
        files.user_id,
        "",
        "track",
        &json!({"folderId":id}).as_object().unwrap().clone(),
    )?;
    ctx.db.native_repos().insert(NativeRepo {
        id: id.clone(),
        generation,
        refs: "{}".into(),
        used: 0.0,
        completed: String::new(),
    });
    crate::desktop::reset(ctx, files.user_id);
    Ok(json!({"id":id, "storage":"native"}))
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Plan {
    generation: String,
    revision: u32,
    before: Refs,
    after: Refs,
    used: u64,
    ancestors: Vec<(String, String)>,
    #[serde(default)]
    agent: bool,
}

fn pulls(ctx: &ReducerContext, id: &str) -> Value {
    Value::Array(
        ctx.db
            .git_issues()
            .repo_id()
            .filter(id)
            .filter(|i| i.kind == "pull")
            .map(|i| {
                json!({"base":i.base,"head":i.head,"open":i.state=="open",
            "tips":[i.base_sha,i.head_sha,i.merged_sha]})
            })
            .collect(),
    )
}

pub fn operation(
    ctx: &ReducerContext,
    files: &HistoryFiles,
    native: NativeRepo,
    operation: &str,
    p: &Doc,
) -> Res<Value> {
    let (root, role) = history::folder_of(ctx, files, p.get("folderId"), operation != "state")?;
    let repo = ctx
        .db
        .file_repos()
        .id()
        .find(root.id.clone())
        .ok_or("notFound")?;
    let pending = ctx.db.native_writes().id().find(root.id.clone());
    if operation == "nativePublish" {
        let op = pending.ok_or("conflict")?;
        if op.actor != files.user_id || Some(&json!(op.operation_id)) != p.get("operationId") {
            return fail("forbidden");
        }
        let plan: Plan = serde_json::from_str(&op.plan).map_err(|_| "contentUnavailable")?;
        if plan.agent {
            for (name, tip) in &plan.after {
                if let Some(id) = name.strip_prefix("refs/heads/agent/")
                    && plan.before.get(name) != Some(tip)
                {
                    if !crate::app_settings::app_enabled(ctx, "agent") {
                        return fail("forbidden");
                    }
                    let thread = history::agent_thread(ctx, files.user_id, Some(&json!(id)), &root.id)?;
                    if ctx.db.agent_runs().thread_id().filter(thread.id.as_str())
                        .any(|run| crate::agent::active_run(&run.status))
                    {
                        return fail("conflict");
                    }
                }
            }
        }
        // Access is checked in this transaction, serialized with revocation.
        // The durable reservation already holds both maps. Git records the decision.
        return Ok(json!(true));
    }
    if pending.is_some() {
        return fail("contentUnavailable");
    }
    let mut before = refs(&native)?;
    if operation == "state" {
        let main = before.remove("refs/heads/main");
        let mut state = json!({"folderId":root.id, "name":root.name, "actor":files.user_id,
            "role":crate::git::role_name(role), "storage":"native", "nativeGeneration":native.generation,
            "generation":repo.created_at,"revision":repo.revision,"modifiedAt":repo.modified_at,
            "main":main, "base":null,"pending":[],"used":native.used as u64,
            "refs":before.iter().map(|(name,sha)|json!({"name":name,"sha":sha})).collect::<Vec<_>>()});
        if p.contains_key("summary") {
            state["repository"] = crate::git::repository(ctx, &repo, &root, role);
            state["repository"]["agentBranches"] = json!(
                before
                    .keys()
                    .filter(|name| name.starts_with("refs/heads/agent/"))
                    .count()
            );
            state["dirty"] = json!(0);
            state["size"] = json!(native.used as u64);
        }
        if p.get("writing") == Some(&json!(true)) && role != Role::Read {
            state["pulls"] = pulls(ctx, &repo.id);
        }
        return Ok(state);
    }
    if operation != "nativeBegin" {
        return fail("forbidden");
    }
    let operation_id = history::id(p.get("operationId"))?;
    let value = p.get("plan").ok_or("invalidInput")?;
    let plan: Plan = serde_json::from_value(value.clone()).map_err(|_| "invalidInput")?;
    if plan.generation != native.generation
        || plan.revision != repo.revision
        // A concurrently opened or retargeted PR changes the ancestry proofs.
        || p.get("pulls") != Some(&pulls(ctx,&repo.id))
        || plan.before != before
        || plan.after == before
        || plan.used > 9_007_199_254_740_991
        || !valid_refs(&plan.after)
    {
        return fail("conflict");
    }
    for name in before.keys().chain(plan.after.keys()) {
        if before.get(name) == plan.after.get(name) {
            continue;
        }
        if name == "refs/heads/main" && !plan.after.contains_key(name)
            || name.starts_with("refs/heads/agent/") && !plan.agent
            || name.starts_with("refs/dar/") && before.contains_key(name)
        {
            return fail("forbidden");
        }
    }
    let meter = ctx
        .db
        .usage()
        .user_id()
        .find(repo.owner_id.clone())
        .ok_or("notFound")?;
    let reserved = (plan.used as f64 - native.used).max(0.0);
    if reserved > 0.0 && !files.fits_quota(&meter, reserved) {
        return fail("quotaExceeded");
    }
    ctx.db.usage().user_id().update(Usage {
        reserved: meter.reserved + reserved,
        ..meter
    });
    ctx.db.native_writes().insert(NativeWrite {
        id: root.id,
        operation_id,
        actor: files.user_id.into(),
        reserved,
        plan: value.to_string(),
    });
    Ok(json!(true))
}

fn resolve(ctx: &ReducerContext, id: String, operation_id: String, commit: bool) -> Res<Value> {
    let native = ctx
        .db
        .native_repos()
        .id()
        .find(id.clone())
        .ok_or("notFound")?;
    if native.completed == operation_id && commit {
        return Ok(json!(true));
    }
    let op = ctx
        .db
        .native_writes()
        .id()
        .find(id.clone())
        .ok_or("conflict")?;
    if op.operation_id != operation_id {
        return fail("conflict");
    }
    let repo = ctx
        .db
        .file_repos()
        .id()
        .find(id.clone())
        .ok_or("conflict")?;
    let meter = ctx
        .db
        .usage()
        .user_id()
        .find(repo.owner_id.clone())
        .ok_or("conflict")?;
    let mut used = meter.used;
    if commit {
        let plan: Plan = serde_json::from_str(&op.plan).map_err(|_| "contentUnavailable")?;
        if plan.generation != native.generation
            || plan.before != refs(&native)?
            || plan.revision != repo.revision
        {
            return fail("conflict");
        }
        let tip = |name: &str, after: bool| {
            let map = if after { &plan.after } else { &plan.before };
            map.get(&format!("refs/heads/{name}")).cloned()
        };
        let files = HistoryFiles {
            user_id: &op.actor,
            unlock: Unlock::Caller,
        };
        crate::tracker::pulls_after_push(ctx, &files, &repo, &op.actor, &tip, &|a, b| {
            a == b || plan.ancestors.iter().any(|(x, y)| x == a && y == b)
        })?;
        crate::conversion::written(ctx, &id);
        used += plan.used as f64 - native.used;
        ctx.db.native_repos().id().update(NativeRepo {
            completed: operation_id,
            refs: serde_json::to_string(&plan.after).map_err(|_| "internal")?,
            used: plan.used as f64,
            ..native
        });
        ctx.db.file_repos().id().update(FileRepo {
            revision: repo.revision + 1,
            modified_at: now(ctx),
            ..repo
        });
        ctx.db.activity().insert(Activity {
            id: crate::unused_uuid(ctx),
            owner_id: meter.user_id.clone(),
            file_id: id.clone(),
            action: "modified".into(),
            at: now(ctx),
        });
    }
    ctx.db.usage().user_id().update(Usage {
        used,
        reserved: meter.reserved - op.reserved,
        ..meter
    });
    ctx.db.native_writes().id().delete(id);
    Ok(json!(true))
}

/// The operator verifies each bundle against this index before restoring the database.
pub fn restore(ctx: &ReducerContext, row: NativeRepo) -> Res<()> {
    let repo = ctx
        .db
        .file_repos()
        .id()
        .find(row.id.clone())
        .ok_or("invalidInput")?;
    let index = refs(&row)?;
    crate::opaque_id(&row.generation)?;
    if !repo.head_id.is_empty()
        || repo.sequence != 0
        || !valid_refs(&index)
        || row.used.fract() != 0.0
        || !(0.0..=9_007_199_254_740_991.0).contains(&row.used)
        || index.is_empty() != (row.used == 0.0)
        || !crate::files::children(ctx, &repo.owner_id, &row.id).is_empty()
        || ctx.db.native_repos().id().find(row.id.clone()).is_some()
        || ctx
            .db
            .file_git_objects()
            .repo_id()
            .filter(row.id.as_str())
            .next()
            .is_some()
        || ctx
            .db
            .file_git_blobs()
            .repo_id()
            .filter(row.id.as_str())
            .next()
            .is_some()
        || ctx
            .db
            .file_git_refs()
            .repo_id()
            .filter(row.id.as_str())
            .next()
            .is_some()
        || ctx
            .db
            .file_changesets()
            .repo_id()
            .filter(row.id.as_str())
            .next()
            .is_some()
        || ctx
            .db
            .file_trees()
            .repo_id()
            .filter(row.id.as_str())
            .next()
            .is_some()
        || ctx
            .db
            .file_branches()
            .repo_id()
            .filter(row.id.as_str())
            .next()
            .is_some()
    {
        return fail("invalidInput");
    }
    let meter = ctx
        .db
        .usage()
        .user_id()
        .find(repo.owner_id)
        .ok_or("invalidInput")?;
    ctx.db.usage().user_id().update(Usage {
        used: meter.used + row.used,
        ..meter
    });
    ctx.db.native_repos().insert(row);
    Ok(())
}

#[spacetimedb::procedure]
pub fn service_native_git(
    ctx: &mut ProcedureContext,
    operation: String,
    document: String,
) -> String {
    run_json(ctx, |tx| {
        service(tx)?;
        let args: Value = serde_json::from_str(&document).map_err(|_| "invalidInput")?;
        match operation.as_str() {
            "convert" => crate::conversion::operator(tx, &args),
            "pending" => Ok(json!(tx.db.native_writes().iter().collect::<Vec<_>>())),
            "inventory" => Ok(json!(tx.db.native_repos().iter().collect::<Vec<_>>())),
            "reconcile" => {
                let id = history::id(args.get("folderId"))?;
                let row = tx
                    .db
                    .native_repos()
                    .id()
                    .find(id.clone())
                    .ok_or("notFound")?;
                let repo = tx.db.file_repos().id().find(id.clone()).ok_or("notFound")?;
                if args["generation"] != row.generation
                    || args["refs"] != row.refs
                    || tx.db.native_writes().id().find(id).is_some()
                {
                    return fail("conflict");
                }
                let used = args["used"]
                    .as_u64()
                    .filter(|n| *n <= 9_007_199_254_740_991)
                    .ok_or("invalidInput")? as f64;
                let meter = tx
                    .db
                    .usage()
                    .user_id()
                    .find(repo.owner_id)
                    .ok_or("notFound")?;
                tx.db.usage().user_id().update(Usage {
                    used: meter.used + used - row.used,
                    ..meter
                });
                tx.db.native_repos().id().update(NativeRepo { used, ..row });
                Ok(json!(true))
            }
            "finish" | "cancel" => resolve(
                tx,
                history::id(args.get("folderId"))?,
                history::id(args.get("operationId"))?,
                operation == "finish",
            ),
            _ => fail("invalidInput"),
        }
    })
}
