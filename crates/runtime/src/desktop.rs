//! Desktop transport. Even on the same host only HTTPS carries credentials.
//! The Unix peer receives a random challenge. An authenticated request can
//! redeem it once for an open, read-only descriptor to that specific revision.
use crate::auth;
use crate::error::{AppError, Result};
use crate::http::{Runtime, Shared, ok};
use axum::{
    body::Body,
    http::{HeaderMap, Method, header},
    response::Response,
};
use base64::Engine;
use nix::sys::socket::{ControlMessage, MsgFlags, sendmsg};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::IoSlice,
    os::{
        fd::AsRawFd,
        unix::fs::{FileTypeExt, OpenOptionsExt, PermissionsExt},
    },
    path::PathBuf,
    sync::Mutex,
    time::{Duration, Instant},
};
use tokio::io::AsyncWriteExt;
use tokio::net::{UnixListener, UnixStream};

#[derive(Default)]
pub struct Local(Mutex<HashMap<String, (Instant, UnixStream)>>);

pub fn listen(
    rt: &Shared,
    path: Option<String>,
) -> std::io::Result<Option<(tokio::task::JoinHandle<()>, PathBuf)>> {
    let Some(path) = path.map(PathBuf::from) else {
        return Ok(None);
    };
    let parent = path.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
    if !path.is_absolute()
        || parent.canonicalize()? != parent
        || parent.metadata()?.permissions().mode() & 0o022 != 0
    {
        return Err(std::io::ErrorKind::PermissionDenied.into());
    }
    if let Ok(m) = path.symlink_metadata()
        && m.file_type().is_socket()
        && std::os::unix::net::UnixStream::connect(&path)
            .is_err_and(|e| e.kind() == std::io::ErrorKind::ConnectionRefused)
    {
        std::fs::remove_file(&path)?;
    }
    let listener = UnixListener::bind(&path)?;
    // The containing directory controls who can request a challenge.
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666))?;
    let rt = rt.clone();
    let task = tokio::spawn(async move {
        loop {
            let Ok((socket, _)) = listener.accept().await else {
                break;
            };
            let (challenge, _) = auth::opaque_token();
            if socket.writable().await.is_err() {
                continue;
            }
            let mut slots = rt.desktop.0.lock().unwrap();
            slots.retain(|_, (when, _)| when.elapsed() < Duration::from_secs(10));
            if slots.len() < 64
                && socket.try_write(challenge.as_bytes()).ok() == Some(challenge.len())
            {
                slots.insert(challenge, (Instant::now(), socket));
            }
        }
    });
    Ok(Some((task, path)))
}

impl Local {
    fn take(&self, key: &str) -> Result<UnixStream> {
        self.0
            .lock()
            .unwrap()
            .remove(key)
            .filter(|(t, _)| t.elapsed() < Duration::from_secs(10))
            .map(|(_, s)| s)
            .ok_or_else(AppError::invalid)
    }
}

pub async fn handle(
    rt: &Runtime,
    op: &str,
    method: &Method,
    headers: &HeaderMap,
    body: Body,
) -> Result<Response> {
    if headers.contains_key(header::ORIGIN) || headers.contains_key(header::COOKIE) {
        return Err(AppError::new("forbidden", 403));
    }
    if *method != Method::POST
        || !matches!(op, "profile" | "manifest" | "changes" | "content" | "write")
    {
        return Err(AppError::not_found());
    }
    let unauth = || AppError::new("unauthenticated", 401);
    let raw = headers
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .filter(|s| s.len() <= 2048)
        .and_then(|s| s.strip_prefix("Basic "))
        .ok_or_else(unauth)?;
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(raw)
        .map_err(|_| unauth())?;
    let (name, key) = std::str::from_utf8(&decoded)
        .ok()
        .and_then(|s| s.split_once(':'))
        .filter(|(_, k)| auth::is_token(k))
        .ok_or_else(unauth)?;
    let digest = auth::digest_token(key);
    let instance = auth::digest_token(&rt.issuer.jwks().to_string());
    if op == "write" {
        let meta = headers
            .get("x-dar-write")
            .filter(|h| h.len() < 8192)
            .ok_or_else(AppError::invalid)?;
        let decoded = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(meta.as_bytes())
            .map_err(|_| AppError::invalid())?;
        let mut p: Value = serde_json::from_slice(&decoded).map_err(|_| AppError::invalid())?;
        if p["instanceId"] != instance {
            return Err(AppError::new("conflict", 409));
        }
        let local = p
            .as_object_mut()
            .ok_or_else(AppError::invalid)?
            .remove("local");
        let proof = p.as_object_mut().unwrap().remove("localProof");
        let args = |action: &str| json!([name, digest, action, p.to_string()]);
        if p["action"] == "put" {
            let check = rt.db.call("service_desktop", args("checkWrite")).await?;
            if check["replayed"] == true {
                return ok(check);
            }
            let size = p["size"].as_u64().ok_or_else(AppError::invalid)?;
            let source = if let Some(challenge) = local {
                let proof = proof
                    .as_ref()
                    .and_then(Value::as_str)
                    .filter(|s| s.len() == 36)
                    .ok_or_else(AppError::invalid)?;
                let mut stream = rt
                    .desktop
                    .take(challenge.as_str().ok_or_else(AppError::invalid)?)?;
                stream
                    .write_all(proof.as_bytes())
                    .await
                    .map_err(|_| AppError::invalid())?;
                Body::from_stream(tokio_util::io::ReaderStream::new(stream))
            } else {
                body
            };
            let blob = tokio::time::timeout(
                Duration::from_secs(1800),
                rt.blobs.receive(source.into_data_stream(), size),
            )
            .await
            .map_err(|_| AppError::new("incompleteUpload", 408))??;
            if p["blobId"] != blob {
                return Err(AppError::new("conflict", 409));
            }
        }
        return ok(rt.db.call("service_desktop", args("publish")).await?);
    }
    let p: Value = serde_json::from_slice(
        &axum::body::to_bytes(body, 16384)
            .await
            .map_err(|_| AppError::invalid())?,
    )
    .map_err(|_| AppError::invalid())?;
    if op != "profile" && p["instanceId"] != instance {
        return Err(AppError::new("conflict", 409));
    }
    let mut result = rt
        .db
        .call("service_desktop", json!([name, digest, op, p.to_string()]))
        .await?;
    if op == "profile" {
        result["instanceId"] = json!(instance);
    }
    if op != "content" {
        return ok(result);
    }
    let entry: crate::blobs::BlobFile =
        serde_json::from_value(result).map_err(|_| AppError::internal())?;
    if p["check"] == true {
        return ok(json!({"ok":true}));
    }
    if let Some(local) = p["local"].as_str() {
        let socket = rt.desktop.take(local)?;
        let file = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(rt.blobs.path(&entry.blob_id)?)
            .map_err(|_| AppError::new("contentUnavailable", 503))?;
        if !file
            .metadata()
            .is_ok_and(|m| m.is_file() && m.len() == entry.size as u64)
        {
            return Err(AppError::new("contentUnavailable", 503));
        }
        sendmsg::<()>(
            socket.as_raw_fd(),
            &[IoSlice::new(b"F")],
            &[ControlMessage::ScmRights(&[file.as_raw_fd()])],
            MsgFlags::MSG_NOSIGNAL,
            None,
        )
        .map_err(|_| AppError::internal())?;
        return ok(json!({"ok":true}));
    }
    rt.blobs
        .download(&Method::GET, headers, &entry, false)
        .await
}
