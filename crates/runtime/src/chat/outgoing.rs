//! Files on their way out: a browser or an app uploads them into the blob store first, then names
//! them in a message. For WhatsApp they are turned into what its own apps send (JPEG photos
//! without their metadata, MP4 clips, Opus voice notes) in a private work folder that the bridge
//! reads and that goes away when the message is out.

use std::collections::HashMap;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use serde_json::{Value, json};

use super::now_ms;
use crate::blobs::Blobs;
use crate::error::{AppError, Result};
use crate::photos::media::{read_facts, run_bytes, run_text};

/// The largest file WhatsApp takes; Discord decides by account and server.
pub(crate) const FILE_LIMIT: u64 = 2 << 30;
pub(crate) const FILES_PER_MESSAGE: usize = 10;
const KEEP_MS: i64 = 6 * 3_600_000;
const UPLOADS_PER_SESSION: usize = 50;
const TOOL_MS: u64 = 10 * 60_000;
const OUTPUT: usize = 1 << 20;
const WAVEFORM: usize = 64;

/// A stored file waiting for the message that names it.
#[derive(Clone, Debug)]
pub(crate) struct Upload {
    session: String,
    at: i64,
    pub blob_id: String,
    pub size: u64,
    pub kind: String,
    pub mime: String,
    pub name: String,
    pub seconds: u32,
    pub width: u32,
    pub height: u32,
}

impl Upload {
    /// A file from a message that is there already.
    pub fn again(blob_id: String, size: u64, kind: String, mime: String, name: String) -> Self {
        Self {
            session: String::new(),
            at: now_ms(),
            blob_id,
            size,
            kind,
            mime,
            name,
            seconds: 0,
            width: 0,
            height: 0,
        }
    }

    pub fn file(&self) -> Value {
        json!({ "blobId": self.blob_id, "size": self.size, "kind": self.kind, "mime": self.mime, "fileName": self.name,
            "seconds": self.seconds, "width": self.width, "height": self.height })
    }
}

#[derive(Default)]
pub(crate) struct Uploads(Mutex<HashMap<String, Upload>>);

impl Uploads {
    pub fn add(&self, upload: Upload) -> Result<String> {
        let mut all = self.0.lock().expect("uploads");
        let now = now_ms();
        all.retain(|_, u| now - u.at < KEEP_MS);
        if all.values().filter(|u| u.session == upload.session).count() >= UPLOADS_PER_SESSION {
            return Err(AppError::with(
                "quotaExceeded",
                409,
                "Send the files you already added first.",
            ));
        }
        let id = crate::auth::uuid();
        all.insert(id.clone(), upload);
        Ok(id)
    }

    /// The uploads a message names; they stay until the message is stored.
    pub fn find(&self, session: &str, ids: &[String]) -> Result<Vec<Upload>> {
        let all = self.0.lock().expect("uploads");
        ids.iter()
            .map(|id| {
                all.get(id)
                    .filter(|u| u.session == session)
                    .cloned()
                    .ok_or_else(|| {
                        AppError::with("notFound", 404, "This file is gone. Add it again.")
                    })
            })
            .collect()
    }

    pub fn forget(&self, session: &str, ids: &[String]) {
        let mut all = self.0.lock().expect("uploads");
        for id in ids {
            if all.get(id).is_some_and(|u| u.session == session) {
                all.remove(id);
            }
        }
    }
}

/// What a file is sent as: `file` keeps everything a document, and `voice` makes a voice note.
fn kind_of(mime: &str, wish: &str) -> &'static str {
    match (wish, mime.split('/').next().unwrap_or_default()) {
        ("file", _) => "document",
        ("voice", "audio") => "voice",
        ("sticker", "image") => "sticker",
        (_, "image") if mime != "image/svg+xml" => "image",
        (_, "video") => "video",
        (_, "audio") => "audio",
        _ => "document",
    }
}

fn clean_mime(mime: &str) -> String {
    let mime = mime
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let token = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".+-".contains(&b))
    };
    if mime.len() <= 150
        && mime
            .split_once('/')
            .is_some_and(|(a, b)| token(a) && token(b))
    {
        mime
    } else {
        "application/octet-stream".into()
    }
}

/// Reads what the file shows about itself: how large a picture is, how long a recording runs.
pub(crate) async fn describe(
    blobs: &Blobs,
    session: &str,
    blob_id: String,
    size: u64,
    mime: &str,
    name: &str,
    wish: &str,
) -> Result<Upload> {
    let mime = clean_mime(mime);
    let kind = kind_of(&mime, wish);
    let path = blobs.path(&blob_id)?;
    let (mut width, mut height, mut seconds) = (0, 0, 0.0);
    match kind {
        "image" | "sticker" | "video" => {
            let shape = if kind == "video" { "video" } else { "image" };
            let facts = read_facts(&path, shape, 0.0, name, &mime).await;
            (width, height, seconds) = (facts.width, facts.height, facts.duration);
        }
        "audio" | "voice" => seconds = duration(&path).await,
        _ => {}
    }
    let name: String = name
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '/' | '\\'))
        .take(200)
        .collect();
    Ok(Upload {
        session: session.to_owned(),
        at: now_ms(),
        blob_id,
        size,
        kind: kind.into(),
        mime,
        name,
        seconds: seconds.round().clamp(0.0, 1e7) as u32,
        width,
        height,
    })
}

async fn duration(path: &Path) -> f64 {
    let args = args(&[
        "-v",
        "error",
        "-show_entries",
        "format=duration",
        "-of",
        "csv=p=0",
        &path.to_string_lossy(),
    ]);
    let (ok, out) = run_text("ffprobe", &args, 60_000, OUTPUT).await;
    if ok {
        out.trim().parse().unwrap_or(0.0)
    } else {
        0.0
    }
}

fn args(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| (*s).to_owned()).collect()
}

/// A message's own folder under the runtime's download folder, gone when this is dropped.
pub(crate) struct Work(PathBuf);

impl Work {
    pub fn new(downloads: &Path) -> Result<Self> {
        let dir = downloads.join(format!("{}.out", crate::auth::uuid()));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .map_err(|_| AppError::internal())?;
        Ok(Self(dir))
    }

    async fn made(&self, name: &str) -> Option<PathBuf> {
        let path = self.0.join(name);
        tokio::fs::metadata(&path)
            .await
            .is_ok_and(|m| m.is_file() && m.len() > 0)
            .then_some(path)
    }

    async fn ffmpeg(&self, source: &Path, options: &[&str], name: &str) -> Option<PathBuf> {
        let mut list = args(&["-nostdin", "-v", "error", "-i", &source.to_string_lossy()]);
        list.extend(args(options));
        list.extend(args(&["-y", &self.0.join(name).to_string_lossy()]));
        if !run_text("ffmpeg", &list, TOOL_MS, OUTPUT).await.0 {
            return None;
        }
        self.made(name).await
    }

    /// A JPEG at most this large, upright and without where and when it was taken.
    pub async fn jpeg(
        &self,
        source: &Path,
        edge: u32,
        quality: u32,
        name: &str,
    ) -> Option<PathBuf> {
        let list = args(&[
            &source.to_string_lossy(),
            "--size",
            &format!("{edge}x{edge}>"),
            "-o",
            &format!("{}[Q={quality},strip]", self.0.join(name).display()),
        ]);
        if !run_text("vipsthumbnail", &list, 120_000, OUTPUT).await.0 {
            return None;
        }
        self.made(name).await
    }

    async fn thumbnail(&self, source: &Path, kind: &str, n: usize) -> Option<String> {
        let name = format!("{n}-thumb.jpg");
        let small = if kind == "video" {
            let frame = self
                .ffmpeg(source, &["-frames:v", "1"], &format!("{n}-frame.png"))
                .await?;
            self.jpeg(&frame, 320, 60, &name).await?
        } else {
            self.jpeg(source, 320, 60, &name).await?
        };
        let bytes = tokio::fs::read(small).await.ok()?;
        (bytes.len() < 200_000).then(|| B64.encode(bytes))
    }

    /// One stored file as the bridge sends it.
    pub async fn file(
        &self,
        blobs: &Blobs,
        platform: &str,
        file: &Value,
        n: usize,
    ) -> Result<Value> {
        let text = |k: &str| file[k].as_str().unwrap_or_default().to_owned();
        let source = blobs.path(&text("blobId"))?;
        let mut out = file.clone();
        if let Some(o) = out.as_object_mut() {
            o.remove("blobId");
        }
        let (kind, mime) = (text("kind"), text("mime"));
        let mut path = source.clone();
        let mut set = |path: PathBuf, kind: &str, mime: &str| {
            out["kind"] = json!(kind);
            out["mime"] = json!(mime);
            path
        };
        if kind == "voice" {
            // Both platforms want Opus in Ogg; browsers may record WebM.
            if mime != "audio/ogg"
                && let Some(made) = self
                    .ffmpeg(
                        &source,
                        &["-vn", "-ac", "1", "-c:a", "libopus", "-b:a", "32k"],
                        &format!("{n}.ogg"),
                    )
                    .await
            {
                path = set(made, "voice", "audio/ogg");
            }
        } else if platform == "whatsapp" {
            match kind.as_str() {
                "image" if mime == "image/gif" => {
                    let clip = self
                        .ffmpeg(
                            &source,
                            &[
                                "-an",
                                "-vf",
                                "scale=trunc(iw/2)*2:trunc(ih/2)*2",
                                "-c:v",
                                "libx264",
                                "-pix_fmt",
                                "yuv420p",
                                "-movflags",
                                "+faststart",
                            ],
                            &format!("{n}.mp4"),
                        )
                        .await;
                    path = match clip {
                        Some(clip) => {
                            let path = set(clip, "video", "video/mp4");
                            out["gif"] = json!(true);
                            path
                        }
                        None => set(path, "document", &mime),
                    };
                }
                "image" => {
                    path = match self.jpeg(&source, 4096, 88, &format!("{n}.jpg")).await {
                        Some(photo) => set(photo, "image", "image/jpeg"),
                        None => set(path, "document", &mime),
                    };
                }
                "sticker" if mime != "image/webp" => path = set(path, "image", &mime),
                "video" if mime != "video/mp4" && mime != "video/3gpp" => {
                    path = set(path, "document", &mime);
                }
                "audio"
                    if ![
                        "audio/ogg",
                        "audio/mpeg",
                        "audio/mp4",
                        "audio/aac",
                        "audio/amr",
                        "audio/x-m4a",
                    ]
                    .contains(&mime.as_str()) =>
                {
                    path = set(path, "document", &mime);
                }
                _ => {}
            }
        }
        let kind = out["kind"].as_str().unwrap_or_default().to_owned();
        if platform == "whatsapp"
            && (kind == "image" || kind == "video")
            && let Some(thumb) = self.thumbnail(&path, &kind, n).await
        {
            out["thumb"] = json!(thumb);
        }
        if kind == "voice" {
            out["waveform"] = json!(B64.encode(self.waveform(&path).await));
        }
        // The bridge reads only from this folder.
        let staged = self.0.join(format!("{n}.part"));
        if tokio::fs::hard_link(&path, &staged).await.is_err() {
            tokio::fs::copy(&path, &staged)
                .await
                .map_err(|_| AppError::new("contentUnavailable", 503))?;
        }
        out["size"] = json!(
            tokio::fs::metadata(&staged)
                .await
                .map_err(|_| AppError::internal())?
                .len()
        );
        out["path"] = json!(staged.to_string_lossy());
        Ok(out)
    }

    /// How loud a voice note is along its length, 0 to 100.
    async fn waveform(&self, path: &Path) -> Vec<u8> {
        let list = args(&[
            "-nostdin",
            "-v",
            "error",
            "-i",
            &path.to_string_lossy(),
            "-ac",
            "1",
            "-ar",
            "4000",
            "-f",
            "s16le",
            "-",
        ]);
        let sound = run_bytes("ffmpeg", &list, 120_000, 64 << 20)
            .await
            .unwrap_or_default();
        loudness(&sound)
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The loudest sample of each stretch, relative to the loudest of all.
fn loudness(sound: &[u8]) -> Vec<u8> {
    let samples: Vec<u32> = sound
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| u32::from(i16::from_le_bytes(*b).unsigned_abs()))
        .collect();
    let top = samples.iter().copied().max().unwrap_or(0).max(1);
    (0..WAVEFORM)
        .map(|i| {
            let from = i * samples.len() / WAVEFORM;
            let to = ((i + 1) * samples.len() / WAVEFORM)
                .max(from + 1)
                .min(samples.len());
            let peak = samples
                .get(from..to)
                .and_then(|s| s.iter().copied().max())
                .unwrap_or(0);
            (peak * 100 / top) as u8
        })
        .collect()
}

/// How a text with files becomes messages. Discord keeps them together; WhatsApp has one file per
/// message, with the text under the first that can carry it. A voice note always travels alone.
pub(crate) fn split(platform: &str, text: &str, files: Vec<Upload>) -> Vec<(String, Vec<Upload>)> {
    if files.is_empty() {
        return vec![(text.to_owned(), files)];
    }
    let (voices, mut files): (Vec<_>, Vec<_>) = files.into_iter().partition(|f| f.kind == "voice");
    let mut parts: Vec<(String, Vec<Upload>)> = Vec::new();
    if platform == "discord" {
        if !files.is_empty() {
            parts.push((text.to_owned(), files));
        } else if !text.is_empty() {
            parts.push((text.to_owned(), Vec::new()));
        }
    } else {
        // The captioned file goes first, so the text is not between two pictures.
        let carrier = files
            .iter()
            .position(|f| ["image", "video", "document"].contains(&f.kind.as_str()));
        match carrier.filter(|_| !text.is_empty()) {
            Some(i) => parts.push((text.to_owned(), vec![files.remove(i)])),
            None if !text.is_empty() => parts.push((text.to_owned(), Vec::new())),
            None => {}
        }
        parts.extend(files.into_iter().map(|f| (String::new(), vec![f])));
    }
    parts.extend(voices.into_iter().map(|f| (String::new(), vec![f])));
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    fn upload(kind: &str) -> Upload {
        Upload {
            session: "s".into(),
            at: now_ms(),
            blob_id: kind.into(),
            size: 1,
            kind: kind.into(),
            mime: String::new(),
            name: String::new(),
            seconds: 0,
            width: 0,
            height: 0,
        }
    }

    fn shape(parts: &[(String, Vec<Upload>)]) -> Vec<String> {
        parts
            .iter()
            .map(|(text, files)| {
                let kinds: Vec<&str> = files.iter().map(|f| f.kind.as_str()).collect();
                format!("{text}:{}", kinds.join("+"))
            })
            .collect()
    }

    #[test]
    fn a_text_with_files_becomes_messages() {
        let of = |platform, text, kinds: &[&str]| {
            shape(&split(
                platform,
                text,
                kinds.iter().map(|k| upload(k)).collect(),
            ))
        };
        assert_eq!(of("whatsapp", "hi", &[]), ["hi:"]);
        assert_eq!(
            of("whatsapp", "hi", &["audio", "image", "image"]),
            ["hi:image", ":audio", ":image"]
        );
        assert_eq!(of("whatsapp", "hi", &["voice"]), ["hi:", ":voice"]);
        assert_eq!(of("discord", "hi", &["image", "video"]), ["hi:image+video"]);
        assert_eq!(of("discord", "", &["voice", "image"]), [":image", ":voice"]);
    }

    #[test]
    fn kinds_follow_the_type_and_the_wish() {
        assert_eq!(kind_of("image/png", ""), "image");
        assert_eq!(kind_of("image/png", "file"), "document");
        assert_eq!(kind_of("image/svg+xml", ""), "document");
        assert_eq!(kind_of("audio/webm", "voice"), "voice");
        assert_eq!(kind_of("text/plain", "voice"), "document");
        assert_eq!(clean_mime("Audio/WebM; codecs=opus"), "audio/webm");
        assert_eq!(clean_mime("nonsense"), "application/octet-stream");
    }

    #[test]
    fn uploads_belong_to_their_session() {
        let uploads = Uploads::default();
        let id = uploads.add(upload("image")).unwrap();
        assert!(uploads.find("other", std::slice::from_ref(&id)).is_err());
        uploads.forget("other", std::slice::from_ref(&id));
        assert_eq!(
            uploads.find("s", std::slice::from_ref(&id)).unwrap().len(),
            1
        );
        uploads.forget("s", std::slice::from_ref(&id));
        assert!(uploads.find("s", &[id]).is_err());
    }

    #[test]
    fn a_waveform_is_relative_to_its_loudest_part() {
        let mut sound = Vec::new();
        for i in 0..6400i32 {
            let v: i16 = if i < 3200 { 100 } else { 1000 };
            sound.extend_from_slice(&v.to_le_bytes());
        }
        let wave = loudness(&sound);
        assert_eq!((wave.len(), wave[0], wave[63]), (64, 10, 100));
        assert_eq!(loudness(&[]), vec![0; 64]);
    }
}
