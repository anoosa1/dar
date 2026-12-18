//! Recoverable, single-file drafts for installed apps. Only the small manifest
//! changes in place. An interrupted write leaves either the old or new version.
use super::{BlobFile, directory, unavailable};
use crate::auth::is_uuid;
use crate::error::{AppError, Result};
use crate::http::{Api, Runtime, json_ok};
use crate::root;
use axum::body::Body;
use axum::http::{Method, header};
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::fs::{self, File, OpenOptions};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use tokio::io::AsyncWriteExt;
use tokio_util::io::ReaderStream;

const MAX_FILE: u64 = 64 * 1024 * 1024;
const MAX_TOTAL: u64 = 256 * 1024 * 1024;
const MAX_DRAFTS: usize = 32;

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields, rename_all_fields = "camelCase")]
pub enum Start {
    Checkout {
        file_id: String,
        expected_revision: u32,
    },
    Create {
        parent_id: String,
        name: String,
        media_type: String,
    },
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Draft {
    id: String,
    revision: u32,
    file_id: String,
    expected_revision: u32,
    parent_id: String,
    name: String,
    media_type: String,
    size: u64,
}

#[derive(Serialize, Deserialize)]
struct Record {
    draft: Draft,
    data: String,
}

fn regular(path: &Path, limit: u64) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .map_err(|_| unavailable())?;
    let meta = file.metadata().map_err(|_| unavailable())?;
    if !meta.is_file() || meta.len() > limit {
        return Err(unavailable());
    }
    Ok(file)
}

// Called under the same gate as save/discard. Never infer a deletion when a
// manifest is unreadable. Only reclaim our own unreferenced generations.
fn recover(path: &Path) -> Result<Vec<Record>> {
    let mut records = Vec::new();
    let mut garbage = Vec::new();
    for entry in fs::read_dir(path).map_err(|_| unavailable())? {
        let entry = entry.map_err(|_| unavailable())?;
        let name = entry.file_name();
        let name = name.to_str().ok_or_else(unavailable)?;
        if let Some(id) = name.strip_suffix(".json") {
            let record: Record = serde_json::from_reader(regular(&entry.path(), 16384)?)
                .map_err(|_| unavailable())?;
            if !is_uuid(id)
                || record.draft.id != id
                || !is_uuid(&record.data)
                || record.draft.size > MAX_FILE
                || records.len() >= MAX_DRAFTS
            {
                return Err(unavailable());
            }
            records.push(record);
        } else if name.strip_suffix(".data").is_some_and(is_uuid)
            || name
                .strip_suffix(".tmp")
                .and_then(|n| n.split_once(".json."))
                .is_some_and(|(id, nonce)| is_uuid(id) && is_uuid(nonce))
        {
            garbage.push(name.to_owned());
        }
    }
    for name in garbage {
        if !records
            .iter()
            .any(|r| name.strip_suffix(".data") == Some(&r.data))
        {
            fs::remove_file(path.join(name)).map_err(|_| unavailable())?;
        }
    }
    records.sort_by(|a, b| a.draft.id.cmp(&b.draft.id));
    Ok(records)
}

pub struct Workspaces<'a> {
    runtime: &'a Runtime,
    owner: &'a str,
    app: &'a str,
    session: &'a str,
    path: PathBuf,
    records: Vec<Record>,
    _gate: tokio::sync::OwnedMutexGuard<()>,
}

impl<'a> Workspaces<'a> {
    pub async fn open(
        runtime: &'a Runtime,
        owner: &'a str,
        session: &'a str,
        app: &'a str,
    ) -> Result<Self> {
        runtime.installed.allows(app, "files:workspace")?;
        let gate = runtime
            .blobs
            .turn(&format!("workspace:{owner}:{app}"))
            .await;
        let mut scope = Self {
            runtime,
            owner,
            session,
            app,
            path: PathBuf::new(),
            records: Vec::new(),
            _gate: gate,
        };
        if scope.call("access", json!({})).await?["owner"] != owner {
            return Err(AppError::new("forbidden", 403));
        }
        scope.path = directory(&runtime.root, &["workspaces", owner, app])?;
        scope.records = recover(&scope.path)?;
        Ok(scope)
    }

    async fn call(&self, action: &str, mut doc: Value) -> Result<Value> {
        doc["owner"] = json!(self.owner);
        self.runtime
            .db
            .call(
                "service_app_data",
                json!([
                    self.session,
                    self.app,
                    "workspace",
                    action,
                    0,
                    1,
                    doc.to_string()
                ]),
            )
            .await
    }

    pub fn list(&self) -> Vec<&Draft> {
        self.records.iter().map(|r| &r.draft).collect()
    }

    fn find(&self, id: &str, revision: u32) -> Result<&Record> {
        let record = self
            .records
            .iter()
            .find(|r| r.draft.id == id)
            .ok_or_else(AppError::not_found)?;
        if revision != record.draft.revision {
            return Err(AppError::new("conflict", 409));
        }
        Ok(record)
    }

    fn data(&self, key: &str) -> PathBuf {
        self.path.join(format!("{key}.data"))
    }

    fn manifest(&self, id: &str) -> PathBuf {
        self.path.join(format!("{id}.json"))
    }

    fn reserve(&self, size: u64, previous: u64) -> Result<super::Reservation> {
        let used: u64 = self.records.iter().map(|r| r.draft.size).sum();
        if size > MAX_FILE || used - previous + size > MAX_TOTAL {
            return Err(AppError::new("operationTooLarge", 413));
        }
        self.runtime.blobs.space.reserve(&self.path, size)
    }

    fn save(&mut self, draft: Draft, data: String) -> Result<Draft> {
        let next = Record {
            draft: draft.clone(),
            data,
        };
        let bytes = serde_json::to_vec(&next).map_err(|_| AppError::internal())?;
        root::sync_directory(&self.path).map_err(|_| unavailable())?;
        root::write_durable_file(&self.manifest(&draft.id), &bytes).map_err(|_| unavailable())?;
        if let Some(i) = self.records.iter().position(|r| r.draft.id == draft.id) {
            let old = self.records.swap_remove(i);
            let _ = fs::remove_file(self.data(&old.data));
        }
        self.records.push(next);
        Ok(draft)
    }

    pub async fn start(&mut self, input: Start) -> Result<Draft> {
        if self.records.len() >= MAX_DRAFTS {
            return Err(AppError::new("operationTooLarge", 413));
        }
        let id = root::uuid();
        let data = root::uuid();
        let target = self.data(&data);
        let draft = match input {
            Start::Checkout {
                file_id,
                expected_revision,
            } => {
                let meta = self
                    .call(
                        "checkout",
                        json!({
                            "fileId":file_id,"expectedRevision":expected_revision
                        }),
                    )
                    .await?;
                let parent_id = meta["parentId"]
                    .as_str()
                    .ok_or_else(AppError::internal)?
                    .to_owned();
                let source: BlobFile =
                    serde_json::from_value(meta).map_err(|_| AppError::internal())?;
                let size = source.size as u64;
                let _space = self.reserve(size, 0)?;
                super::checkout(&self.runtime.root, &source, &target).await?;
                Draft {
                    id,
                    revision: 1,
                    file_id,
                    expected_revision,
                    parent_id,
                    name: source.name,
                    media_type: source.media_type,
                    size,
                }
            }
            Start::Create {
                parent_id,
                name,
                media_type,
            } => {
                let draft = Draft {
                    id,
                    revision: 1,
                    file_id: root::uuid(),
                    expected_revision: 0,
                    parent_id,
                    name,
                    media_type,
                    size: 0,
                };
                self.call("create", json!(draft)).await?;
                root::create_durable_file(&target, &[]).map_err(|_| unavailable())?;
                draft
            }
        };
        self.save(draft, data)
    }

    pub fn read(&self, id: &str, revision: u32) -> Result<File> {
        let record = self.find(id, revision)?;
        let file = regular(&self.data(&record.data), record.draft.size)?;
        if file.metadata().map_err(|_| unavailable())?.len() != record.draft.size {
            return Err(unavailable());
        }
        Ok(file)
    }

    pub async fn write(&mut self, id: &str, revision: u32, size: u64, body: Body) -> Result<Draft> {
        let mut next = self.find(id, revision)?.draft.clone();
        let _space = self.reserve(size, next.size)?;
        let key = root::uuid();
        let mut file = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(self.data(&key))
            .await
            .map_err(|_| unavailable())?;
        let mut stream = body.into_data_stream();
        let mut left = size;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|_| AppError::invalid())?;
            left = left
                .checked_sub(chunk.len() as u64)
                .ok_or_else(AppError::invalid)?;
            file.write_all(&chunk).await.map_err(|_| unavailable())?;
        }
        if left != 0 {
            return Err(AppError::new("incompleteUpload", 400));
        }
        file.flush().await.map_err(|_| unavailable())?;
        file.sync_all().await.map_err(|_| unavailable())?;
        next.size = size;
        next.revision = revision.checked_add(1).ok_or_else(AppError::invalid)?;
        self.save(next, key)
    }

    pub async fn publish(&mut self, id: &str, revision: u32) -> Result<Value> {
        let record = self.find(id, revision)?;
        let size = record.draft.size;
        let src = self.data(&record.data);
        let uploads = self.runtime.root.join("uploads");
        let _space = self.runtime.blobs.space.reserve(&uploads, size)?;
        let blob = super::snapshot(&self.runtime.blobs, &uploads, size, move |out| {
            super::copy(&src, out, size)
        })
        .await?;
        let mut doc = json!(record.draft);
        doc["blobId"] = json!(blob);
        let result = self.call("publish", doc).await?;
        self.discard(id, revision)?;
        Ok(result)
    }

    pub fn discard(&mut self, id: &str, revision: u32) -> Result<()> {
        let data = self.data(&self.find(id, revision)?.data);
        fs::remove_file(self.manifest(id)).map_err(|_| unavailable())?;
        root::sync_directory(&self.path).map_err(|_| unavailable())?;
        self.records.retain(|r| r.draft.id != id);
        let _ = fs::remove_file(data);
        Ok(())
    }
}

pub async fn handle(r: &Api<'_>, app: &str, tail: &str, body: Body) -> Result<Response> {
    let parts: Vec<_> = tail.split('/').collect();
    if parts.len() == 1 && *r.method == Method::POST {
        r.runtime.installed.allows(app, "files:workspace")?;
        let doc = Value::Object(r.body(body, 4096).await?);
        let input = serde_json::from_value(doc).map_err(|_| AppError::invalid())?;
        let mut scope = Workspaces::open(r.runtime, r.user_id(), r.session_id(), app).await?;
        return Ok(json_ok(&json!(scope.start(input).await?)));
    }
    let mut scope = Workspaces::open(r.runtime, r.user_id(), r.session_id(), app).await?;
    if parts.len() == 1 {
        return match *r.method {
            Method::GET => Ok(json_ok(&json!({"items":scope.list()}))),
            _ => Err(AppError::new("methodNotAllowed", 405)),
        };
    }
    let revision = r
        .headers
        .get(header::IF_MATCH)
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.strip_prefix('"'))
        .and_then(|s| s.strip_suffix('"'))
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| AppError::new("preconditionRequired", 428))?;
    match (r.method, parts.as_slice()) {
        (&Method::GET, [_, id, "content"]) => {
            let file = tokio::fs::File::from_std(scope.read(id, revision)?);
            Ok((
                [
                    (header::CONTENT_TYPE, "application/octet-stream"),
                    (header::CACHE_CONTROL, "no-store"),
                ],
                Body::from_stream(ReaderStream::new(file)),
            )
                .into_response())
        }
        (&Method::PUT, [_, id, "content"]) => {
            let size = r
                .headers
                .get(header::CONTENT_LENGTH)
                .and_then(|h| h.to_str().ok())
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| AppError::new("lengthRequired", 411))?;
            let draft = tokio::time::timeout(
                std::time::Duration::from_secs(120),
                scope.write(id, revision, size, body),
            )
            .await
            .map_err(|_| AppError::new("timeout", 408))??;
            Ok(json_ok(&json!(draft)))
        }
        (&Method::POST, [_, id, "publish"]) => Ok(json_ok(&scope.publish(id, revision).await?)),
        (&Method::DELETE, [_, id]) => {
            scope.discard(id, revision)?;
            Ok(json_ok(&Value::Null))
        }
        _ => Err(AppError::not_found()),
    }
}
