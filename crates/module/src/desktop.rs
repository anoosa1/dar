//! The first manifest page starts an owner's journal. Pages use the Files index,
//! never an offset. Replaying from that first cursor repairs concurrent moves.
use crate::files::{self, Unlock};
use crate::scopes::{password_allows, password_grants};
use crate::tables::*;
use crate::{Res, fail, run_json, service, window_of};
use serde_json::{Value, json};
use spacetimedb::{ProcedureContext, ReducerContext, Table};

const RETAIN: u64 = 8192;

pub fn reset(ctx: &ReducerContext, owner: &str) {
    if let Some(mut h) = ctx.db.desktop_heads().owner().find(owner.to_owned()) {
        h.epoch = crate::unused_uuid(ctx);
        h.floor = h.sequence;
        ctx.db.desktop_heads().owner().update(h);
    }
}

fn entry(e: &FileEntry) -> Value {
    json!({"id":e.id, "parentId":e.parent_id, "name":e.name, "kind":e.kind,
        "revision":e.revision,"blobId":e.blob_id,"size":e.size as u64,
        "mediaType":e.media_type,"modifiedAt":e.modified_at as u64})
}

// The journal is private. Never emit a name or hash without checking the
// current ancestry, including for entries changed between two feed pages.
pub(crate) fn visible(ctx: &ReducerContext, owner: &str, e: &FileEntry) -> bool {
    if e.owner_id != owner
        || files::access(ctx, e, owner, Unlock::Nobody).is_none()
        || files::find_key(ctx, &files::key(owner, "", ".git")).is_some()
    {
        return false;
    }
    let mut node = e.clone();
    loop {
        if node.name.eq_ignore_ascii_case(".git")
            || (node.kind == "folder"
                && files::find_key(ctx, &files::key(owner, &node.id, ".git")).is_some())
            || ctx.db.native_repos().id().find(node.id.clone()).is_some()
            || ctx
                .db
                .mail_accounts()
                .owner_id()
                .filter(owner)
                .any(|a| a.folder_id == node.id)
            || ctx
                .db
                .mail_mailboxes()
                .folder_id()
                .filter(node.id.as_str())
                .next()
                .is_some()
            || ctx
                .db
                .mail_messages()
                .file_id()
                .filter(node.id.as_str())
                .next()
                .is_some()
        {
            return false;
        }
        if node.parent_id.is_empty() {
            return true;
        }
        let Some(parent) = ctx.db.file_entries().id().find(node.parent_id) else {
            return false;
        };
        node = parent;
    }
}

// Moving a hidden folder back into view can expose children without
// individual child updates. Ordinary folder moves only need one journal row.
pub fn before_move(ctx: &ReducerContext, e: &FileEntry) {
    if ctx
        .db
        .desktop_heads()
        .owner()
        .find(e.owner_id.clone())
        .is_some()
        && !visible(ctx, &e.owner_id, e)
    {
        reset(ctx, &e.owner_id);
    }
}

pub fn changed(ctx: &ReducerContext, owner: &str, id: &str, action: &str) {
    let Some(mut h) = ctx.db.desktop_heads().owner().find(owner.to_owned()) else {
        return;
    };
    let Some(e) = ctx.db.file_entries().id().find(id.to_owned()) else {
        // Permanent removal is only possible from trash or Locked.
        return;
    };
    if e.name.eq_ignore_ascii_case(".git") {
        reset(ctx, owner);
        return;
    }
    let mut live = e.clone();
    live.trashed = false;
    if !visible(ctx, owner, &live) {
        if matches!(action, "renamed" | "moved") {
            reset(ctx, owner);
        }
        return;
    }
    if e.kind == "folder" && action == "restored" {
        // A previously hidden subtree can become visible in one mutation.
        reset(ctx, owner);
        h = head(ctx, owner);
    }
    h.sequence += 1;
    let key = |seq| format!("{owner}/{seq}");
    ctx.db.desktop_changes().insert(DesktopChange {
        key: key(h.sequence),
        file_id: id.into(),
        action: action.into(),
        entry: entry(&e).to_string(),
    });
    if h.sequence > RETAIN {
        ctx.db
            .desktop_changes()
            .key()
            .delete(key(h.sequence - RETAIN));
        h.floor = h.floor.max(h.sequence - RETAIN);
    }
    ctx.db.desktop_heads().owner().update(h);
}

fn head(ctx: &ReducerContext, owner: &str) -> DesktopHead {
    ctx.db
        .desktop_heads()
        .owner()
        .find(owner.to_owned())
        .unwrap_or_else(|| {
            ctx.db.desktop_heads().insert(DesktopHead {
                owner: owner.into(),
                epoch: crate::unused_uuid(ctx),
                sequence: 0,
                floor: 0,
                writes: 0,
            })
        })
}

fn page(ctx: &ReducerContext, owner: &str, op: &str, p: &Value) -> Res<Value> {
    let h = head(ctx, owner);
    let limit = p["limit"].as_u64().unwrap_or(256).clamp(1, 512) as usize;
    let start = p["cursor"].as_str().unwrap_or_default();
    let after = p["after"].as_str().unwrap_or_default();
    let cursor = |n| format!("{}:{n}", h.epoch);
    let sequence = if op == "manifest" && after.is_empty() && start.is_empty() {
        h.sequence
    } else {
        let Some(seq) = start
            .split_once(':')
            .filter(|(epoch, _)| *epoch == h.epoch)
            .and_then(|(_, n)| n.parse::<u64>().ok())
            .filter(|n| (h.floor..=h.sequence).contains(n))
        else {
            return Ok(json!({"reset":true}));
        };
        seq
    };
    let mut items = Vec::new();
    if op == "manifest" {
        let prefix = format!("{owner}/");
        if !after.is_empty() && !after.starts_with(&prefix) {
            return fail("invalidInput");
        }
        let (lo, hi) = window_of(&prefix, (!after.is_empty()).then_some(after));
        let mut next = String::new();
        for (i, e) in ctx
            .db
            .file_entries()
            .list_key()
            .filter((
                lo.as_ref().map(String::as_str),
                hi.as_ref().map(String::as_str),
            ))
            .filter(|e| visible(ctx, owner, e))
            .take(limit)
            .enumerate()
        {
            if i + 1 == limit {
                next = e.list_key.clone();
            }
            items.push(entry(&e));
        }
        // Index keys can contain private names. Do not expose a hidden row's key.
        return Ok(json!({"cursor":cursor(sequence),"items":items,"next":next}));
    }
    let end = h.sequence.min(sequence + limit as u64);
    for n in sequence + 1..=end {
        let Some(c) = ctx.db.desktop_changes().key().find(format!("{owner}/{n}")) else {
            return Ok(json!({"reset":true}));
        };
        let current = ctx.db.file_entries().id().find(c.file_id.clone());
        if c.action == "trashed" {
            items.push(json!({"sequence":n,"action":"trashed","id":c.file_id}));
        } else if current.is_some_and(|e| visible(ctx, owner, &e)) {
            let row: Value = serde_json::from_str(&c.entry).map_err(|_| "contentUnavailable")?;
            items.push(json!({"sequence":n,"action":c.action,"entry":row}));
        }
    }
    Ok(json!({"cursor":cursor(end),"items":items,"more":end<h.sequence}))
}

fn owned(ctx: &ReducerContext, owner: &str, id: &str) -> Res<FileEntry> {
    ctx.db
        .file_entries()
        .id()
        .find(id.to_owned())
        .filter(|e| visible(ctx, owner, e))
        .ok_or_else(|| "notFound".into())
}

// Validate once before accepting bytes and again in the publishing transaction.
// Only the runtime can call "publish", after hashing the staged data itself.
fn mutate(ctx: &ReducerContext, owner: &str, p: &Value, preflight: bool) -> Res<Value> {
    let field = |key: &str| p[key].as_str().ok_or("invalidInput");
    let action = field("action")?;
    if preflight && action != "put" {
        return fail("invalidInput");
    }
    let id = field("id")?;
    let retry = field("retryId")?;
    crate::opaque_id(id)?;
    crate::opaque_id(retry)?;
    let key = format!("{owner}/{retry}");
    let h = head(ctx, owner);
    if p["epoch"] != h.epoch {
        return fail("conflict");
    }
    if let Some(saved) = ctx.db.desktop_retries().key().find(key.clone()) {
        if saved.request != p.to_string() {
            return fail("conflict");
        }
        return Ok(json!({"id":id,"revision":saved.revision,"replayed":true}));
    }
    let revision = p["revision"]
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .ok_or("invalidInput")?;
    let old = if revision != 0 {
        let e = owned(ctx, owner, id)?;
        files::check_revision(&e, revision)?;
        Some(e)
    } else {
        None
    };
    let parent = p["parentId"].as_str().unwrap_or_default();
    let name = p["name"].as_str().unwrap_or_default();
    if parent.is_empty() && files::find_key(ctx, &files::key(owner, "", ".git")).is_some() {
        return fail("forbidden");
    }
    if !parent.is_empty() && !owned(ctx, owner, parent)?.kind.eq("folder") {
        return fail("invalidInput");
    }
    if action != "trash" && (crate::name_of(name)? != name || name.eq_ignore_ascii_case(".git")) {
        return fail("invalidName");
    }
    match action {
        "put" => {
            crate::conversion::unreserved(ctx, id)?;
            if revision == 0
                && (ctx.db.file_entries().id().find(id.to_owned()).is_some()
                    || files::find_key(ctx, &files::key(owner, parent, name)).is_some())
            {
                return fail("conflict");
            }
            let size = p["size"].as_u64().ok_or("invalidInput")? as f64;
            let blob = field("blobId")?;
            if !crate::blobs::is_blob_id(blob)
                || size > files::MAX_FILE_BYTES
                || old
                    .as_ref()
                    .is_some_and(|e| e.parent_id != parent || e.name != name || e.kind != "file")
            {
                return fail("conflict");
            }
            if !files::fits_quota(&files::meter(ctx, owner), size) {
                return fail("quotaExceeded");
            }
            if preflight {
                return Ok(json!({"ready":true}));
            }
            let upload = crate::unused_uuid(ctx);
            files::begin_upload_for(
                ctx,
                owner,
                &key,
                &upload,
                id,
                parent,
                name,
                size,
                field("mediaType")?,
                revision,
                Unlock::Nobody,
            )?;
            files::finish_upload_for(ctx, owner, &key, &upload, blob, Unlock::Nobody, 0.)?;
        }
        "replace" if revision > 0 => {
            // An editor flushed a temporary file and renamed it over an
            // existing document. Retain the destination ID and its history.
            let src = owned(ctx, owner, field("sourceId")?)?;
            let dst = old.as_ref().ok_or("notFound")?;
            if src.id == id
                || src.kind != "file"
                || dst.kind != "file"
                || p["sourceRevision"] != src.revision
                || dst.parent_id != parent
                || dst.name != name
            {
                return fail("conflict");
            }
            let upload = crate::unused_uuid(ctx);
            files::begin_upload_for(
                ctx,
                owner,
                &key,
                &upload,
                id,
                parent,
                name,
                src.size,
                &dst.media_type,
                revision,
                Unlock::Nobody,
            )?;
            files::finish_upload_for(ctx, owner, &key, &upload, &src.blob_id, Unlock::Nobody, 0.)?;
            files::trash_for(ctx, owner, &src.id, src.revision, Unlock::Nobody)?;
        }
        "mkdir" if revision == 0 => {
            files::create_folder_for(ctx, owner, id, parent, name, Unlock::Nobody)?
        }
        "move" if revision > 0 => {
            files::move_for(ctx, owner, id, parent, revision, Some(name), Unlock::Nobody)?
        }
        "trash" if revision > 0 => {
            if old.as_ref().is_some_and(|e| e.kind == "folder")
                && !files::children(ctx, owner, id).is_empty()
            {
                return fail("conflict");
            }
            files::trash_for(ctx, owner, id, revision, Unlock::Nobody)?;
        }
        _ => return fail("invalidInput"),
    }
    let mut h = head(ctx, owner);
    h.writes += 1;
    let slot = format!("{owner}/{}", h.writes % RETAIN);
    ctx.db.desktop_heads().owner().update(h);
    ctx.db.desktop_retries().slot().delete(slot.clone());
    ctx.db.desktop_retries().insert(DesktopRetry {
        slot,
        key,
        request: p.to_string(),
        revision: revision + 1,
    });
    Ok(json!({"id":id,"revision":revision+1}))
}

#[spacetimedb::procedure]
pub fn service_desktop(
    ctx: &mut ProcedureContext,
    username: String,
    digest: String,
    operation: String,
    request: String,
) -> String {
    run_json(ctx, |tx| {
        service(tx)?;
        let (pw, user) = crate::auth::protocol_password(tx, Some(&username), &digest)?;
        if !password_allows(&pw.scope, "files", "read")
            || password_grants(&pw.scope)
                .iter()
                .any(|g| !g.starts_with("files:"))
        {
            return fail("forbidden");
        }
        let p: Value = serde_json::from_str(&request).map_err(|_| "invalidInput")?;
        let owner = &user.id;
        let write = password_allows(&pw.scope, "files", "write");
        if operation == "profile" {
            // Files keys are case-insensitive, while the local pin path is not.
            let mut notes = crate::folders::notes_folder_parts(tx, owner);
            let mut parent = String::new();
            for part in &mut notes {
                let Some(e) = files::find_key(tx, &files::key(owner, &parent, part)) else {
                    break;
                };
                if !visible(tx, owner, &e) || e.kind != "folder" {
                    return Ok(json!({"accountId":owner,"write":write,"notesFolder":null}));
                }
                *part = e.name;
                parent = e.id;
            }
            return Ok(json!({"accountId":owner,"write":write,"notesFolder":notes.join("/")}));
        }
        if p["accountId"] != *owner {
            return fail("forbidden");
        }
        match operation.as_str() {
            "checkWrite" | "publish" if write => mutate(tx, owner, &p, operation == "checkWrite"),
            "checkWrite" | "publish" => fail("forbidden"),
            "manifest" | "changes" => page(tx, owner, &operation, &p),
            "content" => {
                let e = tx
                    .db
                    .file_entries()
                    .id()
                    .find(p["id"].as_str().ok_or("invalidInput")?.to_owned())
                    .filter(|e| e.kind == "file" && visible(tx, owner, e))
                    .ok_or("notFound")?;
                if p["revision"] != e.revision || p["blobId"] != e.blob_id {
                    return fail("conflict");
                }
                Ok(entry(&e))
            }
            _ => fail("invalidInput"),
        }
    })
}
