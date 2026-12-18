//! `/api/v1/torrents*` (browser sessions) and the `WS /api/v1/torrents/live` stream, as
//! `crates/client/src/torrents/api.rs` and `model.rs` expect them.

use std::collections::HashMap;
use std::time::Duration;

use axum::body::Body;
use axum::extract::ws::{Message, WebSocket};
use axum::http::{HeaderMap, Method, header};
use axum::response::Response;
use serde_json::{Map, Value, json};

use super::bencode::{self, MAX_METAINFO_BYTES, Manifest};
use super::{
    MAX_FILE_BYTES, TorrentsRuntime, allowed_trackers, flags_spec, magnet_link, spec_flags,
};
use crate::error::{AppError, Result};
use crate::http::{Runtime, body_object, ok};

const BASE: &str = "/api/v1/torrents";
const MAX_BODY: usize = 64 * 1024;

fn invalid(message: &str) -> AppError {
    AppError::with("invalidInput", 400, message)
}

/// The revision in `If-Match: "torrents:<revision>"`.
fn if_match(headers: &HeaderMap) -> Result<u32> {
    let value = headers
        .get(header::IF_MATCH)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| AppError::new("preconditionRequired", 428))?;
    value
        .trim()
        .strip_prefix("\"torrents:")
        .and_then(|v| v.strip_suffix('"'))
        .and_then(|v| v.parse::<u32>().ok())
        .ok_or_else(|| AppError::new("preconditionFailed", 412))
}

struct Ctx<'a> {
    runtime: &'a Runtime,
    torrents: &'a TorrentsRuntime,
    session_id: &'a str,
    user_id: &'a str,
}

impl Ctx<'_> {
    async fn op(&self, operation: &str, doc: Value) -> Result<Value> {
        let args = json!([self.session_id, operation, doc.to_string()]);
        if operation == "list" || operation == "get" {
            self.runtime.db.read("service_torrents", args).await
        } else {
            self.runtime.db.call("service_torrents", args).await
        }
    }

    async fn get(&self, id: &str) -> Result<Value> {
        let got = self.op("get", json!({ "id": id })).await?;
        self.torrents.remember_committed(
            id,
            got["committedFiles"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default(),
        );
        Ok(got)
    }

    fn respond(&self, row: &Value) -> Result<Response> {
        ok(json!({ "torrent": self.torrents.summary(row) }))
    }

    async fn quota(&self) -> Value {
        self.op("list", json!({}))
            .await
            .map(|v| v["quota"].clone())
            .unwrap_or_else(|_| json!({ "used": 0, "reserved": 0, "quota": 0 }))
    }
}

/// One request under `/api/v1/torrents`.
#[allow(clippy::too_many_arguments)]
pub async fn handle_http(
    runtime: &Runtime,
    torrents: &TorrentsRuntime,
    method: &Method,
    path: &str,
    query: &HashMap<String, String>,
    headers: &HeaderMap,
    session_id: &str,
    user_id: &str,
    body: Body,
) -> Result<Response> {
    let c = Ctx {
        runtime,
        torrents,
        session_id,
        user_id,
    };
    let rest = path.strip_prefix(BASE).unwrap_or_default();
    let segments: Vec<&str> = rest.split('/').filter(|s| !s.is_empty()).collect();
    match (method.clone(), segments.as_slice()) {
        (Method::GET, []) => list(&c).await,
        (Method::POST, []) => add(&c, headers, body).await,
        (Method::POST, ["parse"]) => parse(&c, headers, body).await,
        (Method::POST, ["bulk"]) => bulk(&c, headers, body).await,
        (Method::POST, ["alt-speed"]) => alt_speed(&c, headers, body).await,
        (Method::GET, [id]) => detail(&c, id).await,
        (Method::PATCH, [id]) => patch(&c, id, headers, body).await,
        (Method::DELETE, [id]) => {
            let delete_files = match query.get("deleteFiles").map(String::as_str) {
                None | Some("false") => false,
                Some("true") => true,
                Some(_) => return Err(AppError::invalid()),
            };
            let removed = remove(&c, id, if_match(headers)?, delete_files).await?;
            ok(removed)
        }
        (Method::GET, [id, "files"]) => files(&c, id).await,
        (Method::PATCH, [id, "files"]) => patch_files(&c, id, headers, body).await,
        (Method::POST, [id, action @ ("pause" | "resume" | "recheck")]) => {
            let row = action_on(&c, id, if_match(headers)?, action).await?;
            c.respond(&row)
        }
        _ => Err(AppError::not_found()),
    }
}

async fn list(c: &Ctx<'_>) -> Result<Response> {
    c.torrents.prefs(c.session_id, c.user_id).await;
    let listed = c.op("list", json!({})).await?;
    let items: Vec<Value> = listed["items"]
        .as_array()
        .map(|items| items.iter().map(|r| c.torrents.summary(r)).collect())
        .unwrap_or_default();
    ok(json!({ "items": items, "global": c.torrents.global(c.user_id), "quota": listed["quota"] }))
}

// ---------- multipart/form-data (the .torrent upload) ----------

fn boundary(headers: &HeaderMap) -> Option<String> {
    let ct = headers.get(header::CONTENT_TYPE)?.to_str().ok()?;
    if !ct.to_ascii_lowercase().starts_with("multipart/form-data") {
        return None;
    }
    ct.split(';').find_map(|p| {
        let (k, v) = p.trim().split_once('=')?;
        (k.eq_ignore_ascii_case("boundary"))
            .then(|| v.trim().trim_matches('"').to_owned())
            .filter(|b| !b.is_empty() && b.len() <= 200)
    })
}

fn find(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || from > hay.len() {
        return None;
    }
    hay[from..]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|p| p + from)
}

/// The named fields of a multipart body.
fn multipart_fields(body: &[u8], boundary: &str) -> Option<HashMap<String, Vec<u8>>> {
    let delimiter = format!("--{boundary}").into_bytes();
    let mut fields = HashMap::new();
    let mut at = find(body, &delimiter, 0)? + delimiter.len();
    loop {
        if body.get(at..at + 2) == Some(b"--") {
            return Some(fields);
        }
        at = find(body, b"\r\n", at)? + 2;
        let head_end = find(body, b"\r\n\r\n", at)?;
        let head = std::str::from_utf8(&body[at..head_end]).ok()?;
        let content = head_end + 4;
        let end = find(body, &[b"\r\n".as_slice(), &delimiter].concat(), content)?;
        let name = head.lines().find_map(|line| {
            let (k, v) = line.split_once(':')?;
            if !k.trim().eq_ignore_ascii_case("content-disposition") {
                return None;
            }
            v.split(';').find_map(|p| {
                let (pk, pv) = p.trim().split_once('=')?;
                (pk == "name").then(|| pv.trim_matches('"').to_owned())
            })
        });
        if let Some(name) = name
            && fields.len() < 8
        {
            fields.insert(name, body[content..end].to_vec());
        }
        at = end + 2 + delimiter.len();
    }
}

async fn torrent_upload(
    headers: &HeaderMap,
    body: Body,
) -> Result<(Vec<u8>, Option<Map<String, Value>>)> {
    let boundary = boundary(headers).ok_or_else(|| {
        AppError::with("invalidContentType", 415, "Expected multipart form data.")
    })?;
    let bytes = axum::body::to_bytes(body, MAX_METAINFO_BYTES + 1024 * 1024)
        .await
        .map_err(|_| {
            AppError::with(
                "requestTooLarge",
                413,
                "The torrent file is larger than 32 MiB.",
            )
        })?;
    let mut fields = multipart_fields(&bytes, &boundary)
        .ok_or_else(|| invalid("The upload could not be read."))?;
    let file = fields
        .remove("file")
        .filter(|f| !f.is_empty())
        .ok_or_else(|| invalid("Choose a .torrent file."))?;
    if file.len() > MAX_METAINFO_BYTES {
        return Err(AppError::with(
            "requestTooLarge",
            413,
            "The torrent file is larger than 32 MiB.",
        ));
    }
    let options = match fields.remove("options") {
        None => None,
        Some(raw) => match serde_json::from_slice::<Value>(&raw) {
            Ok(Value::Object(m)) => Some(m),
            _ => return Err(invalid("Invalid torrent options.")),
        },
    };
    Ok((file, options))
}

fn parsed(bytes: &[u8]) -> Result<bencode::Metainfo> {
    bencode::parse_metainfo(bytes).map_err(|m| AppError::with("invalidTorrent", 400, &m))
}

async fn parse(c: &Ctx<'_>, headers: &HeaderMap, body: Body) -> Result<Response> {
    let (file, _) = torrent_upload(headers, body).await?;
    let meta = parsed(&file)?;
    let manifest = Manifest::build(&meta.files);
    ok(json!({
        "name": meta.name,
        "infoHash": meta.info_hash,
        "private": meta.private,
        "totalBytes": meta.total_bytes as f64,
        "fileCount": manifest.files.len(),
        "dirs": manifest.dirs,
        "files": manifest.files,
        "quota": c.quota().await,
        "maxFileBytes": MAX_FILE_BYTES as f64,
    }))
}

// ---------- Adding ----------

fn opt_text(o: &Map<String, Value>, k: &str, max: usize) -> Result<Option<String>> {
    match o.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.len() <= max => Ok(Some(s.clone())),
        _ => Err(invalid(&format!("Invalid {k}."))),
    }
}

fn opt_flag(o: &Map<String, Value>, k: &str) -> Result<Option<bool>> {
    match o.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(b)) => Ok(Some(*b)),
        _ => Err(invalid(&format!("Invalid {k}."))),
    }
}

fn opt_number(o: &Map<String, Value>, k: &str, max: f64) -> Result<Option<f64>> {
    match o.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => match v.as_f64() {
            Some(n) if n.is_finite() && (0.0..=max).contains(&n) => Ok(Some(n)),
            _ => Err(invalid(&format!("Invalid {k}."))),
        },
    }
}

/// The parts of a `create` document every source shares.
async fn common_options(c: &Ctx<'_>, o: &Map<String, Value>) -> Result<Map<String, Value>> {
    const KNOWN: [&str; 10] = [
        "magnet",
        "destinationFolderId",
        "createSubfolder",
        "selectedSpec",
        "highPrioritySpec",
        "sequential",
        "ratioLimit",
        "seedMinutesLimit",
        "paused",
        "destinationPath",
    ];
    if o.keys().any(|k| !KNOWN.contains(&k.as_str())) {
        return Err(invalid("Unknown torrent option."));
    }
    let prefs = c.torrents.prefs(c.session_id, c.user_id).await;
    let folder = opt_text(o, "destinationFolderId", 64)?.unwrap_or_default();
    let mut doc = Map::new();
    doc.insert("destinationFolderId".into(), json!(folder));
    if folder.is_empty() {
        let path = opt_text(o, "destinationPath", 500)?.unwrap_or(prefs.folder.clone());
        doc.insert("destinationPath".into(), json!(path));
    }
    doc.insert(
        "createSubfolder".into(),
        json!(opt_flag(o, "createSubfolder")?.unwrap_or(prefs.create_subfolder)),
    );
    doc.insert(
        "sequential".into(),
        json!(opt_flag(o, "sequential")?.unwrap_or(false)),
    );
    doc.insert(
        "ratioLimit".into(),
        json!(opt_number(o, "ratioLimit", 10_000.0)?.unwrap_or(prefs.ratio_limit)),
    );
    let minutes = opt_number(o, "seedMinutesLimit", 525_600.0)?
        .unwrap_or(prefs.seed_minutes as f64)
        .floor();
    doc.insert("seedMinutesLimit".into(), json!(minutes));
    if opt_flag(o, "paused")?.unwrap_or(false) {
        doc.insert("state".into(), json!("paused"));
    }
    Ok(doc)
}

async fn add(c: &Ctx<'_>, headers: &HeaderMap, body: Body) -> Result<Response> {
    let multipart = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.to_ascii_lowercase().starts_with("multipart/"));
    let doc = if multipart {
        let (file, options) = torrent_upload(headers, body).await?;
        add_metainfo(c, &file, options.unwrap_or_default()).await?
    } else {
        let o = body_object(body, MAX_BODY, headers).await?;
        add_magnet(c, o).await?
    };
    let created = c.op("create", Value::Object(doc)).await?;
    let row = created["torrent"].clone();
    c.torrents.apply(&row).await;
    c.respond(&row)
}

async fn add_magnet(c: &Ctx<'_>, o: Map<String, Value>) -> Result<Map<String, Value>> {
    let raw = opt_text(&o, "magnet", 8192)?.ok_or_else(|| invalid("Paste a magnet link."))?;
    let raw = raw.trim();
    if !raw.to_ascii_lowercase().starts_with("magnet:?") {
        return Err(invalid("Paste a magnet link."));
    }
    let magnet =
        librqbit::Magnet::parse(raw).map_err(|_| invalid("That magnet link is invalid."))?;
    let hash = magnet
        .as_id20()
        .ok_or_else(|| invalid("Only BitTorrent v1 magnet links are supported."))?
        .as_string();
    let mut doc = common_options(c, &o).await?;
    let name = magnet
        .name
        .as_deref()
        .map(|n| {
            n.chars()
                .filter(|ch| (*ch as u32) >= 0x20)
                .take(500)
                .collect::<String>()
        })
        .filter(|n| !n.trim().is_empty());
    let trackers = allowed_trackers(&magnet.trackers, c.torrents.allow_private_trackers()).await;
    if !magnet.trackers.is_empty() && trackers.is_empty() && !c.torrents.config().enable_dht {
        return Err(AppError::with(
            "addressNotAllowed",
            400,
            "That address points to a private or local network.",
        ));
    }
    // Before metadata only "all" or "none" can be chosen.
    let spec = match opt_text(&o, "selectedSpec", 200_000)?.as_deref() {
        None | Some("all") => "all",
        Some("none") | Some("") => "none",
        Some(_) => {
            return Err(invalid(
                "Choose files once the torrent's metadata is known.",
            ));
        }
    };
    doc.insert("infoHash".into(), json!(hash));
    doc.insert("sourceKind".into(), json!("magnet"));
    doc.insert(
        "magnetUri".into(),
        json!(magnet_link(&hash, name.as_deref(), &trackers)),
    );
    doc.insert("name".into(), json!(name.unwrap_or_default()));
    doc.insert("selectedSpec".into(), json!(spec));
    doc.insert("highPrioritySpec".into(), json!("none"));
    Ok(doc)
}

/// Selected bytes and count of a spec over a manifest.
fn selection(manifest: &Manifest, spec: &str) -> Result<(String, u64, usize)> {
    let flags =
        spec_flags(spec, manifest.files.len()).ok_or_else(|| invalid("Invalid file selection."))?;
    let bytes = manifest
        .files
        .iter()
        .zip(&flags)
        .filter(|(_, f)| **f)
        .map(|(f, _)| f.2)
        .sum();
    Ok((
        flags_spec(&flags),
        bytes,
        flags.iter().filter(|f| **f).count(),
    ))
}

async fn add_metainfo(
    c: &Ctx<'_>,
    file: &[u8],
    o: Map<String, Value>,
) -> Result<Map<String, Value>> {
    if o.contains_key("magnet") {
        return Err(invalid("Send either a magnet link or a torrent file."));
    }
    let meta = parsed(file)?;
    let trackers = allowed_trackers(&meta.trackers, c.torrents.allow_private_trackers()).await;
    if meta.private && !meta.trackers.is_empty() && trackers.is_empty() {
        return Err(AppError::with(
            "addressNotAllowed",
            400,
            "This private torrent's trackers point to a private or local network.",
        ));
    }
    let manifest = Manifest::build(&meta.files);
    let mut doc = common_options(c, &o).await?;
    let spec = opt_text(&o, "selectedSpec", 200_000)?.unwrap_or_else(|| "all".into());
    let (spec, selected_bytes, _) = selection(&manifest, &spec)?;
    let high = opt_text(&o, "highPrioritySpec", 200_000)?.unwrap_or_else(|| "none".into());
    let (high, _, _) = selection(&manifest, &high)?;
    let manifest_json = serde_json::to_vec(&manifest).map_err(|_| AppError::internal())?;
    let manifest_size = manifest_json.len();
    let blobs = c.torrents.blobs();
    let metainfo_blob = blobs.store_bytes(file.to_vec()).await?;
    let manifest_blob = blobs.store_bytes(manifest_json).await?;
    doc.insert("infoHash".into(), json!(meta.info_hash));
    doc.insert(
        "name".into(),
        json!(meta.name.chars().take(1000).collect::<String>()),
    );
    doc.insert("sourceKind".into(), json!("metainfo"));
    doc.insert("metainfoBlobId".into(), json!(metainfo_blob));
    doc.insert("metainfoSize".into(), json!(file.len()));
    doc.insert("manifestBlobId".into(), json!(manifest_blob));
    doc.insert("manifestSize".into(), json!(manifest_size));
    doc.insert("private".into(), json!(meta.private));
    doc.insert("fileCount".into(), json!(manifest.files.len()));
    doc.insert("totalBytes".into(), json!(manifest.total_bytes() as f64));
    doc.insert("selectedBytes".into(), json!(selected_bytes as f64));
    doc.insert("selectedSpec".into(), json!(spec));
    doc.insert("highPrioritySpec".into(), json!(high));
    if !doc.contains_key("state") {
        doc.insert("state".into(), json!("downloading"));
    }
    Ok(doc)
}

// ---------- One torrent ----------

async fn detail(c: &Ctx<'_>, id: &str) -> Result<Response> {
    let got = c.get(id).await?;
    let (trackers, peers) = c.torrents.details(id);
    ok(
        json!({ "torrent": c.torrents.summary(&got["torrent"]), "trackers": trackers, "peers": peers }),
    )
}

async fn files(c: &Ctx<'_>, id: &str) -> Result<Response> {
    let got = c.get(id).await?;
    let row = &got["torrent"];
    let manifest = c.torrents.manifest(row).await?;
    let states = c.torrents.file_states(c.user_id, id).unwrap_or_default();
    let mut committed: HashMap<u64, String> = HashMap::new();
    for f in got["committedFiles"].as_array().into_iter().flatten() {
        if let (Some(i), Some(e)) = (f["fileIndex"].as_u64(), f["fileEntryId"].as_str()) {
            committed.insert(i, e.to_owned());
        }
    }
    let files: Vec<Value> = manifest
        .files
        .iter()
        .enumerate()
        .map(|(i, (dir, name, size))| {
            let entry = committed.get(&(i as u64)).cloned();
            let bytes = if entry.is_some() {
                *size
            } else {
                states.get(i).map(|s| s.0).unwrap_or(0).min(*size)
            };
            json!([dir, name, size, bytes, entry])
        })
        .collect();
    ok(json!({
        "torrentId": id,
        "revision": row["revision"],
        "selectedSpec": row["selectedSpec"],
        "highPrioritySpec": row["highPrioritySpec"],
        "dirs": manifest.dirs,
        "files": files,
    }))
}

async fn patch(c: &Ctx<'_>, id: &str, headers: &HeaderMap, body: Body) -> Result<Response> {
    let revision = if_match(headers)?;
    let o = body_object(body, MAX_BODY, headers).await?;
    if o.keys()
        .any(|k| !["ratioLimit", "seedMinutesLimit", "sequential"].contains(&k.as_str()))
    {
        return Err(invalid("Unknown torrent option."));
    }
    let mut doc = json!({ "id": id, "expectedRevision": revision });
    if let Some(r) = opt_number(&o, "ratioLimit", 10_000.0)? {
        doc["ratioLimit"] = json!(r);
    }
    if let Some(m) = opt_number(&o, "seedMinutesLimit", 525_600.0)? {
        doc["seedMinutesLimit"] = json!(m.floor());
    }
    if let Some(s) = opt_flag(&o, "sequential")? {
        doc["sequential"] = json!(s);
    }
    let row = c.op("setOptions", doc).await?["torrent"].clone();
    c.torrents.apply(&row).await;
    c.respond(&row)
}

async fn patch_files(c: &Ctx<'_>, id: &str, headers: &HeaderMap, body: Body) -> Result<Response> {
    let revision = if_match(headers)?;
    let o = body_object(body, 512 * 1024, headers).await?;
    let got = c.get(id).await?;
    let row = &got["torrent"];
    let manifest = c.torrents.manifest(row).await?;
    if manifest.files.is_empty() {
        return Err(invalid(
            "Choose files once the torrent's metadata is known.",
        ));
    }
    let spec =
        opt_text(&o, "selectedSpec", 200_000)?.ok_or_else(|| invalid("Invalid file selection."))?;
    let (spec, bytes, selected_count) = selection(&manifest, &spec)?;
    let high = match opt_text(&o, "highPrioritySpec", 200_000)? {
        Some(h) => selection(&manifest, &h)?.0,
        None => row["highPrioritySpec"]
            .as_str()
            .unwrap_or("none")
            .to_owned(),
    };
    let updated = c
        .op(
            "updateSelection",
            json!({ "id": id, "expectedRevision": revision, "selectedSpec": spec,
                "highPrioritySpec": high, "selectedBytes": bytes as f64, "selectedCount": selected_count }),
        )
        .await?["torrent"]
        .clone();
    c.torrents.selection_changed(&updated).await;
    c.respond(&updated)
}

/// The state a resumed torrent takes.
fn resumed_state(row: &Value) -> &'static str {
    if row["fileCount"].as_u64().unwrap_or(0) == 0 {
        "metadata"
    } else if row["selectedCount"].as_u64().unwrap_or(0) > 0
        && row["committedCount"].as_u64() >= row["selectedCount"].as_u64()
    {
        "seeding"
    } else {
        "downloading"
    }
}

async fn action_on(c: &Ctx<'_>, id: &str, revision: u32, action: &str) -> Result<Value> {
    let current = c.get(id).await?["torrent"].clone();
    let state = match action {
        "pause" => "paused",
        "recheck" if current["state"] == "paused" => "paused",
        _ => resumed_state(&current),
    };
    let row = c
        .op(
            "setState",
            json!({ "id": id, "expectedRevision": revision, "state": state }),
        )
        .await?["torrent"]
        .clone();
    if action == "recheck" {
        c.torrents.recheck(&row).await;
    } else {
        c.torrents.apply(&row).await;
    }
    Ok(row)
}

async fn remove(c: &Ctx<'_>, id: &str, revision: u32, delete_files: bool) -> Result<Value> {
    let removed = c
        .op(
            "remove",
            json!({ "id": id, "expectedRevision": revision, "deleteFiles": delete_files }),
        )
        .await?;
    c.torrents.removed(id).await;
    Ok(json!({ "removed": true, "trashedFiles": removed["trashedFiles"] }))
}

async fn bulk(c: &Ctx<'_>, headers: &HeaderMap, body: Body) -> Result<Response> {
    let o = body_object(body, MAX_BODY, headers).await?;
    let action = opt_text(&o, "action", 20)?.unwrap_or_default();
    if !["pause", "resume", "recheck", "remove"].contains(&action.as_str()) {
        return Err(invalid("Unknown bulk action."));
    }
    let ids: Vec<String> = match o.get("ids") {
        Some(Value::Array(ids)) if ids.len() <= 500 => ids
            .iter()
            .map(|v| {
                v.as_str()
                    .filter(|s| !s.is_empty() && s.len() <= 64)
                    .map(str::to_owned)
            })
            .collect::<Option<Vec<String>>>()
            .ok_or_else(|| invalid("Invalid torrent list."))?,
        _ => return Err(invalid("Invalid torrent list.")),
    };
    let delete_files = opt_flag(&o, "deleteFiles")?.unwrap_or(false);
    let mut updated = Vec::new();
    for id in ids {
        // Each at its current revision; one that fails (gone, conflict) is left out.
        let Ok(got) = c.get(&id).await else {
            continue;
        };
        let revision = got["torrent"]["revision"].as_u64().unwrap_or(0) as u32;
        let done = if action == "remove" {
            remove(c, &id, revision, delete_files).await.is_ok()
        } else {
            action_on(c, &id, revision, &action).await.is_ok()
        };
        if done {
            updated.push(id);
        }
    }
    ok(json!({ "updated": updated }))
}

async fn alt_speed(c: &Ctx<'_>, headers: &HeaderMap, body: Body) -> Result<Response> {
    let o = body_object(body, MAX_BODY, headers).await?;
    let enabled = opt_flag(&o, "enabled")?.ok_or_else(|| invalid("Invalid enabled."))?;
    let db = &c.runtime.db;
    let old = db
        .read("service_pim", json!([c.session_id, "preferences", "{}"]))
        .await?["value"]
        .take();
    let revision = old["revision"].as_u64().unwrap_or(0);
    let saved: Map<String, Value> =
        serde_json::from_str(old["value"].as_str().unwrap_or("{}")).unwrap_or_default();
    let mut change = Map::new();
    change.insert("torrentsAltSpeed".into(), json!(enabled));
    let merged = crate::preferences::merge(&saved, &change)?;
    let mut stored = saved;
    stored.extend(merged);
    let payload = json!({ "revision": revision, "value": Value::Object(stored).to_string() });
    db.call(
        "service_pim",
        json!([c.session_id, "savePreferences", payload.to_string()]),
    )
    .await?;
    c.torrents.prefs(c.session_id, c.user_id).await;
    ok(json!({ "altSpeed": enabled }))
}

// ---------- Live ----------

/// Streams the account's snapshot every second and, for the torrent the client subscribed
/// to, the files whose progress or commit changed since the last frame.
pub async fn live_socket(torrents: TorrentsRuntime, owner: String, mut socket: WebSocket) {
    let mut stop = torrents.stopping();
    let mut interval = tokio::time::interval(Duration::from_secs(1));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut subscribed: Option<String> = None;
    let mut last: Vec<(u64, Option<String>)> = Vec::new();
    loop {
        tokio::select! {
            _ = interval.tick() => {
                let frame = torrents.snapshot(&owner).to_string();
                if socket.send(Message::Text(frame.into())).await.is_err() {
                    return;
                }
                if let Some(id) = &subscribed {
                    let Some(now) = torrents.file_states(&owner, id) else {
                        subscribed = None;
                        continue;
                    };
                    let deltas = file_deltas(&last, &now);
                    last = now;
                    if !deltas.is_empty() {
                        let frame = json!({ "type": "fileDeltas", "torrentId": id, "deltas": deltas });
                        if socket.send(Message::Text(frame.to_string().into())).await.is_err() {
                            return;
                        }
                    }
                }
            }
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Text(text))) => {
                    if text.len() > 1024 {
                        return;
                    }
                    if let Ok(v) = serde_json::from_str::<Value>(text.as_str())
                        && let Some(sub) = v.get("subscribeFiles")
                    {
                        subscribed = sub.as_str().filter(|s| s.len() <= 64).map(str::to_owned);
                        last.clear();
                    }
                }
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => return,
                Some(Ok(_)) => {}
            },
            _ = stop.changed() => {
                let _ = socket.send(Message::Close(None)).await;
                return;
            }
        }
    }
}

/// `[fileIndex, downloadedBytes, fileEntryId|null]` for files that changed (all non-empty
/// ones on the first frame).
fn file_deltas(last: &[(u64, Option<String>)], now: &[(u64, Option<String>)]) -> Vec<Value> {
    now.iter()
        .enumerate()
        .filter(|(i, s)| match last.get(*i) {
            Some(prev) => prev != *s,
            None => s.0 > 0 || s.1.is_some(),
        })
        .map(|(i, (bytes, entry))| json!([i, bytes, entry]))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn if_match_reads_the_revision() {
        let mut h = HeaderMap::new();
        assert_eq!(if_match(&h).unwrap_err().status, 428);
        h.insert(header::IF_MATCH, "\"torrents:7\"".parse().unwrap());
        assert_eq!(if_match(&h).unwrap(), 7);
        h.insert(header::IF_MATCH, "\"preferences:7\"".parse().unwrap());
        assert_eq!(if_match(&h).unwrap_err().status, 412);
    }

    #[test]
    fn multipart_fields_are_read() {
        let body = b"--XyZ\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.torrent\"\r\nContent-Type: application/x-bittorrent\r\n\r\nd4:infode\r\n\r\n--XyZ\r\nContent-Disposition: form-data; name=\"options\"\r\n\r\n{\"paused\":true}\r\n--XyZ--\r\n";
        let fields = multipart_fields(body, "XyZ").unwrap();
        assert_eq!(fields["file"], b"d4:infode\r\n");
        assert_eq!(fields["options"], b"{\"paused\":true}");
        assert!(multipart_fields(b"--XyZ\r\nbroken", "XyZ").is_none());
        let mut h = HeaderMap::new();
        h.insert(
            header::CONTENT_TYPE,
            "multipart/form-data; boundary=\"XyZ\"".parse().unwrap(),
        );
        assert_eq!(boundary(&h).as_deref(), Some("XyZ"));
    }

    #[test]
    fn deltas_are_sparse() {
        let a = vec![(0, None), (5, None), (9, Some("e".to_owned()))];
        let first = file_deltas(&[], &a);
        assert_eq!(first, vec![json!([1, 5, null]), json!([2, 9, "e"])]);
        let b = vec![(0, None), (7, None), (9, Some("e".to_owned()))];
        assert_eq!(file_deltas(&a, &b), vec![json!([1, 7, null])]);
        assert!(file_deltas(&b, &b).is_empty());
    }

    #[test]
    fn selection_counts_bytes() {
        let m = Manifest {
            dirs: vec![String::new()],
            files: vec![(0, "a".into(), 3), (0, "b".into(), 4), (0, "c".into(), 5)],
        };
        assert_eq!(selection(&m, "0,2").unwrap(), ("0,2".into(), 8, 2));
        assert_eq!(selection(&m, "0-2").unwrap(), ("all".into(), 12, 3));
        assert!(selection(&m, "3").is_err());
        assert_eq!(resumed_state(&json!({ "fileCount": 0 })), "metadata");
        assert_eq!(
            resumed_state(&json!({ "fileCount": 2, "selectedCount": 2, "committedCount": 2 })),
            "seeding"
        );
        assert_eq!(
            resumed_state(&json!({ "fileCount": 2, "selectedCount": 2, "committedCount": 1 })),
            "downloading"
        );
    }
}
