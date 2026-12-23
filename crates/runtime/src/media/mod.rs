//! Videos and Audio: reads media files found by the module, serves their pictures, subtitles and
//! sound, and converts video while it is watched. Files owns the bytes; everything made here
//! lives in `media-cache/` and can be made again.

mod assets;
mod cache;
mod fmp4;
mod http;
mod identify;
mod job;
mod keyframes;
mod play;
mod probe;
mod stream;
mod tags;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use serde_json::{Map, Value, json};
use tokio::sync::Notify;
use tokio::task::JoinHandle;

use crate::blobs::media_source;
use crate::db::Database;
use crate::error::Result;

pub use http::handle_http;

use assets::Assets;
use cache::Cache;
use job::{Job, Sidecar};
use stream::{Limits, Streams};

/// A pass over everything, for changes that no file event announced (a folder preference).
const FULL: Duration = Duration::from_secs(600);
const LOOK: Duration = Duration::from_secs(5);
const TEXT: u64 = 1024 * 1024;

/// Host settings (`services.dar.media` in the NixOS module).
#[derive(Clone, Debug)]
pub struct MediaConfig {
    pub cache_bytes: u64,
    pub conversions: usize,
    pub gpu: Option<String>,
}

impl MediaConfig {
    pub fn from_env() -> std::result::Result<Self, String> {
        let number =
            |name: &str, fallback: u64, range: std::ops::RangeInclusive<u64>| match std::env::var(
                name,
            )
            .ok()
            .filter(|v| !v.is_empty())
            {
                None => Ok(fallback),
                Some(v) => v.parse().ok().filter(|n| range.contains(n)).ok_or_else(|| {
                    format!(
                        "{name} must be a number from {} to {}.",
                        range.start(),
                        range.end()
                    )
                }),
            };
        let gpu = std::env::var("DAR_MEDIA_GPU")
            .ok()
            .filter(|v| !v.is_empty());
        if gpu.as_ref().is_some_and(|d| !d.starts_with("/dev/dri/")) {
            return Err("DAR_MEDIA_GPU must be a device below /dev/dri.".into());
        }
        Ok(Self {
            cache_bytes: number("DAR_MEDIA_CACHE_GB", 10, 1..=100_000)? * 1_000_000_000,
            conversions: number("DAR_MEDIA_CONVERSIONS", 2, 1..=64)? as usize,
            gpu,
        })
    }
}

struct Inner {
    db: Database,
    root: PathBuf,
    cache: Arc<Cache>,
    assets: Assets,
    streams: Streams,
    kick: Notify,
    full: AtomicBool,
    closing: AtomicBool,
}

#[derive(Clone)]
pub struct MediaRuntime {
    inner: Arc<Inner>,
    tasks: Arc<tokio::sync::Mutex<Vec<JoinHandle<()>>>>,
}

impl MediaRuntime {
    pub async fn open(db: Database, root: &Path, config: MediaConfig) -> std::io::Result<Self> {
        let cache = Arc::new(Cache::open(&root.join("media-cache"), config.cache_bytes).await?);
        let inner = Arc::new(Inner {
            db,
            root: root.to_owned(),
            assets: Assets::new(cache.clone()),
            streams: Streams::new(
                cache.clone(),
                Limits {
                    conversions: config.conversions,
                    per_account: config.conversions.div_ceil(2).max(1),
                    copies: 8,
                    gpu: config.gpu,
                },
            ),
            cache,
            kick: Notify::new(),
            full: AtomicBool::new(true),
            closing: AtomicBool::new(false),
        });
        let tasks = vec![
            tokio::spawn(scan_loop(inner.clone())),
            tokio::spawn(sweep_loop(inner.clone())),
        ];
        Ok(Self {
            inner,
            tasks: Arc::new(tokio::sync::Mutex::new(tasks)),
        })
    }

    /// Looks for changed files now. `full` also covers changed folder settings.
    pub fn kick(&self, full: bool) {
        if full {
            self.inner.full.store(true, Ordering::Relaxed);
        }
        self.inner.kick.notify_one();
    }

    pub async fn close(&self) {
        self.inner.closing.store(true, Ordering::SeqCst);
        self.inner.streams.close();
        for task in self.tasks.lock().await.drain(..) {
            task.abort();
            let _ = task.await;
        }
    }
}

async fn scan_loop(inner: Arc<Inner>) {
    let mut last_full = Instant::now();
    loop {
        if last_full.elapsed() > FULL {
            inner.full.store(true, Ordering::Relaxed);
        }
        if inner.full.load(Ordering::Relaxed) {
            last_full = Instant::now();
        }
        if let Err(e) = scan(&inner).await {
            // The database may be restarting; the next look tries again.
            if !inner.closing.load(Ordering::Relaxed) && e.code != "contentUnavailable" {
                eprintln!("Media: indexing stopped: {}", e.code);
            }
        }
        tokio::select! {
            () = inner.kick.notified() => {}
            () = tokio::time::sleep(LOOK) => {}
        }
    }
}

/// Indexes until nothing is left to do. An idle scan is one short call.
async fn scan(inner: &Arc<Inner>) -> Result<()> {
    loop {
        let full = inner.full.swap(false, Ordering::Relaxed);
        let found = inner
            .db
            .read(
                "service_media_worker",
                json!(["scan", json!({ "jobs": 48, "full": full }).to_string()]),
            )
            .await?;
        let jobs: Vec<Job> = found
            .get("jobs")
            .cloned()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default();
        let empty = jobs.is_empty();
        let parallel = std::thread::available_parallelism().map_or(2, |n| n.get().clamp(1, 6));
        futures_util::stream::iter(jobs)
            .for_each_concurrent(parallel, |job| async move {
                if let Err(e) = index(inner, &job).await {
                    eprintln!("Media: a file could not be indexed: {}", e.code);
                }
            })
            .await;
        if empty && found["done"] == true {
            return Ok(());
        }
    }
}

async fn small_text(inner: &Inner, side: &Sidecar) -> Option<String> {
    if side.size > TEXT as f64 {
        return None;
    }
    let data = tokio::fs::read(media_source(&inner.root, &side.blob_id).ok()?)
        .await
        .ok()?;
    Some(String::from_utf8_lossy(&data).into_owned())
}

async fn nfo(inner: &Inner, side: Option<&Sidecar>) -> Option<Map<String, Value>> {
    identify::read_nfo(
        small_text(inner, side?)
            .await?
            .trim_start_matches('\u{feff}'),
    )
}

async fn index(inner: &Inner, job: &Job) -> Result<()> {
    let source = media_source(&inner.root, &job.blob_id)?;
    let read = probe::probe(&source, &job.name).await;
    let (own, show) = if job.app == "videos" {
        let named = |test: &dyn Fn(&str) -> bool| {
            job.sidecars.iter().find(|s| {
                let name = s.name.to_lowercase();
                name.ends_with(".nfo") && test(name.trim_end_matches(".nfo"))
            })
        };
        let own = named(&|n| !["tvshow", "season"].contains(&n) && n != "movie")
            .or_else(|| named(&|n| n == "movie"));
        (
            nfo(inner, own).await,
            nfo(inner, named(&|n| n == "tvshow")).await,
        )
    } else {
        (None, None)
    };
    let empty = Map::new();
    let tags = read.as_ref().map_or(&empty, |r| &r.tags);
    let mut identity = identify::identify(job, tags, own.as_ref(), show.as_ref());
    let facts = read.as_ref().map_or_else(|| json!({}), |r| r.facts.clone());
    if job.app == "audio" && facts["art"] == true && identity.get("poster").is_none() {
        identity["poster"] = json!(format!("embedded:{}", job.file_id));
    }
    let document = json!({
        "fileId": job.file_id, "blobId": job.blob_id, "signature": job.signature,
        "facts": facts, "identity": identity,
        "error": if read.is_none() { "unreadable" } else { "" },
    });
    inner
        .db
        .call(
            "service_media_worker",
            json!(["store", document.to_string()]),
        )
        .await?;
    Ok(())
}

/// Ends idle conversions and keeps the cache within its limit.
async fn sweep_loop(inner: Arc<Inner>) {
    let mut round = 0u32;
    loop {
        tokio::time::sleep(Duration::from_secs(10)).await;
        let busy = inner.streams.sweep();
        if round.is_multiple_of(6) {
            let cache = inner.cache.clone();
            let _ = tokio::task::spawn_blocking(move || cache.trim(&busy)).await;
        }
        round = round.wrapping_add(1);
    }
}
