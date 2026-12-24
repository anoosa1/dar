//! Immutable local content named by its SHA-256 (`runtime/files/blobs.ts`): a receive hashes
//! into a private temporary file, then links it under its digest or keeps the identical
//! content already stored. Downloads support one byte range and conditional requests.

use std::path::{Path, PathBuf};

use axum::body::Body;
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::Response;
use futures_util::{Stream, StreamExt};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio_util::io::ReaderStream;

use crate::error::{AppError, Result};

/// Buffer size for streaming files over HTTP responses.
pub(crate) const STREAM_BUF_SIZE: usize = 128 * 1024;
/// Buffer size for sequential disk writes and hashing.
const WRITE_BUF_SIZE: usize = 256 * 1024;

pub fn is_blob_id(id: &str) -> bool {
    id.len() == 64 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Media workers get a digest from the module, never a client-supplied path.
pub(crate) fn media_source(root: &Path, id: &str) -> Result<PathBuf> {
    if !is_blob_id(id) {
        return Err(AppError::new("invalidBlobId", 400));
    }
    let path = root.join("blobs").join(id);
    if !std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) {
        return Err(AppError::new("contentUnavailable", 503));
    }
    Ok(path)
}

/// Bytes are immutable, but permission to reuse them can change on any request.
pub(crate) fn private_cache(locked: bool) -> &'static str {
    if locked {
        "private, no-store"
    } else {
        "private, no-cache"
    }
}

pub(crate) fn hex_sha256(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

pub(crate) fn etag_matches(headers: &HeaderMap, tag: &str) -> bool {
    headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            v.split(',').any(|part| {
                let t = part.trim();
                !t.is_empty() && (t == tag || t == "*")
            })
        })
}

async fn touch_file(path: PathBuf) -> Result<()> {
    tokio::task::spawn_blocking(move || {
        let f = std::fs::OpenOptions::new()
            .read(true)
            .open(&path)
            .map_err(|_| AppError::new("contentUnavailable", 503))?;
        let now = std::time::SystemTime::now();
        f.set_times(
            std::fs::FileTimes::new()
                .set_accessed(now)
                .set_modified(now),
        )
        .map_err(|_| AppError::internal())
    })
    .await
    .map_err(|_| AppError::internal())?
}

async fn hash_file(path: &Path) -> std::io::Result<String> {
    let mut file = tokio::fs::File::open(path).await?;
    let mut hash = Sha256::new();
    let mut buf = vec![0u8; WRITE_BUF_SIZE];
    loop {
        let n = file.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    Ok(hex_sha256(&hash.finalize()))
}

/// A downloadable file as the module describes it (`service_download`).
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlobFile {
    pub id: String,
    pub name: String,
    pub blob_id: String,
    pub size: f64,
    pub media_type: String,
    pub revision: u32,
    /// Inside the Locked folder: never kept by browser caches.
    #[serde(default)]
    pub locked: bool,
}

/// Content linked or used within this long is never removed: its upload may be about to record it.
pub const GRACE_MS: u128 = 2 * 3_600_000;

#[derive(Clone)]
pub struct Blobs {
    pub space: crate::staging::Space,
    directory: PathBuf,
    uploads: PathBuf,
    grace_ms: u128,
    /// Storing content under a digest and removing that digest never overlap.
    turns: std::sync::Arc<
        std::sync::Mutex<std::collections::HashMap<String, std::sync::Arc<tokio::sync::Mutex<()>>>>,
    >,
}

impl Blobs {
    pub fn open(root: &Path) -> std::io::Result<Blobs> {
        let directory = root.join("blobs");
        let uploads = root.join("uploads");
        std::fs::create_dir_all(&directory)?;
        std::fs::create_dir_all(&uploads)?;
        Ok(Blobs {
            space: Default::default(),
            directory,
            uploads,
            grace_ms: GRACE_MS,
            turns: Default::default(),
        })
    }

    pub(crate) async fn turn(&self, id: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let lock = {
            let mut turns = self.turns.lock().expect("turns");
            turns.retain(|_, l| std::sync::Arc::strong_count(l) > 1);
            turns.entry(id.to_owned()).or_default().clone()
        };
        lock.lock_owned().await
    }

    async fn sync_directory(&self) {
        if let Ok(dir) = tokio::fs::File::open(&self.directory).await {
            let _ = dir.sync_all().await;
        }
    }

    /// Removes temporary upload files a stopped runtime left behind (`recover`).
    pub async fn recover(&self) -> std::io::Result<()> {
        let mut entries = tokio::fs::read_dir(&self.uploads).await?;
        while let Some(entry) = entries.next_entry().await? {
            let name = entry.file_name().to_string_lossy().into_owned();
            // Older Torrent workers prefixed their temporary snapshots.
            let name = name.strip_prefix("torrent-").unwrap_or(&name);
            let ok = name.strip_suffix(".tmp").is_some_and(|id| {
                id.len() == 36
                    && id
                        .bytes()
                        .all(|b| matches!(b, b'a'..=b'f' | b'0'..=b'9' | b'-'))
            });
            if !ok {
                return Err(std::io::Error::other("Unrecognized temporary upload file."));
            }
            tokio::fs::remove_file(entry.path()).await?;
        }
        Ok(())
    }

    fn settled_enough(&self, meta: &std::fs::Metadata) -> bool {
        let age = meta
            .modified()
            .ok()
            .and_then(|m| m.elapsed().ok())
            .map_or(0, |d| d.as_millis());
        age >= self.grace_ms
    }

    /// Removes content nothing linked or used within the grace period; false when it was kept.
    pub async fn remove(&self, id: &str) -> Result<bool> {
        let target = self.path(id)?;
        let _turn = self.turn(id).await;
        let meta = match tokio::fs::symlink_metadata(&target).await {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(true),
            Err(_) => return Err(AppError::internal()),
        };
        if !meta.is_file() {
            return Err(AppError::internal());
        }
        if !self.settled_enough(&meta) {
            return Ok(false);
        }
        tokio::fs::remove_file(&target)
            .await
            .map_err(|_| AppError::internal())?;
        self.sync_directory().await;
        Ok(true)
    }

    /// Stored content past its grace period, by name (for the orphan sweep).
    pub async fn settled(&self) -> Vec<String> {
        let mut out = Vec::new();
        let Ok(mut entries) = tokio::fs::read_dir(&self.directory).await else {
            return out;
        };
        while let Ok(Some(entry)) = entries.next_entry().await {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !is_blob_id(&name) {
                continue;
            }
            if let Ok(meta) = tokio::fs::symlink_metadata(entry.path()).await
                && meta.is_file()
                && self.settled_enough(&meta)
            {
                out.push(name);
            }
        }
        out
    }

    pub fn path(&self, id: &str) -> Result<PathBuf> {
        if !is_blob_id(id) {
            return Err(AppError::new("invalidBlobId", 400));
        }
        Ok(self.directory.join(id))
    }

    async fn verify_and_touch(&self, target: &Path, expected_size: u64) -> Result<()> {
        let meta = tokio::fs::symlink_metadata(target)
            .await
            .map_err(|_| AppError::new("contentUnavailable", 503))?;
        if !meta.is_file() || meta.len() != expected_size {
            return Err(AppError::new("contentUnavailable", 503));
        }
        touch_file(target.to_path_buf()).await
    }

    /// Marks an existing blob as recently used after verifying its regular-file size.
    pub async fn touch(&self, id: &str, expected_size: u64) -> Result<String> {
        let target = self.path(id)?;
        let _turn = self.turn(id).await;
        self.verify_and_touch(&target, expected_size).await?;
        Ok(id.to_owned())
    }

    /// Stores a file already on disk into the blob store by hard-linking when possible.
    pub async fn ingest_file(
        &self,
        source: &Path,
        expected_size: u64,
        known_digest: Option<&str>,
    ) -> Result<String> {
        let meta = tokio::fs::symlink_metadata(source)
            .await
            .map_err(|_| AppError::new("contentUnavailable", 503))?;
        if !meta.is_file() {
            return Err(AppError::new("contentUnavailable", 503));
        }
        if meta.len() > expected_size {
            return Err(AppError::new("uploadTooLarge", 413));
        }
        if meta.len() != expected_size {
            return Err(AppError::new("incompleteUpload", 400));
        }
        let digest = match known_digest.filter(|d| is_blob_id(d)) {
            Some(d) => d.to_owned(),
            None => hash_file(source).await.map_err(|_| AppError::internal())?,
        };
        let target = self.path(&digest)?;
        {
            let _turn = self.turn(&digest).await;
            if tokio::fs::symlink_metadata(&target).await.is_ok() {
                self.verify_and_touch(&target, expected_size).await?;
                return Ok(digest);
            }
            let f = tokio::fs::File::open(source)
                .await
                .map_err(|_| AppError::internal())?;
            f.sync_all().await.map_err(|_| AppError::internal())?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = tokio::fs::set_permissions(source, std::fs::Permissions::from_mode(0o600)).await;
            }
            drop(f);
            match tokio::fs::hard_link(source, &target).await {
                Ok(()) => {
                    self.sync_directory().await;
                    return Ok(digest);
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    self.verify_and_touch(&target, expected_size).await?;
                    return Ok(digest);
                }
                Err(e)
                    if e.kind() == std::io::ErrorKind::CrossesDevices
                        || e.raw_os_error() == Some(18) => {}
                Err(_) => return Err(AppError::internal()),
            }
        }
        let f = tokio::fs::File::open(source)
            .await
            .map_err(|_| AppError::internal())?;
        self.receive(ReaderStream::with_capacity(f, STREAM_BUF_SIZE), expected_size)
            .await
    }

    /// Stores exactly `size` bytes from `source`; returns their digest.
    pub async fn receive<S, E>(&self, source: S, size: u64) -> Result<String>
    where
        S: Stream<Item = std::result::Result<axum::body::Bytes, E>> + Unpin,
    {
        self.receive_named(source, size, None).await
    }

    /// `receive`, with the temporary file named after an upload reservation (`uploads/<id>.tmp`,
    /// as the TypeScript runtime named it), so an interrupted upload is identifiable on disk.
    pub async fn receive_named<S, E>(
        &self,
        mut source: S,
        size: u64,
        reservation: Option<(&crate::db::Database, &str, &str)>,
    ) -> Result<String>
    where
        S: Stream<Item = std::result::Result<axum::body::Bytes, E>> + Unpin,
    {
        let temporary = self.uploads.join(format!(
            "{}.tmp",
            reservation.map_or_else(crate::auth::uuid, |(_, _, id)| id.to_owned())
        ));
        // Only the request that created this path may remove it on exit.
        let mut file = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)
            .await
            .map_err(|_| AppError::internal())?;
        let result = async {
            let (mut hash, mut written) = (Sha256::new(), 0u64);
            let mut renewed = tokio::time::Instant::now();
            while let Some(chunk) = source.next().await {
                let chunk = chunk.map_err(|_| {
                    AppError::with("incompleteUpload", 400, "The upload was interrupted.")
                })?;
                written += chunk.len() as u64;
                if written > size {
                    return Err(AppError::new("uploadTooLarge", 413));
                }
                hash.update(&chunk);
                file.write_all(&chunk)
                    .await
                    .map_err(|_| AppError::internal())?;
                if let Some((db, session, id)) = reservation
                    && !chunk.is_empty()
                    && renewed.elapsed() >= std::time::Duration::from_secs(15 * 60)
                {
                    let upload = db
                        .call("service_upload", serde_json::json!([session, id]))
                        .await?;
                    if upload["state"] != "uploading" {
                        return Err(AppError::new("conflict", 409));
                    }
                    renewed = tokio::time::Instant::now();
                }
            }
            if written != size {
                return Err(AppError::new("incompleteUpload", 400));
            }
            let digest = hex_sha256(&hash.finalize());
            let target = self.path(&digest)?;
            let _turn = self.turn(&digest).await;
            // Skip fsyncing the temporary file when identical content is already stored.
            if tokio::fs::symlink_metadata(&target).await.is_ok() {
                drop(file);
                self.verify_and_touch(&target, size).await?;
                return Ok(digest);
            }
            file.sync_all().await.map_err(|_| AppError::internal())?;
            drop(file);
            // Identical content already stored is kept and marked used now; a new name is linked and its directory flushed.
            match tokio::fs::hard_link(&temporary, &target).await {
                Ok(()) => self.sync_directory().await,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    self.verify_and_touch(&target, size).await?;
                }
                Err(_) => return Err(AppError::internal()),
            }
            Ok(digest)
        }
        .await;
        let _ = tokio::fs::remove_file(&temporary).await;
        result
    }

    /// Stores an in-memory buffer as an immutable blob; returns its SHA-256 digest.
    pub async fn store_bytes(&self, data: impl Into<axum::body::Bytes>) -> Result<String> {
        let bytes = data.into();
        let len = bytes.len() as u64;
        let digest = hex_sha256(&Sha256::digest(&bytes));
        let target = self.path(&digest)?;
        {
            let _turn = self.turn(&digest).await;
            if tokio::fs::symlink_metadata(&target).await.is_ok() {
                self.verify_and_touch(&target, len).await?;
                return Ok(digest);
            }
        }
        let stream =
            futures_util::stream::once(
                async move { Ok::<axum::body::Bytes, std::io::Error>(bytes) },
            );
        self.receive(Box::pin(stream), len).await
    }

    /// Sends a file: attachments by default, inline only for types browsers render safely.
    pub async fn download(
        &self,
        method: &Method,
        headers: &HeaderMap,
        entry: &BlobFile,
        preview: bool,
    ) -> Result<Response> {
        let path = self.path(&entry.blob_id)?;
        let size = entry.size as u64;
        let meta = tokio::fs::symlink_metadata(&path)
            .await
            .map_err(|_| AppError::new("contentUnavailable", 503))?;
        if !meta.is_file() || meta.len() != size {
            return Err(AppError::new("contentUnavailable", 503));
        }
        let etag = format!("\"{}:{}:{}\"", entry.id, entry.revision, entry.blob_id);
        let cache = private_cache(entry.locked);
        let inline_types = [
            "image/png",
            "image/jpeg",
            "image/gif",
            "image/webp",
            "image/avif",
            "text/plain",
            "application/pdf",
            "video/mp4",
            "video/webm",
            "video/ogg",
            "audio/mpeg",
            "audio/mp4",
            "audio/ogg",
            "audio/wav",
            "audio/webm",
            "audio/flac",
            "audio/aac",
            "audio/x-wav",
            "audio/x-flac",
        ];
        let inline = preview && inline_types.contains(&entry.media_type.as_str());
        let mut response = Response::builder()
            .header(header::ETAG, &etag)
            .header(header::CACHE_CONTROL, cache)
            .header(header::ACCEPT_RANGES, "bytes")
            .header(
                header::CONTENT_TYPE,
                if inline {
                    entry.media_type.as_str()
                } else {
                    "application/octet-stream"
                },
            )
            .header(
                header::CONTENT_DISPOSITION,
                format!(
                    "{}; filename*=UTF-8''{}",
                    if inline { "inline" } else { "attachment" },
                    encode_filename(&entry.name)
                ),
            );
        if inline {
            response = response.header(
                header::CONTENT_SECURITY_POLICY,
                "sandbox; default-src 'none'; frame-ancestors 'self'",
            );
        }
        if etag_matches(headers, etag.as_str()) {
            return Ok(response
                .status(StatusCode::NOT_MODIFIED)
                .body(Body::empty())
                .expect("response"));
        }
        let (mut start, mut end, mut status) = (0u64, size.saturating_sub(1), StatusCode::OK);
        let range = headers.get(header::RANGE).and_then(|v| v.to_str().ok());
        let if_range = headers.get(header::IF_RANGE).and_then(|v| v.to_str().ok());
        if let Some(range) = range.filter(|_| if_range.is_none_or(|r| r == etag)) {
            let invalid = || AppError::new("invalidRange", 416);
            let spec = range.strip_prefix("bytes=").ok_or_else(invalid)?;
            let (from, to) = spec.split_once('-').ok_or_else(invalid)?;
            if from.is_empty() && to.is_empty() || size == 0 {
                return Err(invalid());
            }
            if from.is_empty() {
                let suffix: u64 = to.parse().map_err(|_| invalid())?;
                if suffix == 0 {
                    return Err(invalid());
                }
                start = size.saturating_sub(suffix);
            } else {
                start = from.parse().map_err(|_| invalid())?;
                if !to.is_empty() {
                    end = end.min(to.parse().map_err(|_| invalid())?);
                }
            }
            if start > end || start >= size {
                return Err(invalid());
            }
            status = StatusCode::PARTIAL_CONTENT;
            response =
                response.header(header::CONTENT_RANGE, format!("bytes {start}-{end}/{size}"));
        }
        let length = if size == 0 { 0 } else { end - start + 1 };
        response = response
            .status(status)
            .header(header::CONTENT_LENGTH, length);
        if method == Method::HEAD || size == 0 {
            return Ok(response.body(Body::empty()).expect("response"));
        }
        let mut file = tokio::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)
            .await
            .map_err(|_| AppError::new("contentUnavailable", 503))?;
        file.seek(std::io::SeekFrom::Start(start))
            .await
            .map_err(|_| AppError::internal())?;
        let stream = ReaderStream::with_capacity(file.take(length), STREAM_BUF_SIZE);
        Ok(response.body(Body::from_stream(stream)).expect("response"))
    }
}

/// Streams a local file with byte ranges, conditional 304 support, and a strong ETag.
pub(crate) async fn send_local_file(
    method: &Method,
    headers: &HeaderMap,
    file: &Path,
    content_type: &str,
    tag: &str,
    cache: &str,
) -> std::io::Result<Response> {
    let meta = tokio::fs::symlink_metadata(file).await?;
    if !meta.is_file() {
        return Err(std::io::Error::other("Expected a regular file."));
    }
    let size = meta.len();
    if etag_matches(headers, tag) {
        return Ok(Response::builder()
            .status(StatusCode::NOT_MODIFIED)
            .header(header::ETAG, tag)
            .header(header::CACHE_CONTROL, cache)
            .body(Body::empty())
            .expect("response"));
    }
    let (mut start, mut end, mut status) = (0u64, size.saturating_sub(1), StatusCode::OK);
    let range = headers.get(header::RANGE).and_then(|v| v.to_str().ok());
    let if_range = headers.get(header::IF_RANGE).and_then(|v| v.to_str().ok());
    let mut content_range = None;
    if let Some(range) = range.filter(|_| if_range.is_none_or(|r| r == tag)) {
        let invalid = || {
            Response::builder()
                .status(StatusCode::RANGE_NOT_SATISFIABLE)
                .header(header::CONTENT_RANGE, format!("bytes */{size}"))
                .body(Body::empty())
                .expect("response")
        };
        let Some(spec) = range.strip_prefix("bytes=") else {
            return Ok(invalid());
        };
        let Some((from, to)) = spec.split_once('-') else {
            return Ok(invalid());
        };
        let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
        if !digits(from) || !digits(to) || (from.is_empty() && to.is_empty()) || size == 0 {
            return Ok(invalid());
        }
        if from.is_empty() {
            let Ok(suffix) = to.parse::<u64>() else {
                return Ok(invalid());
            };
            if suffix == 0 {
                return Ok(invalid());
            }
            start = size.saturating_sub(suffix);
        } else {
            let Ok(s) = from.parse::<u64>() else {
                return Ok(invalid());
            };
            start = s;
            if !to.is_empty() {
                let Ok(e) = to.parse::<u64>() else {
                    return Ok(invalid());
                };
                end = end.min(e);
            }
        }
        if start > end || start >= size {
            return Ok(invalid());
        }
        status = StatusCode::PARTIAL_CONTENT;
        content_range = Some(format!("bytes {start}-{end}/{size}"));
    }
    let length = if size == 0 { 0 } else { end - start + 1 };
    let mut builder = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::ETAG, tag)
        .header(header::CACHE_CONTROL, cache)
        .header(header::ACCEPT_RANGES, "bytes")
        .header("x-content-type-options", "nosniff")
        .header(header::CONTENT_SECURITY_POLICY, "default-src 'none'")
        .header(header::CONTENT_LENGTH, length);
    if let Some(cr) = content_range {
        builder = builder.header(header::CONTENT_RANGE, cr);
    }
    if *method == Method::HEAD || size == 0 {
        return Ok(builder.body(Body::empty()).expect("response"));
    }
    let mut f = tokio::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(file)
        .await?;
    f.seek(std::io::SeekFrom::Start(start)).await?;
    let stream = ReaderStream::with_capacity(f.take(length), STREAM_BUF_SIZE);
    Ok(builder.body(Body::from_stream(stream)).expect("response"))
}

/// `encodeURIComponent`, then the characters it leaves that RFC 5987 does not allow.
fn encode_filename(name: &str) -> String {
    let mut out = String::new();
    for byte in name.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'!' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn receives_by_digest_and_rejects_wrong_sizes() {
        let root = std::env::temp_dir().join(format!("dar-blobs-{}", crate::auth::uuid()));
        let blobs = Blobs::open(&root).unwrap();
        let chunks = || {
            futures_util::stream::iter(vec![
                Ok::<_, std::io::Error>(axum::body::Bytes::from_static(b"hel")),
                Ok(axum::body::Bytes::from_static(b"lo")),
            ])
        };
        let digest = blobs.receive(chunks(), 5).await.unwrap();
        assert_eq!(
            digest,
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );
        assert_eq!(
            blobs.receive(chunks(), 5).await.unwrap(),
            digest,
            "identical content is kept"
        );
        assert_eq!(blobs.receive(chunks(), 4).await.unwrap_err().status, 413);
        assert_eq!(blobs.receive(chunks(), 6).await.unwrap_err().status, 400);
        assert_eq!(
            std::fs::read_dir(root.join("uploads")).unwrap().count(),
            0,
            "temporary files are removed"
        );
        // Content used again within the grace period stays; settled content goes.
        assert!(!blobs.remove(&digest).await.unwrap());
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(3 * 3600);
        std::fs::File::options()
            .write(true)
            .open(blobs.path(&digest).unwrap())
            .unwrap()
            .set_modified(old)
            .unwrap();
        assert_eq!(blobs.settled().await, vec![digest.clone()]);
        assert!(blobs.remove(&digest).await.unwrap());
        assert!(blobs.settled().await.is_empty());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn filenames_encode_like_the_node_runtime() {
        assert_eq!(encode_filename("a b(1)'.txt"), "a%20b%281%29%27.txt");
    }

    #[tokio::test]
    async fn touch_ingest_store_dedup_and_download_caching() {
        let root = std::env::temp_dir().join(format!("dar-blobs-extra-{}", crate::auth::uuid()));
        let blobs = Blobs::open(&root).unwrap();

        let d1 = blobs.store_bytes(&b"hello dar"[..]).await.unwrap();
        let d2 = blobs.store_bytes(&b"hello dar"[..]).await.unwrap();
        assert_eq!(d1, d2);
        assert_eq!(blobs.touch(&d1, 9).await.unwrap(), d1);
        assert_eq!(blobs.touch(&d1, 10).await.unwrap_err().status, 503);

        let src = root.join("stage.bin");
        std::fs::write(&src, b"ingested blob").unwrap();
        let d3 = blobs.ingest_file(&src, 13, None).await.unwrap();
        let d4 = blobs.ingest_file(&src, 13, Some(&d3)).await.unwrap();
        assert_eq!(d3, d4);
        assert!(blobs.path(&d3).unwrap().exists());
        assert_eq!(
            std::fs::read(blobs.path(&d3).unwrap()).unwrap(),
            b"ingested blob"
        );

        let entry = BlobFile {
            id: "file-1".into(),
            name: "photo.png".into(),
            blob_id: d1.clone(),
            size: 9.0,
            media_type: "image/png".into(),
            revision: 3,
            locked: false,
        };
        let resp = blobs
            .download(&Method::GET, &HeaderMap::new(), &entry, true)
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(resp.headers()[header::CACHE_CONTROL], "private, no-cache");
        let etag = resp.headers()[header::ETAG].to_str().unwrap().to_owned();

        let mut cond = HeaderMap::new();
        cond.insert(header::IF_NONE_MATCH, etag.parse().unwrap());
        let resp304 = blobs
            .download(&Method::GET, &cond, &entry, true)
            .await
            .unwrap();
        assert_eq!(resp304.status(), StatusCode::NOT_MODIFIED);

        let locked = BlobFile {
            locked: true,
            ..entry
        };
        let resp_locked = blobs
            .download(&Method::GET, &HeaderMap::new(), &locked, true)
            .await
            .unwrap();
        assert_eq!(
            resp_locked.headers()[header::CACHE_CONTROL],
            "private, no-store"
        );

        std::fs::remove_dir_all(root).unwrap();
    }
}
