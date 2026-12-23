//! Pictures, subtitles, preview sheets and converted sound, each made once and kept in the cache.

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tokio::sync::{Semaphore, watch};

use super::cache::{Cache, write_atomic};
use super::intro::{self, Episode};
use super::probe::input;
use crate::photos::media::{run_bytes, run_text};
use crate::root::uuid;

/// Seconds between two preview pictures, and how they are laid out on a sheet.
const PREVIEW_STEP: f64 = 10.0;
const PREVIEW_WIDTH: u32 = 240;
const SHEET: u32 = 5;

type Pending = Mutex<HashMap<String, watch::Receiver<Option<bool>>>>;

pub struct Assets {
    cache: Arc<Cache>,
    /// Pictures and single tracks.
    quick: Arc<Semaphore>,
    /// Passes over a whole file.
    slow: Arc<Semaphore>,
    pending: Arc<Pending>,
}

/// What a picture is taken from.
#[derive(Clone, Debug)]
pub enum Source {
    Image(PathBuf),
    Embedded(PathBuf),
    Frame { file: PathBuf, duration: f64 },
}

fn args(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| (*s).to_owned()).collect()
}

async fn ready(file: &Path) -> bool {
    tokio::fs::metadata(file).await.is_ok_and(|m| m.len() > 0)
}

/// The Windows code page subtitles of a language were usually saved in.
fn code_page(language: &str) -> &'static str {
    match language {
        "ar" | "ara" | "arabic" | "fa" | "per" | "fas" | "ur" | "urd" => "CP1256",
        "ru" | "rus" | "uk" | "ukr" | "bg" | "bul" | "sr" | "srp" => "CP1251",
        "el" | "gre" | "ell" => "CP1253",
        "he" | "heb" => "CP1255",
        "tr" | "tur" => "CP1254",
        "cs" | "cze" | "ces" | "pl" | "pol" | "hu" | "hun" | "ro" | "rum" | "ron" => "CP1250",
        _ => "CP1252",
    }
}

impl Assets {
    pub fn new(cache: Arc<Cache>) -> Self {
        Self {
            cache,
            quick: Arc::new(Semaphore::new(3)),
            slow: Arc::new(Semaphore::new(2)),
            pending: Arc::default(),
        }
    }

    /// Runs `work` once however many ask for it, and to the end even when they stop waiting.
    async fn once<F>(&self, key: String, slots: &Arc<Semaphore>, work: F) -> bool
    where
        F: Future<Output = bool> + Send + 'static,
    {
        let mut rx = self.start(key, slots, work);
        rx.wait_for(Option::is_some)
            .await
            .is_ok_and(|v| *v == Some(true))
    }

    fn start<F>(
        &self,
        key: String,
        slots: &Arc<Semaphore>,
        work: F,
    ) -> watch::Receiver<Option<bool>>
    where
        F: Future<Output = bool> + Send + 'static,
    {
        let mut pending = self.pending.lock().expect("pending");
        if let Some(rx) = pending.get(&key) {
            return rx.clone();
        }
        let (tx, rx) = watch::channel(None);
        pending.insert(key.clone(), rx.clone());
        let (slots, map) = (slots.clone(), self.pending.clone());
        tokio::spawn(async move {
            let ok = match slots.acquire_owned().await {
                Ok(_permit) => work.await,
                Err(_) => false,
            };
            map.lock().expect("pending").remove(&key);
            let _ = tx.send(Some(ok));
        });
        rx
    }

    /// A WebP picture at most `width` wide.
    pub async fn picture(
        &self,
        id: &str,
        source: Source,
        name: &str,
        width: u32,
    ) -> Option<PathBuf> {
        let dir = self.cache.file_dir(id).await.ok()?;
        let file = dir.join(format!("{name}-{width}.webp"));
        if ready(&file).await {
            return Some(file);
        }
        // A file that gave no picture is not tried again until the cache drops it.
        let none = dir.join(format!("{name}.none"));
        if tokio::fs::metadata(&none).await.is_ok() {
            return None;
        }
        let out = file.clone();
        let made = self
            .once(format!("{id}/{name}-{width}"), &self.quick, async move {
                let partial = out.with_file_name(format!(".{}.webp", uuid()));
                let mut a = args(&["-nostdin", "-v", "error", "-threads", "2"]);
                let (map, filter) = match &source {
                    Source::Image(file) | Source::Embedded(file) => {
                        a.extend(input(file));
                        ("0:v:0", String::new())
                    }
                    Source::Frame { file, duration } => {
                        a.extend(args(&["-ss", &format!("{:.3}", duration * 0.1)]));
                        a.extend(input(file));
                        ("0:V:0", "thumbnail=40,".to_owned())
                    }
                };
                a.extend(args(&[
                    "-map",
                    map,
                    "-frames:v",
                    "1",
                    "-vf",
                    &format!("{filter}scale=w='min({width},iw)':h=-2"),
                    "-c:v",
                    "libwebp",
                    "-quality",
                    "82",
                    "-map_metadata",
                    "-1",
                    &partial.to_string_lossy(),
                ]));
                let (ok, _) = run_text("ffmpeg", &a, 60_000, 1 << 20).await;
                if ok && ready(&partial).await {
                    return tokio::fs::rename(&partial, &out).await.is_ok();
                }
                let _ = tokio::fs::remove_file(&partial).await;
                let _ = tokio::fs::write(&none, b"").await;
                false
            })
            .await;
        made.then_some(file)
    }

    /// The text subtitles inside a file as WebVTT, all of them in one pass, since that pass reads
    /// the whole file. `None` while they are being read.
    pub async fn embedded_subtitle(
        &self,
        blob_id: &str,
        source: &Path,
        facts: &Value,
        index: u32,
    ) -> Option<Option<PathBuf>> {
        let Ok(dir) = self.cache.file_dir(blob_id).await else {
            return Some(None);
        };
        let file = dir.join(format!("subtitle-{index}.vtt"));
        if tokio::fs::metadata(&file).await.is_ok() {
            return Some(Some(file));
        }
        let indexes: Vec<u64> = facts["subtitles"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|s| s["kind"] != "image")
            .filter_map(|s| s["index"].as_u64())
            .collect();
        let source = source.to_owned();
        let mut rx = self.start(format!("{blob_id}/subtitles"), &self.slow, async move {
            let work = dir.join(format!(".{}", uuid()));
            if tokio::fs::create_dir(&work).await.is_err() {
                return false;
            }
            let mut a = args(&["-nostdin", "-v", "error"]);
            a.extend(input(&source));
            for i in &indexes {
                a.extend(args(&[
                    "-map",
                    &format!("0:{i}"),
                    "-f",
                    "webvtt",
                    &work.join(format!("{i}.vtt")).to_string_lossy(),
                ]));
            }
            run_text("ffmpeg", &a, 3_600_000, 1 << 20).await;
            for i in &indexes {
                // A track that could not be read is empty rather than read again and again.
                let made = tokio::fs::read(work.join(format!("{i}.vtt"))).await;
                let text = made.unwrap_or_else(|_| b"WEBVTT\n\n".to_vec());
                let _ = write_atomic(&dir.join(format!("subtitle-{i}.vtt")), &text).await;
            }
            let _ = tokio::fs::remove_dir_all(&work).await;
            true
        });
        let done = tokio::time::timeout(
            std::time::Duration::from_secs(20),
            rx.wait_for(Option::is_some),
        )
        .await
        .is_ok();
        if !done {
            return None;
        }
        Some(ready(&file).await.then_some(file))
    }

    /// A subtitle file beside the video as WebVTT.
    pub async fn sidecar_subtitle(
        &self,
        blob_id: &str,
        source: &Path,
        language: &str,
    ) -> Option<PathBuf> {
        let dir = self.cache.file_dir(blob_id).await.ok()?;
        let file = dir.join("subtitle.vtt");
        if ready(&file).await {
            return Some(file);
        }
        let (out, source, page) = (file.clone(), source.to_owned(), code_page(language));
        let made = self
            .once(format!("{blob_id}/subtitle"), &self.quick, async move {
                let Ok(data) = tokio::fs::read(&source).await else {
                    return false;
                };
                if data.len() > 20 * 1024 * 1024 {
                    return false;
                }
                let mut a = args(&["-nostdin", "-v", "error"]);
                let marked = data.starts_with(&[0xff, 0xfe]) || data.starts_with(&[0xfe, 0xff]);
                if !marked && std::str::from_utf8(&data).is_err() {
                    a.extend(args(&["-sub_charenc", page]));
                }
                a.extend(input(&source));
                a.extend(args(&["-map", "0:s:0", "-f", "webvtt", "pipe:1"]));
                match run_bytes("ffmpeg", &a, 60_000, 40 * 1024 * 1024).await {
                    Some(text) => write_atomic(&out, &text).await.is_ok(),
                    None => false,
                }
            })
            .await;
        made.then_some(file)
    }

    /// Sound in another format (`m4a`, `mp3` or `opus`). `None` while it is being converted.
    pub async fn sound(
        &self,
        blob_id: &str,
        source: &Path,
        format: &str,
        kbps: u32,
    ) -> Option<Option<PathBuf>> {
        let Ok(dir) = self.cache.file_dir(blob_id).await else {
            return Some(None);
        };
        let file = dir.join(format!("sound-{kbps}.{format}"));
        if ready(&file).await {
            return Some(Some(file));
        }
        let (out, source, format) = (file.clone(), source.to_owned(), format.to_owned());
        let key = format!("{blob_id}/sound-{kbps}.{format}");
        let mut rx = self.start(key, &self.quick, async move {
            let partial = out.with_file_name(format!(".{}.{format}", uuid()));
            let mut a = args(&["-nostdin", "-v", "error"]);
            a.extend(input(&source));
            a.extend(args(&[
                "-map",
                "0:a:0",
                "-c:a",
                match format.as_str() {
                    "mp3" => "libmp3lame",
                    "opus" => "libopus",
                    _ => "aac",
                },
                "-b:a",
                &format!("{kbps}k"),
                "-ac",
                "2",
                "-map_metadata",
                "-1",
                &partial.to_string_lossy(),
            ]));
            if format == "m4a" {
                let at = a.len() - 1;
                a.splice(at..at, args(&["-movflags", "+faststart"]));
            }
            let (ok, _) = run_text("ffmpeg", &a, 3_600_000, 1 << 20).await;
            if ok && ready(&partial).await {
                return tokio::fs::rename(&partial, &out).await.is_ok();
            }
            let _ = tokio::fs::remove_file(&partial).await;
            false
        });
        let done = tokio::time::timeout(
            std::time::Duration::from_secs(20),
            rx.wait_for(Option::is_some),
        )
        .await
        .is_ok();
        if !done {
            return None;
        }
        Some(ready(&file).await.then_some(file))
    }

    /// The pictures shown while scrubbing. Starts making them on the first call; `None` until
    /// they are ready.
    pub async fn previews(&self, blob_id: &str, source: &Path, facts: &Value) -> Option<Value> {
        let dir = self.cache.file_dir(blob_id).await.ok()?.join("previews");
        let index = dir.join("index.json");
        if let Ok(data) = tokio::fs::read(&index).await {
            return serde_json::from_slice(&data).ok();
        }
        let (width, height) = (
            facts["width"].as_f64().unwrap_or(0.0),
            facts["height"].as_f64().unwrap_or(0.0),
        );
        let duration = facts["duration"].as_f64().unwrap_or(0.0);
        if width < 1.0 || height < 1.0 || duration < PREVIEW_STEP * 3.0 {
            return Some(json!({ "sheets": 0 }));
        }
        let tall =
            ((f64::from(PREVIEW_WIDTH) * height / width / 2.0).round() as u32 * 2).clamp(2, 2000);
        let count = (duration / PREVIEW_STEP).ceil() as u32;
        let source = source.to_owned();
        self.start(format!("{blob_id}/previews"), &self.slow, async move {
            let work = dir.with_file_name(format!(".{}", uuid()));
            if tokio::fs::create_dir(&work).await.is_err() {
                return false;
            }
            // Keyframes alone are enough here, and many times faster than every frame.
            let mut a = args(&["-nostdin", "-v", "error", "-threads", "2", "-skip_frame", "nokey"]);
            a.extend(input(&source));
            a.extend(args(&[
                "-map",
                "0:V:0",
                "-vf",
                &format!("fps=1/{PREVIEW_STEP}:round=up,scale={PREVIEW_WIDTH}:{tall},tile={SHEET}x{SHEET}"),
                "-c:v",
                "mjpeg",
                "-pix_fmt",
                "yuvj420p",
                "-q:v",
                "6",
                "-start_number",
                "0",
                &work.join("%d.jpg").to_string_lossy(),
            ]));
            let (ok, _) = run_text("ffmpeg", &a, 3_600_000, 1 << 20).await;
            let mut sheets = 0;
            while ok && ready(&work.join(format!("{sheets}.jpg"))).await {
                sheets += 1;
            }
            let index = json!({
                "step": PREVIEW_STEP, "width": PREVIEW_WIDTH, "height": tall, "columns": SHEET, "rows": SHEET,
                "count": count.min(sheets * SHEET * SHEET), "sheets": sheets,
            });
            let done = tokio::fs::write(work.join("index.json"), index.to_string()).await.is_ok()
                && tokio::fs::rename(&work, &dir).await.is_ok();
            if !done {
                let _ = tokio::fs::remove_dir_all(&work).await;
            }
            done
        });
        None
    }

    /// The intro and the credits, compared with `others`, the nearest episodes as blob, file and
    /// duration. Starts looking on the first call; `None` until it is done.
    pub async fn markers(
        &self,
        blob_id: &str,
        source: &Path,
        facts: &Value,
        others: Vec<(String, PathBuf, f64)>,
    ) -> Option<Value> {
        let dir = self.cache.file_dir(blob_id).await.ok()?;
        let kept = dir.join("markers.json");
        let with: Vec<String> = others.iter().map(|o| o.0.clone()).collect();
        if let Ok(data) = tokio::fs::read(&kept).await
            && let Ok(mut known) = serde_json::from_slice::<Value>(&data)
            // Newer episodes can show what the earlier ones did not.
            && (known["with"] == json!(with)
                || known["markers"].as_array().is_some_and(|m| m.len() > 1))
        {
            return Some(known["markers"].take());
        }
        let own = Episode {
            blob: blob_id.to_owned(),
            dir,
            file: source.to_owned(),
            duration: facts["duration"].as_f64().unwrap_or(0.0),
        };
        let (facts, cache) = (facts.clone(), self.cache.clone());
        self.start(format!("{blob_id}/markers"), &self.slow, async move {
            let mut episodes = Vec::new();
            for (blob, file, duration) in others {
                if let Ok(dir) = cache.file_dir(&blob).await {
                    episodes.push(Episode {
                        blob,
                        dir,
                        file,
                        duration,
                    });
                }
            }
            let markers = intro::find(&facts, &own, &episodes).await;
            let document = json!({ "with": with, "markers": markers });
            write_atomic(&kept, document.to_string().as_bytes())
                .await
                .is_ok()
        });
        None
    }

    pub async fn preview_sheet(&self, blob_id: &str, n: u32) -> Option<PathBuf> {
        let file = self
            .cache
            .file_dir(blob_id)
            .await
            .ok()?
            .join("previews")
            .join(format!("{n}.jpg"));
        ready(&file).await.then_some(file)
    }
}
