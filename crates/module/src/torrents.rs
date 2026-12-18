//! Torrents: BitTorrent transfers into Files. The runtime's torrent worker downloads and seeds;
//! the module keeps each torrent's choices, progress and committed files, and commits finished
//! files into Files as ordinary uploads (versions, quota, activity and Photos indexing included).
//!
//! `revision` versions what the user chooses (selection, options, state) and guards those edits.
//! The worker's updates (`setMetadata`, `checkpoint`, `commitBatch`, `pauseAll`) leave it as it
//! is, so a user's edit never conflicts with background progress; they never change the user's
//! options, and a worker update never moves a paused torrent out of "paused".

use std::collections::HashSet;

use serde_json::{Map, Value, json};
use spacetimedb::{ProcedureContext, ReducerContext, Table};

use crate::app_settings::app_enabled;
use crate::blobs::{is_blob_id, release_blob, store_blob};
use crate::files::{
    MAX_FILE_BYTES, Unlock, begin_upload_for, children, create_folder_for, find_key,
    finish_upload_for, fits_quota, is_locked_root, key, meter, trash_for, writable,
};
use crate::tables::*;
use crate::{
    Res, fail, from_session, name_of, now, opaque_id, row, run_json, service, unused_uuid,
};

/// The most files a torrent may hold.
pub const MAX_TORRENT_FILES: u32 = 20_000;
/// The most files one `commitBatch` call commits.
pub const MAX_COMMIT_BATCH: usize = 50;
/// The default destination under the owner's Files root.
pub const DEFAULT_FOLDER: &str = "downloads";

const STATES: [&str; 7] = [
    "metadata",
    "downloading",
    "committing",
    "seeding",
    "completed",
    "paused",
    "error",
];
/// States the worker is acting on; a restore or `pauseAll` pauses them.
const ACTIVE_STATES: [&str; 4] = ["metadata", "downloading", "committing", "seeding"];
/// States a user may ask for.
const USER_STATES: [&str; 4] = ["paused", "downloading", "seeding", "metadata"];
const MAX_SPEC_LEN: usize = 200_000;
const MAX_DOCUMENT: usize = 512 * 1024;
const MAX_SAFE: f64 = 9_007_199_254_740_991.0;

type Doc = Map<String, Value>;

// ---------- File index sets ----------

/// The selected flags of a spec over `file_count` files. "all" and "none" are the whole set and
/// the empty one ("" is "none"); otherwise comma-separated indices and inclusive ranges, each
/// within `[0, file_count)`, in any order (overlaps allowed). While a magnet's metadata is
/// unknown (`file_count == 0`) only "all" and "none" are valid.
pub fn spec_to_bools(spec: &str, file_count: u32) -> Res<Vec<bool>> {
    if file_count > MAX_TORRENT_FILES || spec.len() > MAX_SPEC_LEN {
        return fail("invalidInput");
    }
    let n = file_count as usize;
    let spec = spec.trim();
    match spec {
        "all" => return Ok(vec![true; n]),
        "none" | "" => return Ok(vec![false; n]),
        _ => {}
    }
    let mut flags = vec![false; n];
    let index = |s: &str| -> Res<u32> {
        let s = s.trim();
        if s.is_empty() || s.len() > 10 || !s.bytes().all(|b| b.is_ascii_digit()) {
            return fail("invalidInput");
        }
        match s.parse::<u32>() {
            Ok(i) if i < file_count => Ok(i),
            _ => fail("invalidInput"),
        }
    };
    for token in spec.split(',') {
        let (start, end) = match token.split_once('-') {
            Some((a, b)) => (index(a)?, index(b)?),
            None => {
                let i = index(token)?;
                (i, i)
            }
        };
        if start > end {
            return fail("invalidInput");
        }
        for flag in &mut flags[start as usize..=end as usize] {
            *flag = true;
        }
    }
    Ok(flags)
}

/// The canonical spec of a set: "all", "none", or sorted disjoint ranges ("0-11,15,20-400").
/// An empty list is "none".
pub fn bools_to_spec(flags: &[bool]) -> String {
    if flags.is_empty() || flags.iter().all(|f| !f) {
        return "none".into();
    }
    if flags.iter().all(|f| *f) {
        return "all".into();
    }
    let mut parts: Vec<String> = Vec::new();
    let mut i = 0;
    while i < flags.len() {
        if !flags[i] {
            i += 1;
            continue;
        }
        let start = i;
        while i + 1 < flags.len() && flags[i + 1] {
            i += 1;
        }
        parts.push(if start == i {
            format!("{start}")
        } else {
            format!("{start}-{i}")
        });
        i += 1;
    }
    parts.join(",")
}

/// A spec in canonical form. With no files yet, "all" stays "all": it selects every file once
/// metadata arrives.
pub fn normalize_spec(spec: &str, file_count: u32) -> Res<String> {
    let flags = spec_to_bools(spec, file_count)?;
    if file_count == 0 {
        return Ok(if spec.trim() == "all" { "all" } else { "none" }.into());
    }
    Ok(bools_to_spec(&flags))
}

/// How many files a spec selects.
pub fn count_spec(spec: &str, file_count: u32) -> Res<u32> {
    Ok(spec_to_bools(spec, file_count)?
        .iter()
        .filter(|f| **f)
        .count() as u32)
}

// ---------- Documents ----------

fn text(doc: &Doc, k: &str) -> Res<Option<String>> {
    match doc.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        _ => fail("invalidInput"),
    }
}

fn text_or(doc: &Doc, k: &str) -> Res<String> {
    Ok(text(doc, k)?.unwrap_or_default())
}

fn required_text(doc: &Doc, k: &str) -> Res<String> {
    text(doc, k)?.ok_or_else(|| "invalidInput".to_owned())
}

fn flag(doc: &Doc, k: &str) -> Res<Option<bool>> {
    match doc.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        _ => fail("invalidInput"),
    }
}

/// A byte count or similar: a whole, non-negative, safe number.
fn amount(doc: &Doc, k: &str) -> Res<Option<f64>> {
    match doc.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => match v.as_f64() {
            Some(f) if f.is_finite() && f >= 0.0 && f.fract() == 0.0 && f <= MAX_SAFE => {
                Ok(Some(f))
            }
            _ => fail("invalidInput"),
        },
    }
}

fn count(doc: &Doc, k: &str) -> Res<Option<u32>> {
    match amount(doc, k)? {
        None => Ok(None),
        Some(f) if f <= u32::MAX as f64 => Ok(Some(f as u32)),
        Some(_) => fail("invalidInput"),
    }
}

fn ratio(doc: &Doc, k: &str) -> Res<Option<f64>> {
    match doc.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => match v.as_f64() {
            Some(f) if f.is_finite() && (0.0..=10_000.0).contains(&f) => Ok(Some(f)),
            _ => fail("invalidInput"),
        },
    }
}

fn is_info_hash(value: &str) -> bool {
    (value.len() == 40 || value.len() == 64)
        && value
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn bounded(value: &str, max_units: usize) -> Res<String> {
    let value = value.trim();
    if value.encode_utf16().count() > max_units || value.chars().any(|c| (c as u32) < 0x20) {
        return fail("invalidInput");
    }
    Ok(value.to_owned())
}

/// A file or folder name from torrent metadata: separators and controls become "_", and an
/// over-long name is shortened. "." and ".." stay invalid.
fn clean_name(raw: &str) -> Res<String> {
    let mut name: String = raw
        .chars()
        .map(|c| {
            if (c as u32) < 0x20 || c == '/' || c == '\\' || c == '\u{7f}' {
                '_'
            } else {
                c
            }
        })
        .collect::<String>()
        .trim()
        .to_owned();
    while name.encode_utf16().count() > 240 {
        name.pop();
    }
    name_of(&name)
}

fn check_revision(t: &Torrent, expected: Option<u32>) -> Res<()> {
    match expected {
        Some(r) if r == t.revision => Ok(()),
        Some(_) => fail("conflict"),
        None => fail("invalidInput"),
    }
}

fn usage_json(u: &Usage) -> Value {
    json!({ "used": u.used, "reserved": u.reserved, "quota": u.quota })
}

// ---------- Folders ----------

/// The path of a folder from its owner's root ("downloads/linux").
fn folder_path(tx: &ReducerContext, entry: &FileEntry) -> String {
    let mut names = vec![entry.name.clone()];
    let mut parent = entry.parent_id.clone();
    for _ in 0..128 {
        if parent.is_empty() {
            break;
        }
        let Some(p) = tx.db.file_entries().id().find(parent) else {
            break;
        };
        names.push(p.name.clone());
        parent = p.parent_id;
    }
    names.reverse();
    names.join("/")
}

/// A writable folder of the user's own, outside the Locked folder and the trash.
fn own_writable_folder(tx: &ReducerContext, id: &str, user_id: &str) -> Res<FileEntry> {
    let entry = writable(tx, id, user_id, Unlock::Nobody)?;
    crate::files::allow_children(tx, id)?;
    if entry.kind != "folder" || entry.trashed || is_locked_root(&entry) {
        return fail("invalidInput");
    }
    if entry.owner_id != user_id {
        return fail("forbidden");
    }
    Ok(entry)
}

/// The destination folder's ID and path: the given folder, or a path under the user's root
/// (default "downloads"), created as needed.
fn resolve_destination(
    tx: &ReducerContext,
    user_id: &str,
    folder_id: &str,
    path: &str,
) -> Res<(String, String)> {
    if !folder_id.is_empty() {
        let entry = own_writable_folder(tx, folder_id, user_id)?;
        return Ok((entry.id.clone(), folder_path(tx, &entry)));
    }
    let path = if path.trim().is_empty() {
        DEFAULT_FOLDER
    } else {
        path
    };
    let parts = crate::folders::photo_folder_parts(path).ok_or("invalidInput")?;
    let parts = parts
        .iter()
        .map(|p| name_of(p))
        .collect::<Res<Vec<String>>>()?;
    let id = crate::folders::own_folder(tx, user_id, &parts, true)?.ok_or("invalidInput")?;
    own_writable_folder(tx, &id, user_id)?;
    Ok((id, parts.join("/")))
}

/// The folder named `name` in `parent_id`, created when missing. A file of that name is passed
/// over for "name (2)" and so on, the same way every batch, so later files join the same folder.
fn child_folder(tx: &ReducerContext, owner_id: &str, parent_id: &str, name: &str) -> Res<String> {
    for n in 1..1000 {
        let candidate = if n == 1 {
            name.to_owned()
        } else {
            format!("{name} ({n})")
        };
        match find_key(tx, &key(owner_id, parent_id, &candidate)) {
            Some(e) if e.kind == "folder" && !e.trashed && !is_locked_root(&e) => {
                own_writable_folder(tx, &e.id, owner_id)?;
                return Ok(e.id);
            }
            Some(_) => continue,
            None => {
                let id = unused_uuid(tx);
                create_folder_for(tx, owner_id, &id, parent_id, &candidate, Unlock::Nobody)?;
                return Ok(id);
            }
        }
    }
    fail("conflict")
}

/// Every file under a folder (bounded), or None when there are too many entries to tell.
fn files_under(tx: &ReducerContext, owner_id: &str, root_id: &str) -> Option<Vec<String>> {
    let mut pending = vec![root_id.to_owned()];
    let mut files = Vec::new();
    let mut seen = 0;
    while let Some(id) = pending.pop() {
        for child in children(tx, owner_id, &id) {
            seen += 1;
            if seen > 25_000 {
                return None;
            }
            if child.trashed {
                continue;
            }
            if child.kind == "folder" {
                pending.push(child.id);
            } else {
                files.push(child.id);
            }
        }
    }
    Some(files)
}

// ---------- Rows ----------

fn owned(tx: &ReducerContext, id: &str, user_id: &str) -> Res<Torrent> {
    tx.db
        .torrents()
        .id()
        .find(id.to_owned())
        .filter(|t| t.owner_id == user_id)
        .ok_or_else(|| "notFound".to_owned())
}

fn committed_files(tx: &ReducerContext, torrent_id: &str) -> Vec<TorrentCommittedFile> {
    let mut rows: Vec<TorrentCommittedFile> = tx
        .db
        .torrent_committed_files()
        .torrent_id()
        .filter(torrent_id)
        .collect();
    rows.sort_by_key(|r| r.file_index);
    rows
}

// Admission runs in the same transaction as changing the selection. Count
// outstanding selections once, excluding published files already in Usage.
fn pending_bytes(tx: &ReducerContext, t: &Torrent) -> Res<f64> {
    if t.selected_bytes == 0.0 || t.committed_count == 0 {
        return Ok(t.selected_bytes);
    }
    let selected = spec_to_bools(&t.selected_spec, t.file_count)?;
    let published: f64 = tx
        .db
        .torrent_committed_files()
        .torrent_id()
        .filter(t.id.as_str())
        .filter(|f| selected.get(f.file_index as usize) == Some(&true))
        .map(|r| r.size)
        .sum();
    Ok((t.selected_bytes - published).max(0.0))
}

fn admit(tx: &ReducerContext, next: &Torrent) -> Res<()> {
    let usage = meter(tx, &next.owner_id);
    if usage.quota == 0.0 {
        return Ok(());
    }
    // This preference only controls the advance estimate. Actual publication
    // always has to reserve quota through Files.
    let guard = tx
        .db
        .pim_preferences()
        .user_id()
        .find(next.owner_id.clone())
        .and_then(|r| serde_json::from_str::<Value>(&r.value).ok())
        .and_then(|p| p["torrentsQuotaGuard"].as_bool())
        .unwrap_or(true);
    if !guard {
        return Ok(());
    }
    let mut needed = pending_bytes(tx, next)?;
    if needed == 0.0 {
        return Ok(());
    }
    for other in tx.db.torrents().owner_id().filter(next.owner_id.as_str()) {
        if other.id != next.id && ACTIVE_STATES.contains(&other.state.as_str()) {
            needed += pending_bytes(tx, &other)?;
        }
    }
    if !fits_quota(&usage, needed) {
        return fail("quotaExceeded");
    }
    Ok(())
}

fn new_torrent_id(tx: &ReducerContext) -> String {
    loop {
        let id = unused_uuid(tx);
        if tx.db.torrents().id().find(id.clone()).is_none() {
            return id;
        }
    }
}

/// Every metainfo and manifest blob a torrent keeps (backups pin them; GC keeps them).
pub fn torrent_blob_ids(tx: &ReducerContext) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut ids = Vec::new();
    for t in tx.db.torrents().iter() {
        for id in [t.metainfo_blob_id, t.manifest_blob_id] {
            if !id.is_empty() && seen.insert(id.clone()) {
                ids.push(id);
            }
        }
    }
    ids
}

/// Whether a torrent still uses this blob as its metainfo or manifest.
pub fn torrent_uses_blob(tx: &ReducerContext, blob_id: &str) -> bool {
    tx.db
        .torrents()
        .metainfo_blob_id()
        .filter(blob_id)
        .next()
        .is_some()
        || tx
            .db
            .torrents()
            .manifest_blob_id()
            .filter(blob_id)
            .next()
            .is_some()
}

// ---------- User operations ----------

fn create(tx: &ReducerContext, user: &Account, doc: &Doc) -> Res<Value> {
    let id = match text(doc, "id")? {
        Some(id) if !id.is_empty() => {
            opaque_id(&id)?;
            if tx.db.torrents().id().find(id.clone()).is_some() {
                return fail("conflict");
            }
            id
        }
        _ => new_torrent_id(tx),
    };
    let info_hash = required_text(doc, "infoHash")?;
    if !is_info_hash(&info_hash) {
        return fail("invalidInput");
    }
    if tx
        .db
        .torrents()
        .info_hash()
        .filter(info_hash.as_str())
        .any(|t| t.owner_id == user.id)
    {
        return fail("alreadyExists");
    }
    let source_kind = required_text(doc, "sourceKind")?;
    let magnet_uri = bounded(&text_or(doc, "magnetUri")?, 8192)?;
    let metainfo_blob_id = text_or(doc, "metainfoBlobId")?;
    let manifest_blob_id = text_or(doc, "manifestBlobId")?;
    match source_kind.as_str() {
        "magnet" if magnet_uri.to_ascii_lowercase().starts_with("magnet:?") => {}
        "metainfo" if !metainfo_blob_id.is_empty() => {}
        _ => return fail("invalidInput"),
    }
    let file_count = count(doc, "fileCount")?.unwrap_or(0);
    if file_count > MAX_TORRENT_FILES {
        return fail("operationTooLarge");
    }
    let state = text(doc, "state")?.unwrap_or_else(|| {
        if file_count == 0 {
            "metadata".into()
        } else {
            "downloading".into()
        }
    });
    if !["metadata", "downloading", "paused"].contains(&state.as_str()) {
        return fail("invalidInput");
    }
    let total_bytes = amount(doc, "totalBytes")?.unwrap_or(0.0);
    let selected_bytes = amount(doc, "selectedBytes")?.unwrap_or(total_bytes);
    if selected_bytes > total_bytes {
        return fail("invalidInput");
    }
    let selected_spec = normalize_spec(
        &text(doc, "selectedSpec")?.unwrap_or_else(|| "all".into()),
        file_count,
    )?;
    let high_priority_spec = normalize_spec(&text_or(doc, "highPrioritySpec")?, file_count)?;
    let selected_count = count_spec(&selected_spec, file_count)?;
    let ratio_limit = ratio(doc, "ratioLimit")?.unwrap_or(0.0);
    let seed_minutes_limit = count(doc, "seedMinutesLimit")?.unwrap_or(0);
    let name = bounded(&text_or(doc, "name")?, 1000)?;
    let name = if name.is_empty() {
        info_hash.clone()
    } else {
        name
    };
    let (destination_folder_id, destination_path) = resolve_destination(
        tx,
        &user.id,
        &text_or(doc, "destinationFolderId")?,
        &text_or(doc, "destinationPath")?,
    )?;
    // The runtime stored the metainfo and manifest under their digests before this call.
    if !metainfo_blob_id.is_empty() {
        store_blob(
            tx,
            &metainfo_blob_id,
            amount(doc, "metainfoSize")?.ok_or("invalidInput")?,
        )?;
    }
    if !manifest_blob_id.is_empty() {
        store_blob(
            tx,
            &manifest_blob_id,
            amount(doc, "manifestSize")?.ok_or("invalidInput")?,
        )?;
    }
    let torrent = Torrent {
        id,
        owner_id: user.id.clone(),
        info_hash,
        name,
        source_kind,
        magnet_uri,
        metainfo_blob_id,
        manifest_blob_id,
        destination_folder_id,
        destination_path,
        root_entry_id: String::new(),
        create_subfolder: flag(doc, "createSubfolder")?.unwrap_or(true),
        state,
        private: flag(doc, "private")?.unwrap_or(false),
        total_bytes,
        selected_bytes,
        downloaded_bytes: 0.0,
        uploaded_bytes: 0.0,
        file_count,
        selected_count,
        committed_count: 0,
        selected_spec,
        high_priority_spec,
        ratio_limit,
        seed_minutes_limit,
        sequential: flag(doc, "sequential")?.unwrap_or(false),
        error: String::new(),
        revision: 1,
        created_at: now(tx),
        completed_at: 0.0,
    };
    admit(tx, &torrent)?;
    tx.db.torrents().insert(torrent.clone());
    Ok(json!({ "torrent": row(&torrent) }))
}

fn update_selection(tx: &ReducerContext, user: &Account, doc: &Doc) -> Res<Value> {
    let t = owned(tx, &required_text(doc, "id")?, &user.id)?;
    check_revision(&t, count(doc, "expectedRevision")?)?;
    let selected_spec = normalize_spec(&required_text(doc, "selectedSpec")?, t.file_count)?;
    let high_priority_spec = match text(doc, "highPrioritySpec")? {
        Some(s) => normalize_spec(&s, t.file_count)?,
        None => t.high_priority_spec.clone(),
    };
    let selected_count = count_spec(&selected_spec, t.file_count)?;
    if count(doc, "selectedCount")?.is_some_and(|c| c != selected_count) {
        return fail("invalidInput");
    }
    let selected_bytes = amount(doc, "selectedBytes")?.ok_or("invalidInput")?;
    if selected_bytes > t.total_bytes {
        return fail("invalidInput");
    }
    let previous = pending_bytes(tx, &t)?;
    let next = Torrent {
        selected_spec,
        high_priority_spec,
        selected_count,
        selected_bytes,
        revision: t.revision + 1,
        ..t
    };
    if pending_bytes(tx, &next)? > previous {
        admit(tx, &next)?;
    }
    tx.db.torrents().id().update(next.clone());
    Ok(json!({ "torrent": row(&next) }))
}

fn set_options(tx: &ReducerContext, user: &Account, doc: &Doc) -> Res<Value> {
    let t = owned(tx, &required_text(doc, "id")?, &user.id)?;
    check_revision(&t, count(doc, "expectedRevision")?)?;
    let mut next = t.clone();
    if let Some(r) = ratio(doc, "ratioLimit")? {
        next.ratio_limit = r;
    }
    if let Some(m) = count(doc, "seedMinutesLimit")? {
        next.seed_minutes_limit = m;
    }
    if let Some(s) = flag(doc, "sequential")? {
        next.sequential = s;
    }
    let folder_id = text(doc, "destinationFolderId")?;
    let path = text(doc, "destinationPath")?;
    if folder_id.is_some() || path.is_some() {
        let (id, path) = resolve_destination(
            tx,
            &user.id,
            folder_id.as_deref().unwrap_or(""),
            path.as_deref().unwrap_or(""),
        )?;
        if id != t.destination_folder_id {
            // Files already in Files stay where they are; only an uncommitted torrent moves.
            if t.committed_count > 0 {
                return fail("conflict");
            }
            next.destination_folder_id = id;
            next.destination_path = path;
            next.root_entry_id = String::new();
        }
    }
    next.revision = t.revision + 1;
    tx.db.torrents().id().update(next.clone());
    Ok(json!({ "torrent": row(&next) }))
}

fn set_state(tx: &ReducerContext, user: &Account, doc: &Doc) -> Res<Value> {
    let t = owned(tx, &required_text(doc, "id")?, &user.id)?;
    check_revision(&t, count(doc, "expectedRevision")?)?;
    let state = required_text(doc, "state")?;
    if !USER_STATES.contains(&state.as_str()) || state == "metadata" && t.file_count > 0 {
        return fail("invalidInput");
    }
    // Resuming clears the last error; the worker reports a new one if it recurs.
    let error = if state == "paused" {
        t.error.clone()
    } else {
        String::new()
    };
    let next = Torrent {
        state,
        error,
        revision: t.revision + 1,
        ..t
    };
    if next.state != "paused" {
        admit(tx, &next)?;
    }
    tx.db.torrents().id().update(next.clone());
    Ok(json!({ "torrent": row(&next) }))
}

fn remove(tx: &ReducerContext, user: &Account, doc: &Doc) -> Res<Value> {
    let t = owned(tx, &required_text(doc, "id")?, &user.id)?;
    check_revision(&t, count(doc, "expectedRevision")?)?;
    let delete_files = flag(doc, "deleteFiles")?.unwrap_or(false);
    let committed = committed_files(tx, &t.id);
    let mut trashed = 0u32;
    if delete_files {
        let ours: HashSet<String> = committed.iter().map(|c| c.file_entry_id.clone()).collect();
        let live = |id: &str| {
            tx.db
                .file_entries()
                .id()
                .find(id.to_owned())
                .filter(|e| e.owner_id == user.id && !e.trashed)
        };
        // The torrent's own folder holding nothing else goes to the trash as one item.
        let root = (t.create_subfolder && !t.root_entry_id.is_empty())
            .then(|| live(&t.root_entry_id))
            .flatten()
            .filter(|r| r.kind == "folder");
        let whole = root.as_ref().and_then(|r| {
            files_under(tx, &user.id, &r.id).filter(|files| files.iter().all(|f| ours.contains(f)))
        });
        match (root, whole) {
            (Some(root), Some(files))
                if trash_for(tx, &user.id, &root.id, root.revision, Unlock::Nobody).is_ok() =>
            {
                trashed = files.len() as u32;
            }
            _ => {
                for c in &committed {
                    if let Some(e) = live(&c.file_entry_id).filter(|e| e.kind == "file")
                        && trash_for(tx, &user.id, &e.id, e.revision, Unlock::Nobody).is_ok()
                    {
                        trashed += 1;
                    }
                }
            }
        }
    }
    for c in committed {
        tx.db.torrent_committed_files().id().delete(c.id);
    }
    tx.db.torrents().id().delete(t.id.clone());
    for blob in [&t.metainfo_blob_id, &t.manifest_blob_id] {
        if !blob.is_empty() && !torrent_uses_blob(tx, blob) {
            release_blob(tx, blob);
        }
    }
    Ok(json!({
        "removed": true,
        "id": t.id,
        "infoHash": t.info_hash,
        "trashedFiles": trashed,
        "metainfoBlobId": t.metainfo_blob_id,
        "manifestBlobId": t.manifest_blob_id,
    }))
}

pub fn torrents_operation(
    tx: &ReducerContext,
    user: &Account,
    operation: &str,
    doc: &Doc,
) -> Res<Value> {
    match operation {
        "list" => {
            let mut items: Vec<Torrent> = tx.db.torrents().owner_id().filter(&user.id).collect();
            items.sort_by(|a, b| {
                b.created_at
                    .total_cmp(&a.created_at)
                    .then_with(|| a.id.cmp(&b.id))
            });
            let items: Vec<Value> = items.iter().map(row).collect();
            Ok(json!({ "items": items, "quota": usage_json(&meter(tx, &user.id)) }))
        }
        "get" => {
            let t = owned(tx, &required_text(doc, "id")?, &user.id)?;
            let files: Vec<Value> = committed_files(tx, &t.id).iter().map(row).collect();
            Ok(json!({ "torrent": row(&t), "committedFiles": files }))
        }
        "create" => create(tx, user, doc),
        "updateSelection" => update_selection(tx, user, doc),
        "setOptions" => set_options(tx, user, doc),
        "setState" => set_state(tx, user, doc),
        "remove" => remove(tx, user, doc),
        _ => fail("invalidInput"),
    }
}

fn parse_document(document: &str) -> Res<Doc> {
    if document.len() > MAX_DOCUMENT {
        return fail("operationTooLarge");
    }
    crate::document(if document.is_empty() { "{}" } else { document })
}

/// Torrents for a browser session (app passwords have no Torrents scope).
#[spacetimedb::procedure]
pub fn service_torrents(
    ctx: &mut ProcedureContext,
    sessionId: String,
    operation: String,
    document: String,
) -> String {
    run_json(ctx, |tx| {
        service(tx)?;
        let user = from_session(tx, &sessionId)?;
        if tx
            .db
            .app_passwords()
            .session_id()
            .find(sessionId.clone())
            .is_some()
        {
            return fail("forbidden");
        }
        if !app_enabled(tx, "torrents") {
            return fail("notFound");
        }
        let doc = parse_document(&document)?;
        torrents_operation(tx, &user, &operation, &doc)
    })
}

// ---------- Worker operations ----------

fn worker_state(t: &Torrent, requested: Option<String>) -> Res<String> {
    let Some(state) = requested else {
        return Ok(t.state.clone());
    };
    if !STATES.contains(&state.as_str()) {
        return fail("invalidInput");
    }
    // The user's pause stands until the user resumes.
    Ok(if t.state == "paused" {
        t.state.clone()
    } else {
        state
    })
}

fn set_metadata(tx: &ReducerContext, doc: &Doc) -> Res<Value> {
    let t = tx
        .db
        .torrents()
        .id()
        .find(required_text(doc, "id")?)
        .ok_or("notFound")?;
    let mut next = t.clone();
    if let Some(hash) = text(doc, "infoHash")? {
        if !is_info_hash(&hash) {
            return fail("invalidInput");
        }
        next.info_hash = hash;
    }
    if let Some(name) = text(doc, "name")? {
        let name = bounded(&name, 1000)?;
        if !name.is_empty() {
            next.name = name;
        }
    }
    if let Some(p) = flag(doc, "private")? {
        next.private = p;
    }
    let file_count = count(doc, "fileCount")?.unwrap_or(t.file_count);
    if file_count > MAX_TORRENT_FILES {
        return fail("operationTooLarge");
    }
    next.file_count = file_count;
    next.total_bytes = amount(doc, "totalBytes")?.unwrap_or(t.total_bytes);
    // The user's selection carries over ("all" before metadata stays "all").
    next.selected_spec = normalize_spec(
        &text(doc, "selectedSpec")?.unwrap_or_else(|| t.selected_spec.clone()),
        file_count,
    )?;
    next.high_priority_spec = normalize_spec(
        &text(doc, "highPrioritySpec")?.unwrap_or_else(|| {
            if file_count == t.file_count {
                t.high_priority_spec.clone()
            } else {
                "none".into()
            }
        }),
        file_count,
    )?;
    next.selected_count = count_spec(&next.selected_spec, file_count)?;
    next.selected_bytes = amount(doc, "selectedBytes")?.unwrap_or(t.selected_bytes);
    if next.selected_bytes > next.total_bytes {
        return fail("invalidInput");
    }
    if let Some(manifest) = text(doc, "manifestBlobId")?
        && manifest != t.manifest_blob_id
    {
        if !manifest.is_empty() {
            store_blob(
                tx,
                &manifest,
                amount(doc, "manifestSize")?.ok_or("invalidInput")?,
            )?;
        }
        next.manifest_blob_id = manifest;
    }
    next.state = worker_state(&t, text(doc, "state")?)?;
    if next.selected_bytes > t.selected_bytes {
        admit(tx, &next)?;
    }
    if let Some(error) = text(doc, "error")? {
        next.error = bounded(&error, 1000)?;
    }
    tx.db.torrents().id().update(next.clone());
    if !t.manifest_blob_id.is_empty()
        && t.manifest_blob_id != next.manifest_blob_id
        && !torrent_uses_blob(tx, &t.manifest_blob_id)
    {
        release_blob(tx, &t.manifest_blob_id);
    }
    Ok(json!({ "torrent": row(&next) }))
}

fn checkpoint(tx: &ReducerContext, doc: &Doc) -> Res<Value> {
    let t = tx
        .db
        .torrents()
        .id()
        .find(required_text(doc, "id")?)
        .ok_or("notFound")?;
    if count(doc, "expectedRevision")?.is_some_and(|r| r != t.revision)
        || t.state == "error" && text(doc, "state")?.is_some_and(|s| s != "error")
    {
        return fail("conflict");
    }
    let next = Torrent {
        state: worker_state(&t, text(doc, "state")?)?,
        downloaded_bytes: amount(doc, "downloadedBytes")?.unwrap_or(t.downloaded_bytes),
        uploaded_bytes: amount(doc, "uploadedBytes")?.unwrap_or(t.uploaded_bytes),
        error: match text(doc, "error")? {
            Some(e) => bounded(&e, 1000)?,
            None => t.error.clone(),
        },
        completed_at: amount(doc, "completedAt")?.unwrap_or(t.completed_at),
        ..t
    };
    tx.db.torrents().id().update(next.clone());
    Ok(json!({ "torrent": row(&next) }))
}

struct Incoming {
    index: u32,
    parts: Vec<String>,
    size: f64,
    blob_id: String,
    media_type: String,
}

fn incoming(value: &Value, file_count: u32) -> Res<Incoming> {
    let Value::Object(doc) = value else {
        return fail("invalidInput");
    };
    let index = count(doc, "fileIndex")?.ok_or("invalidInput")?;
    let size = amount(doc, "size")?.ok_or("invalidInput")?;
    let blob_id = required_text(doc, "blobId")?;
    let media_type = text(doc, "mediaType")?
        .filter(|m| !m.is_empty())
        .unwrap_or_else(|| "application/octet-stream".into());
    let path = required_text(doc, "relativePath")?;
    if index >= file_count || size > MAX_FILE_BYTES || !is_blob_id(&blob_id) || path.len() > 4096 {
        return fail("invalidInput");
    }
    let parts = path
        .split('/')
        .filter(|p| !p.is_empty())
        .map(clean_name)
        .collect::<Res<Vec<String>>>()?;
    if parts.is_empty() || parts.len() > 64 {
        return fail("invalidInput");
    }
    Ok(Incoming {
        index,
        parts,
        size,
        blob_id,
        media_type,
    })
}

/// Commits downloaded files into Files. A destination that went away (trashed, deleted, moved
/// into the Locked folder) or a full quota marks the torrent "error" and keeps what was committed.
fn commit_batch(tx: &ReducerContext, doc: &Doc) -> Res<Value> {
    let t = tx
        .db
        .torrents()
        .id()
        .find(required_text(doc, "torrentId")?)
        .ok_or("notFound")?;
    let files = match doc.get("files") {
        Some(Value::Array(files)) if files.len() <= MAX_COMMIT_BATCH => files,
        Some(Value::Array(_)) => return fail("operationTooLarge"),
        _ => return fail("invalidInput"),
    };
    let incoming = files
        .iter()
        .map(|f| incoming(f, t.file_count))
        .collect::<Res<Vec<Incoming>>>()?;
    let failed = |t: Torrent, code: &str, done: Vec<Value>| -> Res<Value> {
        let next = Torrent {
            state: "error".into(),
            error: code.into(),
            ..t
        };
        tx.db.torrents().id().update(next.clone());
        Ok(json!({ "torrent": row(&next), "committed": done, "error": code }))
    };
    let owner = t.owner_id.clone();
    // Hashing runs outside this transaction. A pause, selection change or
    // disabled account must win even if the worker already has the bytes.
    if !app_enabled(tx, "torrents")
        || !tx
            .db
            .accounts()
            .id()
            .find(owner.clone())
            .is_some_and(|a| a.enabled)
    {
        return failed(t, "forbidden", Vec::new());
    }
    let selected = spec_to_bools(&t.selected_spec, t.file_count)?;
    if !ACTIVE_STATES.contains(&t.state.as_str())
        || count(doc, "expectedRevision")?.is_some_and(|r| r != t.revision)
        || incoming.iter().any(|file| !selected[file.index as usize])
    {
        return fail("conflict");
    }
    if own_writable_folder(tx, &t.destination_folder_id, &owner).is_err() {
        return failed(t, "destinationUnavailable", Vec::new());
    }
    let mut next = t.clone();
    if next.create_subfolder && !next.root_entry_id.is_empty() {
        match tx.db.file_entries().id().find(next.root_entry_id.clone()) {
            // The torrent's folder was deleted for good: a new one takes its place.
            None => next.root_entry_id = String::new(),
            Some(_) if own_writable_folder(tx, &next.root_entry_id, &owner).is_err() => {
                return failed(next, "destinationUnavailable", Vec::new());
            }
            Some(_) => {}
        }
    }
    if next.create_subfolder && next.root_entry_id.is_empty() && !incoming.is_empty() {
        let name = clean_name(&next.name).or_else(|_| clean_name(&next.info_hash))?;
        let name = crate::folders::free_name(tx, &owner, &next.destination_folder_id, &name)?;
        let id = unused_uuid(tx);
        create_folder_for(
            tx,
            &owner,
            &id,
            &next.destination_folder_id,
            &name,
            Unlock::Nobody,
        )?;
        next.root_entry_id = id;
    }
    let base = if next.create_subfolder {
        next.root_entry_id.clone()
    } else {
        next.destination_folder_id.clone()
    };
    let upload_key = format!("torrent:{}", next.id);
    let mut done = Vec::new();
    let mut skipped = Vec::new();
    for file in incoming {
        let row_id = format!("{}:{}", next.id, file.index);
        if tx
            .db
            .torrent_committed_files()
            .id()
            .find(row_id.clone())
            .is_some()
        {
            skipped.push(file.index);
            continue;
        }
        let mut parent = base.clone();
        for folder in &file.parts[..file.parts.len() - 1] {
            let Ok(child) = child_folder(tx, &owner, &parent, folder) else {
                return failed(next, "destinationUnavailable", done);
            };
            parent = child;
        }
        let leaf = &file.parts[file.parts.len() - 1];
        let name = crate::folders::free_name(tx, &owner, &parent, leaf)?;
        let upload_id = unused_uuid(tx);
        let file_id = loop {
            let id = unused_uuid(tx);
            if id != upload_id {
                break id;
            }
        };
        if let Err(code) = begin_upload_for(
            tx,
            &owner,
            &upload_key,
            &upload_id,
            &file_id,
            &parent,
            &name,
            file.size,
            &file.media_type,
            0,
            Unlock::Nobody,
        ) {
            // Nothing was written for this file; earlier ones stay committed.
            if code == "quotaExceeded" {
                return failed(next, &code, done);
            }
            return fail(&code);
        }
        let entry_id = finish_upload_for(
            tx,
            &owner,
            &upload_key,
            &upload_id,
            &file.blob_id,
            Unlock::Nobody,
            0.0,
        )?;
        // The transfer is complete; its record only served the commit.
        tx.db.uploads().id().delete(upload_id);
        let path = file.parts.join("/");
        tx.db
            .torrent_committed_files()
            .insert(TorrentCommittedFile {
                id: row_id,
                torrent_id: next.id.clone(),
                owner_id: owner.clone(),
                file_index: file.index,
                relative_path: path.clone(),
                size: file.size,
                file_entry_id: entry_id.clone(),
                committed_at: now(tx),
            });
        next.committed_count += 1;
        done.push(json!({ "fileIndex": file.index, "fileEntryId": entry_id, "parentId": parent, "name": name, "relativePath": path }));
    }
    if flag(doc, "storageError")? == Some(true) {
        return failed(next, "storageUnavailable", done);
    }
    tx.db.torrents().id().update(next.clone());
    Ok(json!({ "torrent": row(&next), "committed": done, "skipped": skipped }))
}

pub fn worker_operation(tx: &ReducerContext, operation: &str, doc: &Doc) -> Res<Value> {
    match operation {
        "listAll" => {
            let items: Vec<Torrent> = tx.db.torrents().iter().collect();
            let mut quotas = Map::new();
            for t in &items {
                if !quotas.contains_key(&t.owner_id) {
                    quotas.insert(t.owner_id.clone(), usage_json(&meter(tx, &t.owner_id)));
                }
            }
            let items: Vec<Value> = items.iter().map(row).collect();
            Ok(json!({ "items": items, "quotas": quotas }))
        }
        "setMetadata" => set_metadata(tx, doc),
        "checkpoint" => checkpoint(tx, doc),
        "commitBatch" => commit_batch(tx, doc),
        "pauseAll" => {
            let mut paused = Vec::new();
            for t in tx.db.torrents().iter().collect::<Vec<_>>() {
                if ACTIVE_STATES.contains(&t.state.as_str()) {
                    paused.push(t.id.clone());
                    tx.db.torrents().id().update(Torrent {
                        state: "paused".into(),
                        ..t
                    });
                }
            }
            Ok(json!({ "paused": paused }))
        }
        _ => fail("invalidInput"),
    }
}

/// The runtime's torrent worker: startup recovery, metadata, progress and commits.
#[spacetimedb::procedure]
pub fn service_torrents_worker(
    ctx: &mut ProcedureContext,
    operation: String,
    document: String,
) -> String {
    run_json(ctx, |tx| {
        service(tx)?;
        let doc = parse_document(&document)?;
        worker_operation(tx, &operation, &doc)
    })
}

// ---------- Backups ----------

pub fn torrents_snapshot(tx: &ReducerContext) -> (Value, Value) {
    (
        Value::Array(tx.db.torrents().iter().map(|r| row(&r)).collect()),
        Value::Array(
            tx.db
                .torrent_committed_files()
                .iter()
                .map(|r| row(&r))
                .collect(),
        ),
    )
}

/// Restores torrents paused: the runtime resumes none on its own after a restore.
pub fn restore_torrents(
    tx: &ReducerContext,
    torrents: Option<&Value>,
    committed: Option<&Value>,
) -> Res<()> {
    let list = |v: Option<&Value>| -> Res<Vec<Value>> {
        match v {
            None | Some(Value::Null) => Ok(Vec::new()),
            Some(Value::Array(a)) => Ok(a.clone()),
            _ => fail("invalidInput"),
        }
    };
    for v in list(torrents)? {
        let t: Torrent = serde_json::from_value(v).map_err(|_| "invalidInput".to_owned())?;
        let blob_known =
            |id: &str| id.is_empty() || tx.db.file_blobs().id().find(id.to_owned()).is_some();
        if tx.db.accounts().id().find(t.owner_id.clone()).is_none()
            || !STATES.contains(&t.state.as_str())
            || !blob_known(&t.metainfo_blob_id)
            || !blob_known(&t.manifest_blob_id)
            || tx.db.torrents().id().find(t.id.clone()).is_some()
        {
            return fail("invalidInput");
        }
        let state = if ACTIVE_STATES.contains(&t.state.as_str()) {
            "paused".to_owned()
        } else {
            t.state.clone()
        };
        tx.db.torrents().insert(Torrent { state, ..t });
    }
    for v in list(committed)? {
        let c: TorrentCommittedFile =
            serde_json::from_value(v).map_err(|_| "invalidInput".to_owned())?;
        let parent = tx.db.torrents().id().find(c.torrent_id.clone());
        if parent.is_none_or(|t| t.owner_id != c.owner_id)
            || c.id != format!("{}:{}", c.torrent_id, c.file_index)
        {
            return fail("invalidInput");
        }
        tx.db.torrent_committed_files().insert(c);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use spacetimedb::test_utils::{TestAuth, TestContext};

    #[test]
    fn spec_all_and_none() {
        assert_eq!(spec_to_bools("all", 3).unwrap(), vec![true; 3]);
        assert_eq!(spec_to_bools("none", 3).unwrap(), vec![false; 3]);
        assert_eq!(spec_to_bools("", 3).unwrap(), vec![false; 3]);
        assert_eq!(normalize_spec("0-2", 3).unwrap(), "all");
        assert_eq!(normalize_spec("", 3).unwrap(), "none");
        assert_eq!(bools_to_spec(&[]), "none");
        assert_eq!(count_spec("all", 7).unwrap(), 7);
        assert_eq!(count_spec("none", 7).unwrap(), 0);
    }

    #[test]
    fn spec_without_metadata() {
        assert_eq!(normalize_spec("all", 0).unwrap(), "all");
        assert_eq!(normalize_spec("none", 0).unwrap(), "none");
        assert_eq!(normalize_spec("", 0).unwrap(), "none");
        assert_eq!(count_spec("all", 0).unwrap(), 0);
        assert!(normalize_spec("0", 0).is_err());
        assert!(spec_to_bools("0-1", 0).is_err());
    }

    #[test]
    fn spec_ranges_are_canonical() {
        assert_eq!(
            normalize_spec("0-11,15,20-400", 500).unwrap(),
            "0-11,15,20-400"
        );
        assert_eq!(
            normalize_spec("20-400,15,0-11", 500).unwrap(),
            "0-11,15,20-400"
        );
        assert_eq!(normalize_spec("0-5,3-8,9", 20).unwrap(), "0-9");
        assert_eq!(normalize_spec("1, 2 ,3", 10).unwrap(), "1-3");
        assert_eq!(normalize_spec("4-4", 10).unwrap(), "4");
        assert_eq!(normalize_spec("0,2,4", 5).unwrap(), "0,2,4");
        assert_eq!(count_spec("0-11,15,20-400", 500).unwrap(), 12 + 1 + 381);
        let flags = spec_to_bools("1,3-4", 6).unwrap();
        assert_eq!(flags, vec![false, true, false, true, true, false]);
        assert_eq!(bools_to_spec(&flags), "1,3-4");
    }

    #[test]
    fn spec_at_the_file_limit() {
        let n = MAX_TORRENT_FILES;
        assert_eq!(count_spec("all", n).unwrap(), n);
        assert_eq!(normalize_spec("0-19999", n).unwrap(), "all");
        assert_eq!(normalize_spec("19999", n).unwrap(), "19999");
        assert!(normalize_spec("20000", n).is_err());
        assert!(normalize_spec("0-20000", n).is_err());
        assert!(spec_to_bools("all", n + 1).is_err());
        let alternate: Vec<bool> = (0..n).map(|i| i % 2 == 0).collect();
        let spec = bools_to_spec(&alternate);
        assert_eq!(spec_to_bools(&spec, n).unwrap(), alternate);
        assert_eq!(count_spec(&spec, n).unwrap(), n / 2);
    }

    #[test]
    fn spec_rejects_malformed() {
        for bad in [
            "5-3",
            "-1",
            "1-",
            "-",
            ",",
            "1,,2",
            "a",
            "1-2-3",
            "+1",
            "0x1",
            "1.0",
            "4294967296",
            "99999999999",
            "ALL",
            "all,1",
        ] {
            assert!(
                normalize_spec(bad, 10).is_err(),
                "{bad:?} should be invalid"
            );
        }
        assert!(spec_to_bools(&"1,".repeat(MAX_SPEC_LEN), 10).is_err());
    }

    #[test]
    fn names_from_metadata_are_cleaned() {
        assert_eq!(clean_name("a\\b").unwrap(), "a_b");
        assert_eq!(clean_name(" x\u{1}y ").unwrap(), "x_y");
        assert!(clean_name("..").is_err());
        assert!(clean_name(".").is_err());
        assert_eq!(
            clean_name(&"é".repeat(300)).unwrap().encode_utf16().count(),
            240
        );
    }

    // ---------- On the in-process datastore ----------

    const USER: &str = "11111111-1111-4111-8111-111111111111";
    const OTHER: &str = "33333333-3333-4333-8333-333333333333";
    const HASH: &str = "0123456789abcdef0123456789abcdef01234567";
    const BLOB_A: &str = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
    const BLOB_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    const BLOB_M: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";

    fn setup() -> TestContext {
        let test = TestContext::new().unwrap();
        test.clock
            .set(spacetimedb::Timestamp::from_micros_since_unix_epoch(
                1_795_000_000_000_000,
            ));
        test.set_env("DAR_ISSUER", "https://dar.test/auth/issuer")
            .unwrap();
        tx(&test, |ctx| {
            crate::init(ctx);
            Ok(())
        })
        .unwrap();
        for (id, name, first) in [(USER, "amina", true), (OTHER, "omar", false)] {
            tx(&test, |ctx| {
                crate::auth::service_create_account(
                    ctx,
                    id.into(),
                    name.into(),
                    name.into(),
                    "verifier".into(),
                    first,
                )
            })
            .unwrap();
        }
        test
    }

    fn tx<T>(
        test: &TestContext,
        body: impl FnOnce(&ReducerContext) -> Result<T, String>,
    ) -> Result<T, String> {
        test.with_reducer_tx(TestAuth::internal(), body)
    }

    fn account(ctx: &ReducerContext, id: &str) -> Account {
        ctx.db.accounts().id().find(id.to_owned()).unwrap()
    }

    fn user_op(test: &TestContext, user: &str, op: &str, doc: Value) -> Res<Value> {
        tx(test, |ctx| {
            let doc = doc.as_object().cloned().unwrap();
            torrents_operation(ctx, &account(ctx, user), op, &doc)
        })
    }

    fn worker(test: &TestContext, op: &str, doc: Value) -> Res<Value> {
        tx(test, |ctx| {
            worker_operation(ctx, op, doc.as_object().unwrap())
        })
    }

    fn created(test: &TestContext) -> Value {
        user_op(
            test,
            USER,
            "create",
            json!({ "infoHash": HASH, "name": "Linux ISOs", "sourceKind": "magnet",
                "magnetUri": format!("magnet:?xt=urn:btih:{HASH}"), "createSubfolder": true }),
        )
        .unwrap()["torrent"]
            .clone()
    }

    #[test]
    fn create_list_and_owner_scope() {
        let test = setup();
        let t = created(&test);
        assert_eq!(t["state"], "metadata");
        assert_eq!(t["selectedSpec"], "all");
        assert_eq!(t["destinationPath"], "downloads");
        assert_eq!(t["revision"], 1);
        let id = t["id"].as_str().unwrap().to_owned();
        let list = user_op(&test, USER, "list", json!({})).unwrap();
        assert_eq!(list["items"].as_array().unwrap().len(), 1);
        assert_eq!(list["quota"]["used"], 0.0);
        assert!(
            user_op(&test, OTHER, "list", json!({})).unwrap()["items"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            user_op(&test, OTHER, "get", json!({ "id": id })).unwrap_err(),
            "notFound"
        );
        assert_eq!(
            user_op(
                &test,
                OTHER,
                "remove",
                json!({ "id": id, "expectedRevision": 1 })
            )
            .unwrap_err(),
            "notFound"
        );
        // The same torrent twice is refused.
        assert_eq!(
            user_op(
                &test,
                USER,
                "create",
                json!({ "infoHash": HASH, "sourceKind": "magnet", "magnetUri": "magnet:?xt=x" })
            )
            .unwrap_err(),
            "alreadyExists"
        );
        assert_eq!(
            user_op(
                &test,
                USER,
                "create",
                json!({ "infoHash": "x", "sourceKind": "magnet", "magnetUri": "magnet:?xt=x" })
            )
            .unwrap_err(),
            "invalidInput"
        );
        assert_eq!(
            user_op(
                &test,
                OTHER,
                "create",
                json!({ "infoHash": HASH.replace('0', "9"), "sourceKind": "magnet",
                    "magnetUri": "magnet:?xt=x", "fileCount": MAX_TORRENT_FILES + 1 })
            )
            .unwrap_err(),
            "operationTooLarge"
        );
    }

    #[test]
    fn revisions_guard_user_edits_and_not_worker_progress() {
        let test = setup();
        let id = created(&test)["id"].as_str().unwrap().to_owned();
        let meta = worker(
            &test,
            "setMetadata",
            json!({ "id": id, "fileCount": 3, "totalBytes": 30, "selectedBytes": 30,
                "manifestBlobId": BLOB_M, "manifestSize": 12, "state": "downloading" }),
        )
        .unwrap();
        assert_eq!(meta["torrent"]["revision"], 1);
        assert_eq!(meta["torrent"]["selectedSpec"], "all");
        assert_eq!(meta["torrent"]["selectedCount"], 3);
        let next = user_op(
            &test,
            USER,
            "updateSelection",
            json!({ "id": id, "expectedRevision": 1, "selectedSpec": "0,2", "selectedBytes": 20 }),
        )
        .unwrap();
        assert_eq!(next["torrent"]["revision"], 2);
        assert_eq!(next["torrent"]["selectedCount"], 2);
        let publish = |revision, index| {
            worker(
                &test,
                "commitBatch",
                json!({ "torrentId": id, "expectedRevision": revision, "files": [
                { "fileIndex": index, "relativePath": "disc.iso", "size": 5, "blobId": BLOB_A }
            ] }),
            )
        };
        assert_eq!(publish(1, 0).unwrap_err(), "conflict");
        assert_eq!(publish(2, 1).unwrap_err(), "conflict");
        assert_eq!(
            user_op(
                &test,
                USER,
                "setState",
                json!({ "id": id, "expectedRevision": 1, "state": "paused" })
            )
            .unwrap_err(),
            "conflict"
        );
        user_op(
            &test,
            USER,
            "setState",
            json!({ "id": id, "expectedRevision": 2, "state": "paused" }),
        )
        .unwrap();
        // The worker's progress keeps the pause and the revision.
        let after = worker(
            &test,
            "checkpoint",
            json!({ "id": id, "state": "downloading", "downloadedBytes": 10 }),
        )
        .unwrap();
        assert_eq!(after["torrent"]["state"], "paused");
        assert_eq!(after["torrent"]["downloadedBytes"], 10.0);
        assert_eq!(after["torrent"]["revision"], 3);
        assert_eq!(after["torrent"]["selectedSpec"], "0,2");
        assert_eq!(publish(3, 0).unwrap_err(), "conflict");
    }

    #[test]
    fn admission_counts_other_active_downloads_until_pause() {
        let test = setup();
        tx(&test, |ctx| {
            ctx.db.usage().user_id().update(Usage {
                quota: 9.0,
                ..meter(ctx, USER)
            });
            Ok(())
        })
        .unwrap();
        let first = created(&test);
        let hash = "123456789abcdef0123456789abcdef012345678";
        let second = user_op(
            &test,
            USER,
            "create",
            json!({
                "infoHash": hash, "name":"Another", "sourceKind":"magnet",
                "magnetUri":format!("magnet:?xt=urn:btih:{hash}")
            }),
        )
        .unwrap()["torrent"]
            .clone();
        let select = |t: &Value| {
            worker(
                &test,
                "setMetadata",
                json!({
                    "id":t["id"], "fileCount":1, "totalBytes":6, "selectedBytes":6, "state":"downloading"
                }),
            )
        };
        select(&first).unwrap();
        assert_eq!(select(&second).unwrap_err(), "quotaExceeded");
        user_op(
            &test,
            USER,
            "setState",
            json!({
                "id":first["id"], "expectedRevision":1, "state":"paused"
            }),
        )
        .unwrap();
        select(&second).unwrap();
        assert_eq!(
            user_op(
                &test,
                USER,
                "setState",
                json!({
                    "id":first["id"], "expectedRevision":2, "state":"downloading"
                })
            )
            .unwrap_err(),
            "quotaExceeded"
        );
    }

    #[test]
    fn publication_rechecks_owner_and_remaining_quota() {
        for enabled in [false, true] {
            let test = setup();
            let id = created(&test)["id"].as_str().unwrap().to_owned();
            worker(
                &test,
                "setMetadata",
                json!({ "id": id, "fileCount": 2,
                "totalBytes": 10, "state": "downloading" }),
            )
            .unwrap();
            tx(&test, |ctx| {
                ctx.db.accounts().id().update(Account {
                    enabled,
                    ..account(ctx, USER)
                });
                ctx.db.usage().user_id().update(Usage {
                    quota: 9.0,
                    ..meter(ctx, USER)
                });
                Ok(())
            })
            .unwrap();
            let result = worker(
                &test,
                "commitBatch",
                json!({ "torrentId": id, "files": [
                { "fileIndex": 0, "relativePath": "one", "size": 5, "blobId": BLOB_A },
                { "fileIndex": 1, "relativePath": "two", "size": 5, "blobId": BLOB_B }
            ] }),
            )
            .unwrap();
            assert_eq!(
                result["error"],
                if enabled {
                    "quotaExceeded"
                } else {
                    "forbidden"
                }
            );
            tx(&test, |ctx| {
                let usage = meter(ctx, USER);
                assert_eq!(usage.used, if enabled { 5.0 } else { 0.0 });
                assert_eq!(usage.reserved, 0.0);
                assert_eq!(committed_files(ctx, &id).len(), usize::from(enabled));
                Ok(())
            })
            .unwrap();
        }
    }

    #[test]
    fn commits_into_files_and_removes_to_trash() {
        let test = setup();
        let id = created(&test)["id"].as_str().unwrap().to_owned();
        worker(
            &test,
            "setMetadata",
            json!({ "id": id, "fileCount": 3, "totalBytes": 15, "state": "downloading" }),
        )
        .unwrap();
        let files = json!([
            { "fileIndex": 0, "relativePath": "disc/a.iso", "size": 5, "blobId": BLOB_A, "mediaType": "application/x-iso9660-image" },
            { "fileIndex": 1, "relativePath": "disc/sub/b.txt", "size": 10, "blobId": BLOB_B, "mediaType": "" },
        ]);
        let out = worker(
            &test,
            "commitBatch",
            json!({ "torrentId": id, "files": files }),
        )
        .unwrap();
        assert_eq!(out["committed"].as_array().unwrap().len(), 2);
        assert_eq!(out["torrent"]["committedCount"], 2);
        assert_eq!(out["torrent"]["revision"], 1);
        // Committing again skips what is already in Files.
        let again = worker(
            &test,
            "commitBatch",
            json!({ "torrentId": id, "files": files }),
        )
        .unwrap();
        assert_eq!(again["skipped"], json!([0, 1]));
        let root = out["torrent"]["rootEntryId"].as_str().unwrap().to_owned();
        tx(&test, |ctx| {
            let root = ctx.db.file_entries().id().find(root.clone()).unwrap();
            assert_eq!(root.name, "Linux ISOs");
            let disc = find_key(ctx, &key(USER, &root.id, "disc")).unwrap();
            let a = find_key(ctx, &key(USER, &disc.id, "a.iso")).unwrap();
            assert_eq!((a.size, a.blob_id.as_str()), (5.0, BLOB_A));
            let usage = ctx.db.usage().user_id().find(USER.to_owned()).unwrap();
            assert_eq!((usage.used, usage.reserved), (15.0, 0.0));
            assert_eq!(ctx.db.uploads().iter().count(), 0);
            Ok(())
        })
        .unwrap();
        let removed = user_op(
            &test,
            USER,
            "remove",
            json!({ "id": id, "expectedRevision": 1, "deleteFiles": true }),
        )
        .unwrap();
        assert_eq!(removed["trashedFiles"], 2);
        tx(&test, |ctx| {
            assert!(
                ctx.db
                    .file_entries()
                    .id()
                    .find(root.clone())
                    .unwrap()
                    .trashed
            );
            assert_eq!(ctx.db.torrent_committed_files().iter().count(), 0);
            assert_eq!(ctx.db.torrents().iter().count(), 0);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn a_missing_destination_marks_the_torrent() {
        let test = setup();
        let t = created(&test);
        let id = t["id"].as_str().unwrap().to_owned();
        let dest = t["destinationFolderId"].as_str().unwrap().to_owned();
        worker(
            &test,
            "setMetadata",
            json!({ "id": id, "fileCount": 1, "totalBytes": 5 }),
        )
        .unwrap();
        tx(&test, |ctx| {
            let entry = ctx.db.file_entries().id().find(dest.clone()).unwrap();
            trash_for(ctx, USER, &dest, entry.revision, Unlock::Nobody)
        })
        .unwrap();
        let out = worker(
            &test,
            "commitBatch",
            json!({ "torrentId": id, "files": [{ "fileIndex": 0, "relativePath": "a", "size": 5, "blobId": BLOB_A }] }),
        )
        .unwrap();
        assert_eq!(out["error"], "destinationUnavailable");
        assert_eq!(out["torrent"]["state"], "error");
        assert_eq!(out["torrent"]["committedCount"], 0);
    }

    #[test]
    fn pause_all_and_restore_pause_active_torrents() {
        let test = setup();
        let id = created(&test)["id"].as_str().unwrap().to_owned();
        let paused = worker(&test, "pauseAll", json!({})).unwrap();
        assert_eq!(paused["paused"], json!([id]));
        let snapshot = tx(&test, |ctx| {
            ctx.db.torrents().id().update(Torrent {
                state: "seeding".into(),
                ..ctx.db.torrents().id().find(id.clone()).unwrap()
            });
            Ok(torrents_snapshot(ctx))
        })
        .unwrap();
        tx(&test, |ctx| {
            ctx.db.torrents().id().delete(id.clone());
            restore_torrents(ctx, Some(&snapshot.0), Some(&snapshot.1))?;
            assert_eq!(
                ctx.db.torrents().id().find(id.clone()).unwrap().state,
                "paused"
            );
            restore_torrents(ctx, None, None)
        })
        .unwrap();
    }
}
