//! Writing corrected tags into an audio file, as a new version of it in Files.

use std::path::Path;

use serde_json::{Value, json};

use super::probe::input;
use super::{MediaRuntime, probe};
use crate::blobs::{Blobs, media_source};
use crate::error::{AppError, Result};
use crate::photos::media::run_text;
use crate::root::uuid;

/// Formats whose tags ffmpeg can rewrite without touching the sound.
fn muxer(container: &str, name: &str) -> Option<&'static str> {
    let ext = name.rsplit('.').next().unwrap_or_default().to_lowercase();
    match container {
        "mp3" => Some("mp3"),
        "flac" => Some("flac"),
        "ogg" if ext == "opus" => Some("opus"),
        "ogg" => Some("ogg"),
        "mp4" if ext == "m4a" || ext == "m4b" => Some("ipod"),
        _ => None,
    }
}

fn arguments(source: &Path, target: &Path, muxer: &str, identity: &Value) -> Vec<String> {
    let group = &identity["group"];
    let text = |v: &Value| match v {
        Value::String(s) => s.clone(),
        Value::Number(n) if n.as_f64() != Some(0.0) => n.to_string(),
        _ => String::new(),
    };
    let mut a: Vec<String> = ["-nostdin", "-v", "error"].map(str::to_owned).to_vec();
    a.extend(input(source));
    for (key, value) in [
        ("title", &identity["title"]),
        ("artist", &identity["artist"]),
        ("album_artist", &group["artist"]),
        ("album", &group["name"]),
        ("date", &identity["year"]),
        ("genre", &identity["genre"]),
        ("track", &identity["number"]),
        ("disc", &identity["season"]),
    ] {
        // An Ogg file keeps its tags with the stream.
        let place = if muxer == "ogg" || muxer == "opus" {
            "-metadata:s:a:0"
        } else {
            "-metadata"
        };
        a.push(place.into());
        a.push(format!("{key}={}", text(value)));
    }
    a.extend(["-map", "0", "-c", "copy", "-f", muxer].map(str::to_owned));
    if muxer == "mp3" {
        a.extend(["-id3v2_version", "3"].map(str::to_owned));
    }
    a.push(target.to_string_lossy().into_owned());
    a
}

impl MediaRuntime {
    /// Writes what Dar shows for a file into the file. Its owner's quota and access rules apply,
    /// as for any new version.
    pub async fn write_tags(&self, blobs: &Blobs, session: &str, id: &str) -> Result<Value> {
        let db = &self.inner.db;
        let file = self.file(session, "audio", id).await?;
        let entry = db
            .read("service_download", json!([session, id, ""]))
            .await?;
        let (name, facts) = (file["name"].as_str().unwrap_or_default(), &file["facts"]);
        let Some(muxer) = muxer(facts["container"].as_str().unwrap_or_default(), name) else {
            return Err(AppError::with(
                "unsupportedFormat",
                415,
                "Dar cannot write tags into this kind of file. The corrections stay in Dar.",
            ));
        };
        let blob = file["blobId"].as_str().unwrap_or_default();
        let source = media_source(&self.inner.root, blob)?;
        let target = self
            .inner
            .cache
            .file_dir(blob)
            .await?
            .join(format!(".{}", uuid()));
        let args = arguments(&source, &target, muxer, &file["identity"]);
        let (ok, _) = run_text("ffmpeg", &args, 600_000, 1 << 20).await;
        let result = async {
            // The new file must hold the same sound before it replaces anything.
            let read = if ok {
                probe::probe(&target, name).await
            } else {
                None
            };
            let same = read.is_some_and(|r| {
                let (a, b) = (r.facts["duration"].as_f64(), facts["duration"].as_f64());
                r.facts["audio"][0]["codec"] == facts["audio"][0]["codec"]
                    && a.zip(b).is_some_and(|(a, b)| (a - b).abs() < 1.0)
            });
            if !same {
                return Err(AppError::with(
                    "conversionFailed",
                    502,
                    "The tags could not be written. The file is unchanged.",
                ));
            }
            let size = tokio::fs::metadata(&target)
                .await
                .map_err(|_| AppError::internal())?
                .len();
            let upload = uuid();
            db.call(
                "service_begin_upload",
                json!([
                    session,
                    upload,
                    id,
                    entry["parentId"],
                    entry["name"],
                    size,
                    entry["mediaType"],
                    entry["revision"]
                ]),
            )
            .await?;
            let stored = async {
                let digest = blobs.ingest_file(&target, size, None).await?;
                db.call("service_finish_upload", json!([session, upload, digest, 0]))
                    .await
            }
            .await;
            if stored.is_err() {
                let _ = db
                    .call("service_cancel_upload", json!([session, upload]))
                    .await;
            }
            stored.map(|_| json!({ "written": true }))
        }
        .await;
        let _ = tokio::fs::remove_file(&target).await;
        if result.is_ok() {
            self.kick(false);
        }
        result
    }
}
