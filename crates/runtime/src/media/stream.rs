//! Segmented playback: fragmented MP4 made while it is watched, cut at fixed times so that any
//! part can be asked for. ffmpeg writes to a pipe, and a reader that stops reading holds it a few
//! segments ahead of the player. Segments are cached by content, so a second viewer, or the same
//! one seeking back, gets them from disk.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::io::AsyncReadExt;
use tokio::sync::watch;

use super::cache::{Cache, write_atomic};
use super::fmp4::{Fragments, Track, read_box, tracks};
use super::keyframes::{self, SEGMENT};
use super::probe::input;
use crate::error::{AppError, Result};
use crate::photos::media::build_command;

/// How far ffmpeg may run ahead of the player, in segments.
const AHEAD: usize = 8;
/// A request this far ahead waits for the running ffmpeg rather than starting another.
const NEAR: usize = 3;
const IDLE: Duration = Duration::from_secs(60);
/// A paused player keeps its place this long when others need it.
const YIELDS: Duration = Duration::from_secs(20);
const WAIT: Duration = Duration::from_secs(60);

pub const HEIGHTS: [(u32, u32); 5] = [
    (2160, 24_000),
    (1080, 8_000),
    (720, 4_000),
    (480, 1_800),
    (360, 900),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Picture {
    Copy,
    /// Converted to H.264, at most this high.
    Height(u32),
}

/// One way to play a file: `copy-a1-n`, `720-a1c-b3`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Variant {
    pub picture: Picture,
    /// The audio stream, and whether browsers can play it as it is.
    pub audio: Option<(u32, bool)>,
    /// A subtitle stream drawn into the picture.
    pub burn: Option<u32>,
}

impl std::fmt::Display for Variant {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.picture {
            Picture::Copy => f.write_str("copy")?,
            Picture::Height(h) => write!(f, "{h}")?,
        }
        match self.audio {
            Some((i, copy)) => write!(f, "-a{i}{}", if copy { "c" } else { "" })?,
            None => f.write_str("-n")?,
        }
        match self.burn {
            Some(i) => write!(f, "-b{i}"),
            None => f.write_str("-n"),
        }
    }
}

/// Audio that browsers play inside MP4.
pub fn audio_copies(codec: &str) -> bool {
    ["aac", "mp3", "opus", "flac"].contains(&codec)
}

impl Variant {
    /// Reads a variant and checks it against what the file holds.
    pub fn parse(text: &str, facts: &Value) -> Option<Self> {
        let mut parts = text.split('-');
        let (picture, audio, burn) = (parts.next()?, parts.next()?, parts.next()?);
        if parts.next().is_some() {
            return None;
        }
        let picture = if picture == "copy" {
            Picture::Copy
        } else {
            let height: u32 = picture.parse().ok()?;
            Picture::Height(HEIGHTS.iter().find(|h| h.0 == height)?.0)
        };
        let stream = |kind: &str, index: u32| {
            facts[kind]
                .as_array()?
                .iter()
                .find(|s| s["index"] == index)
                .cloned()
        };
        let audio = match audio {
            "n" => None,
            a => {
                let copy = a.ends_with('c');
                let index = a.strip_prefix('a')?.trim_end_matches('c').parse().ok()?;
                let s = stream("audio", index)?;
                if copy && !audio_copies(s["codec"].as_str()?) {
                    return None;
                }
                Some((index, copy))
            }
        };
        let burn = match burn {
            "n" => None,
            b => {
                let index = b.strip_prefix('b')?.parse().ok()?;
                stream("subtitles", index)?;
                Some(index)
            }
        };
        if burn.is_some() && picture == Picture::Copy || facts["video"].is_null() {
            return None;
        }
        Some(Self {
            picture,
            audio,
            burn,
        })
    }
}

#[derive(Clone, Debug)]
pub struct Limits {
    pub conversions: usize,
    pub per_account: usize,
    pub copies: usize,
    /// A render device, such as `/dev/dri/renderD128`.
    pub gpu: Option<String>,
}

pub struct Plan {
    pub starts: Vec<f64>,
    pub duration: f64,
}

struct Encoder {
    id: u64,
    playback: String,
    account: String,
    converts: bool,
    /// The last segment asked for.
    wanted: watch::Sender<usize>,
    /// Segments before this one, from its first, are written.
    next: watch::Receiver<usize>,
    first: usize,
    stop: watch::Sender<bool>,
    asked: Instant,
    ended: watch::Receiver<bool>,
}

struct Stream {
    source: PathBuf,
    dir: PathBuf,
    facts: Value,
    variant: Variant,
    plan: Plan,
    encoders: Vec<Encoder>,
    used: Instant,
    /// The render device failed on this file, so it is converted on the processor.
    gpu_failed: bool,
}

struct State {
    streams: HashMap<String, Stream>,
    counter: u64,
    closing: bool,
}

pub struct Streams {
    cache: Arc<Cache>,
    limits: Limits,
    state: Mutex<State>,
}

/// Who watches: segments are shared, running conversions are counted per account.
#[derive(Clone)]
pub struct Viewer {
    pub account: String,
    pub playback: String,
}

fn busy() -> AppError {
    AppError::with(
        "mediaBusy",
        503,
        "The server is converting as many videos as it can. Try again soon, or choose the original quality.",
    )
}

fn failed() -> AppError {
    AppError::with(
        "conversionFailed",
        502,
        "This video could not be converted.",
    )
}

fn segment_file(dir: &Path, n: usize) -> PathBuf {
    dir.join(format!("{n}.m4s"))
}

impl Streams {
    pub fn new(cache: Arc<Cache>, limits: Limits) -> Self {
        Self {
            cache,
            limits,
            state: Mutex::new(State {
                streams: HashMap::new(),
                counter: 0,
                closing: false,
            }),
        }
    }

    pub fn gpu(&self) -> bool {
        self.limits.gpu.is_some()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().expect("streams")
    }

    /// Opens (or finds) a stream and returns its key.
    pub async fn open(
        &self,
        source: &Path,
        blob_id: &str,
        facts: &Value,
        variant: &Variant,
    ) -> Result<String> {
        let key = format!("{blob_id}-{variant}");
        if let Some(s) = self.lock().streams.get_mut(&key) {
            s.used = Instant::now();
            return Ok(key);
        }
        let duration = facts["duration"].as_f64().unwrap_or(0.0);
        if duration <= 0.0 {
            return Err(failed());
        }
        let starts = if variant.picture == Picture::Copy {
            let times = self.keyframes(source, blob_id, facts).await;
            if times.is_empty() {
                return Err(AppError::with(
                    "notSeekable",
                    409,
                    "This video has to be converted to play here.",
                ));
            }
            keyframes::segments(duration, Some(&times))
        } else {
            keyframes::segments(duration, None)
        };
        let dir = self.cache.stream_dir(&key).await?;
        let mut state = self.lock();
        state.streams.entry(key.clone()).or_insert(Stream {
            source: source.to_owned(),
            dir,
            facts: facts.clone(),
            variant: variant.clone(),
            plan: Plan { starts, duration },
            encoders: Vec::new(),
            used: Instant::now(),
            gpu_failed: false,
        });
        Ok(key)
    }

    /// The keyframe list, read once per file and kept beside its other derived data.
    async fn keyframes(&self, source: &Path, blob_id: &str, facts: &Value) -> Vec<f64> {
        let Ok(dir) = self.cache.file_dir(blob_id).await else {
            return Vec::new();
        };
        let file = dir.join("keyframes.json");
        if let Ok(data) = tokio::fs::read(&file).await
            && let Ok(times) = serde_json::from_slice(&data)
        {
            return times;
        }
        let times = keyframes::read(
            source,
            facts["container"].as_str().unwrap_or_default(),
            facts["startTime"].as_f64().unwrap_or(0.0),
        )
        .await;
        if let Ok(data) = serde_json::to_vec(&times) {
            let _ = write_atomic(&file, &data).await;
        }
        times
    }

    /// The playlist. Every address repeats the playback's name, which the browser sends back.
    pub fn playlist(&self, key: &str, playback: &str) -> Result<String> {
        let state = self.lock();
        let plan = &state.streams.get(key).ok_or_else(AppError::not_found)?.plan;
        let lengths: Vec<f64> = lengths(plan);
        let longest = lengths.iter().copied().fold(1.0, f64::max).ceil();
        let mut out = format!(
            "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:{longest}\n#EXT-X-MEDIA-SEQUENCE:0\n#EXT-X-PLAYLIST-TYPE:VOD\n#EXT-X-INDEPENDENT-SEGMENTS\n#EXT-X-MAP:URI=\"init.mp4?p={playback}\"\n"
        );
        for (i, length) in lengths.iter().enumerate() {
            out.push_str(&format!("#EXTINF:{length:.3},\n{i}.m4s?p={playback}\n"));
        }
        out.push_str("#EXT-X-ENDLIST\n");
        Ok(out)
    }

    pub fn starts(&self, key: &str) -> Vec<f64> {
        self.lock()
            .streams
            .get(key)
            .map(|s| s.plan.starts.clone())
            .unwrap_or_default()
    }

    /// The header every segment needs, and the codecs in it.
    pub async fn init(&self, key: &str, viewer: &Viewer, near: usize) -> Result<(PathBuf, String)> {
        let (file, count) = {
            let state = self.lock();
            let s = state.streams.get(key).ok_or_else(AppError::not_found)?;
            (s.dir.join("init.mp4"), s.plan.starts.len())
        };
        if !exists(&file).await {
            // Start where playback will start, so that the first segment is made with the header.
            self.wait_for(key, near.min(count - 1), viewer, &file)
                .await?;
        }
        let data = tokio::fs::read(&file).await.map_err(|_| failed())?;
        let codecs: Vec<String> = init_tracks(&data).into_iter().map(|t| t.codec).collect();
        Ok((file, codecs.join(",")))
    }

    /// A segment's file, made if it is missing.
    pub async fn segment(&self, key: &str, n: usize, viewer: &Viewer) -> Result<PathBuf> {
        let file = {
            let mut state = self.lock();
            let s = state.streams.get_mut(key).ok_or_else(AppError::not_found)?;
            if n >= s.plan.starts.len() {
                return Err(AppError::not_found());
            }
            s.used = Instant::now();
            for e in s
                .encoders
                .iter_mut()
                .filter(|e| e.playback == viewer.playback)
            {
                e.asked = Instant::now();
                e.wanted.send_if_modified(|w| {
                    let more = n > *w;
                    *w = n.max(*w);
                    more
                });
            }
            segment_file(&s.dir, n)
        };
        if !exists(&file).await {
            self.wait_for(key, n, viewer, &file).await?;
        }
        Ok(file)
    }

    async fn wait_for(&self, key: &str, n: usize, viewer: &Viewer, file: &Path) -> Result<()> {
        let until = tokio::time::Instant::now() + WAIT;
        // One more try covers an ffmpeg that was killed, and a render device that cannot do it.
        for _ in 0..3 {
            let (mut next, mut ended) = self.encoder(key, n, viewer)?;
            loop {
                if exists(file).await {
                    return Ok(());
                }
                if *ended.borrow() {
                    break;
                }
                tokio::select! {
                    changed = next.changed() => if changed.is_err() { break },
                    changed = ended.changed() => if changed.is_err() { break },
                    () = tokio::time::sleep_until(until) => return Err(AppError::with(
                        "conversionSlow", 504, "The server could not prepare this part in time.",
                    )),
                }
            }
            if exists(file).await {
                return Ok(());
            }
            self.without_gpu(key);
        }
        Err(failed())
    }

    /// A running ffmpeg that will reach segment `n` soon, started if there is none.
    fn encoder(
        &self,
        key: &str,
        n: usize,
        viewer: &Viewer,
    ) -> Result<(watch::Receiver<usize>, watch::Receiver<bool>)> {
        let mut state = self.lock();
        if state.closing {
            return Err(AppError::new("contentUnavailable", 503));
        }
        let converts = {
            let s = state.streams.get_mut(key).ok_or_else(AppError::not_found)?;
            s.encoders.retain(|e| !*e.ended.borrow());
            if let Some(e) = s.encoders.iter_mut().find(|e| {
                let at = *e.next.borrow();
                e.first <= n && at <= n && n - at <= NEAR
            }) {
                e.asked = Instant::now();
                e.wanted.send_if_modified(|w| {
                    let more = n > *w;
                    *w = n.max(*w);
                    more
                });
                return Ok((e.next.clone(), e.ended.clone()));
            }
            s.variant.picture != Picture::Copy
        };
        // This playback moved: what it had running is of no more use.
        for s in state.streams.values_mut() {
            s.encoders.retain(|e| {
                let keep = e.playback != viewer.playback;
                if !keep {
                    let _ = e.stop.send(true);
                }
                keep
            });
        }
        let running = |state: &State, account: Option<&str>| {
            state
                .streams
                .values()
                .flat_map(|s| &s.encoders)
                .filter(|e| {
                    !*e.ended.borrow()
                        && e.converts == converts
                        && account.is_none_or(|a| e.account == a)
                })
                .count()
        };
        let most = if converts {
            self.limits.conversions
        } else {
            self.limits.copies
        };
        let account = Some(viewer.account.as_str());
        while running(&state, None) >= most
            || converts && running(&state, account) >= self.limits.per_account
        {
            // Someone who paused gives way; their player starts it again when it needs to.
            let own = running(&state, None) < most;
            let quiet = state
                .streams
                .iter()
                .flat_map(|(k, s)| s.encoders.iter().map(move |e| (k.clone(), e)))
                .filter(|(_, e)| {
                    e.converts == converts
                        && e.asked.elapsed() > YIELDS
                        && (!own || e.account == viewer.account)
                })
                .max_by_key(|(_, e)| e.asked.elapsed())
                .map(|(k, e)| (k, e.id));
            let Some((k, id)) = quiet else {
                return Err(busy());
            };
            if let Some(s) = state.streams.get_mut(&k) {
                s.encoders.retain(|e| {
                    if e.id == id {
                        let _ = e.stop.send(true);
                    }
                    e.id != id
                });
            }
        }
        state.counter += 1;
        let id = state.counter;
        let s = state.streams.get_mut(key).ok_or_else(AppError::not_found)?;
        let gpu = self
            .limits
            .gpu
            .clone()
            .filter(|_| converts && s.variant.burn.is_none() && !s.gpu_failed);
        let (wanted_tx, wanted_rx) = watch::channel(n);
        let (next_tx, next_rx) = watch::channel(n);
        let (stop_tx, stop_rx) = watch::channel(false);
        let (ended_tx, ended_rx) = watch::channel(false);
        let run = Run {
            source: s.source.clone(),
            dir: s.dir.clone(),
            args: arguments(
                &s.facts,
                &s.variant,
                &s.source,
                s.plan.starts[n],
                gpu.as_deref(),
            ),
            starts: s.plan.starts.clone(),
            first: n,
            wanted: wanted_rx,
            next: next_tx,
            stop: stop_rx,
        };
        s.encoders.push(Encoder {
            id,
            playback: viewer.playback.clone(),
            account: viewer.account.clone(),
            converts,
            wanted: wanted_tx,
            next: next_rx.clone(),
            first: n,
            stop: stop_tx,
            asked: Instant::now(),
            ended: ended_rx.clone(),
        });
        tokio::spawn(async move {
            run.run().await;
            let _ = ended_tx.send(true);
        });
        Ok((next_rx, ended_rx))
    }

    /// After a failure, the next attempt does without the render device.
    fn without_gpu(&self, key: &str) {
        if let Some(s) = self.lock().streams.get_mut(key) {
            s.gpu_failed = true;
        }
    }

    /// Ends what one playback had running.
    pub fn stop(&self, playback: &str) {
        for s in self.lock().streams.values_mut() {
            s.encoders.retain(|e| {
                let keep = e.playback != playback;
                if !keep {
                    let _ = e.stop.send(true);
                }
                keep
            });
        }
    }

    /// Ends conversions nobody asked anything of lately and forgets unused streams. Returns the
    /// cache folders still in use.
    pub fn sweep(&self) -> Vec<PathBuf> {
        let mut state = self.lock();
        for s in state.streams.values_mut() {
            s.encoders.retain(|e| {
                let idle = e.asked.elapsed() > IDLE;
                if idle {
                    let _ = e.stop.send(true);
                }
                !idle && !*e.ended.borrow()
            });
        }
        state
            .streams
            .retain(|_, s| !s.encoders.is_empty() || s.used.elapsed() < Duration::from_secs(1800));
        state.streams.values().map(|s| s.dir.clone()).collect()
    }

    pub fn close(&self) {
        let mut state = self.lock();
        state.closing = true;
        for s in state.streams.values_mut() {
            for e in s.encoders.drain(..) {
                let _ = e.stop.send(true);
            }
        }
    }
}

fn lengths(plan: &Plan) -> Vec<f64> {
    plan.starts
        .iter()
        .enumerate()
        .map(|(i, start)| {
            let end = plan.starts.get(i + 1).copied().unwrap_or(plan.duration);
            (end - start).max(0.01)
        })
        .collect()
}

async fn exists(file: &Path) -> bool {
    tokio::fs::metadata(file).await.is_ok()
}

pub fn init_tracks(init: &[u8]) -> Vec<Track> {
    let mut at = 0;
    while at + 8 <= init.len() {
        let size = u32::from_be_bytes(init[at..at + 4].try_into().expect("four")) as usize;
        if size < 8 || at + size > init.len() {
            break;
        }
        if &init[at + 4..at + 8] == b"moov" {
            return tracks(&init[at..at + size]);
        }
        at += size;
    }
    Vec::new()
}

/// HDR to what every screen shows.
const TONES: &str = "zscale=t=linear:npl=100,format=gbrpf32le,zscale=p=bt709,tonemap=tonemap=hable:desat=0,zscale=t=bt709:m=bt709:r=tv";

fn arguments(
    facts: &Value,
    variant: &Variant,
    source: &Path,
    start: f64,
    gpu: Option<&str>,
) -> Vec<String> {
    let video = &facts["video"];
    let mut a: Vec<String> = Vec::new();
    let mut push = |items: &[&str]| a.extend(items.iter().map(|s| (*s).to_owned()));
    push(&["-nostdin", "-hide_banner", "-v", "error"]);
    let nvidia = gpu == Some("nvidia");
    if nvidia {
        push(&["-hwaccel", "cuda", "-hwaccel_output_format", "cuda"]);
    } else if let Some(device) = gpu {
        push(&[
            "-hwaccel",
            "vaapi",
            "-hwaccel_device",
            device,
            "-hwaccel_output_format",
            "vaapi",
        ]);
    }
    let copies = variant.picture == Picture::Copy;
    // Seeking in these formats lands after the asked time, so conversions start early and drop
    // what comes before it.
    let loose = ["mpegts", "mpeg", "avi", "asf", "flv", "other"]
        .contains(&facts["container"].as_str().unwrap_or_default());
    let seek = if loose {
        (start - 10.0).max(0.0)
    } else {
        start
    };
    if seek > 0.0 {
        push(&["-ss", &format!("{seek:.3}")]);
    }
    push(&["-copyts", "-start_at_zero"]);
    push(&input(source).iter().map(String::as_str).collect::<Vec<_>>());
    if loose && start > 0.0 && !copies {
        push(&["-ss", &format!("{start:.3}")]);
    }
    let stream = |v: &Value| v["index"].as_u64().unwrap_or(0);
    let picture = format!("0:{}", stream(video));
    let image_burn = variant.burn.filter(|b| {
        facts["subtitles"]
            .as_array()
            .is_some_and(|l| l.iter().any(|s| s["index"] == *b && s["kind"] == "image"))
    });
    match variant.picture {
        Picture::Copy => {
            push(&["-map", &picture, "-c:v", "copy"]);
            if video["codec"] == "hevc" {
                push(&["-tag:v", "hvc1"]);
            }
        }
        Picture::Height(height) => {
            let rate = HEIGHTS.iter().find(|h| h.0 == height).map_or(4000, |h| h.1);
            let hdr = !video["hdr"].as_str().unwrap_or_default().is_empty();
            let mut filters: Vec<String> = Vec::new();
            if nvidia {
                if video["interlaced"] == true {
                    filters.push("yadif_cuda".into());
                }
                filters.push(format!(
                    "scale_cuda=w=-2:h='min({height},ih)':format={}",
                    if hdr { "p010le" } else { "yuv420p" }
                ));
                if hdr {
                    // Already small here, so the processor keeps up with the tones.
                    filters.push(format!("hwdownload,format=p010le,{TONES},format=yuv420p"));
                }
            } else if gpu.is_some() {
                if video["interlaced"] == true {
                    filters.push("deinterlace_vaapi".into());
                }
                filters.push(format!(
                    "scale_vaapi=w=-2:h='min({height},ih)':format={}",
                    if hdr { "p010" } else { "nv12" }
                ));
                if hdr {
                    filters.push("tonemap_vaapi=format=nv12:t=bt709:m=bt709:p=bt709".into());
                }
            } else {
                if video["interlaced"] == true {
                    filters.push("yadif".into());
                }
                filters.push(format!("scale=w=-2:h='min({height},ih)'"));
                if hdr {
                    filters.push(TONES.into());
                }
                if let Some(b) = variant.burn.filter(|_| image_burn.is_none()) {
                    let order = facts["subtitles"]
                        .as_array()
                        .and_then(|l| l.iter().position(|s| s["index"] == b))
                        .unwrap_or(0);
                    // The path is a digest below the storage root; quote it all the same.
                    let path = source
                        .to_string_lossy()
                        .replace('\\', "\\\\")
                        .replace('\'', "\\'")
                        .replace(':', "\\:");
                    filters.push(format!("subtitles=filename='{path}':si={order}"));
                }
                filters.push("format=yuv420p".into());
            }
            let chain = filters.join(",");
            if let Some(b) = image_burn {
                push(&[
                    "-filter_complex",
                    &format!(
                        "[{picture}][0:{b}]overlay=x=(W-w)/2:y=(H-h)/2:eof_action=pass,{chain}[v]"
                    ),
                    "-map",
                    "[v]",
                ]);
            } else {
                push(&["-map", &picture, "-vf", &chain]);
            }
            let (max, buffer) = (format!("{rate}k"), format!("{}k", rate * 2));
            if nvidia {
                push(&[
                    "-c:v",
                    "h264_nvenc",
                    "-preset",
                    "p4",
                    "-rc",
                    "vbr",
                    "-cq",
                    "24",
                    "-b:v",
                    "0",
                    "-forced-idr",
                    "1",
                    "-maxrate",
                    &max,
                    "-bufsize",
                    &buffer,
                ]);
            } else if gpu.is_some() {
                push(&[
                    "-c:v",
                    "h264_vaapi",
                    "-rc_mode",
                    "VBR",
                    "-b:v",
                    &format!("{}k", rate * 3 / 4),
                    "-maxrate",
                    &max,
                    "-bufsize",
                    &buffer,
                ]);
            } else {
                push(&[
                    "-c:v",
                    "libx264",
                    "-preset",
                    "veryfast",
                    "-crf",
                    "22",
                    "-maxrate",
                    &max,
                    "-bufsize",
                    &buffer,
                    "-sc_threshold",
                    "0",
                ]);
            }
            push(&[
                "-profile:v",
                "high",
                "-force_key_frames",
                &format!("expr:gte(t,{start:.3}+n_forced*{SEGMENT})"),
            ]);
        }
    }
    match variant.audio {
        Some((index, copy)) => {
            push(&["-map", &format!("0:{index}")]);
            if copy {
                push(&["-c:a", "copy"]);
            } else {
                push(&["-c:a", "aac", "-b:a", "192k", "-ac", "2", "-ar", "48000"]);
            }
        }
        None => push(&["-an"]),
    }
    push(&[
        "-sn",
        "-dn",
        "-map_metadata",
        "-1",
        "-map_chapters",
        "-1",
        "-avoid_negative_ts",
        "disabled",
        "-max_muxing_queue_size",
        "4096",
        "-movflags",
        "+frag_keyframe+empty_moov+default_base_moof+frag_discont",
        "-frag_size",
        "4000000",
        "-f",
        "mp4",
        "pipe:1",
    ]);
    a
}

struct Run {
    source: PathBuf,
    dir: PathBuf,
    args: Vec<String>,
    starts: Vec<f64>,
    first: usize,
    wanted: watch::Receiver<usize>,
    next: watch::Sender<usize>,
    stop: watch::Receiver<bool>,
}

impl Run {
    /// Writes segments from `first` on until the end, a stop, or parts that exist already.
    async fn run(mut self) {
        let mut stop = self.stop.clone();
        let result = tokio::select! {
            made = self.convert() => made,
            _ = stop.wait_for(|s| *s) => Ok(()),
        };
        if let Err(e) = result {
            eprintln!("Media: a conversion ended early: {e}");
        }
    }

    async fn convert(&mut self) -> std::io::Result<()> {
        if !exists(&self.source).await {
            return Err(std::io::Error::other("The file is not there."));
        }
        // The cache may have been cleared since the stream was opened.
        tokio::fs::create_dir_all(&self.dir).await?;
        let mut child = build_command("ffmpeg")
            .args(&self.args)
            .stderr(Stdio::piped())
            .spawn()?;
        // When memory runs out, a conversion goes before anything else of Dar.
        if let Some(pid) = child.id() {
            let _ = tokio::fs::write(format!("/proc/{pid}/oom_score_adj"), "800").await;
        }
        let mut stderr = child.stderr.take().expect("stderr");
        let errors = tokio::spawn(async move {
            let mut out = vec![0u8; 2000];
            let mut have = 0;
            while have < out.len() {
                match stderr.read(&mut out[have..]).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => have += n,
                }
            }
            // Keep the pipe empty, or ffmpeg stops on it.
            let mut rest = [0u8; 4096];
            while matches!(stderr.read(&mut rest).await, Ok(n) if n > 0) {}
            out.truncate(have);
            String::from_utf8_lossy(&out).into_owned()
        });
        let mut out =
            tokio::io::BufReader::with_capacity(256 * 1024, child.stdout.take().expect("stdout"));
        let mut init: Vec<u8> = Vec::new();
        let mut fragments: Option<Fragments> = None;
        let mut current = self.first;
        let mut segment: Vec<u8> = Vec::new();
        let mut skip = false;
        while let Some(mut part) = read_box(&mut out).await? {
            match &part.kind {
                b"ftyp" => init = part.data,
                b"moov" => {
                    init.extend_from_slice(&part.data);
                    fragments = Some(Fragments::new(tracks(&part.data)));
                    // Every run of a variant writes the same header; the first one stays.
                    let file = self.dir.join("init.mp4");
                    if !exists(&file).await {
                        write_atomic(&file, &init).await?;
                    }
                    self.next.send_modify(|_| {});
                }
                b"moof" => {
                    let Some(at) = fragments.as_mut().and_then(|f| f.correct(&mut part.data))
                    else {
                        return Err(std::io::Error::other("Unexpected fragment."));
                    };
                    // Keyframe times are rounded to milliseconds in some indexes.
                    let place = self.starts.partition_point(|s| *s <= at + 0.05).max(1) - 1;
                    skip = place < self.first;
                    if skip {
                        continue;
                    }
                    while current < place {
                        self.write(current, &std::mem::take(&mut segment)).await?;
                        current += 1;
                        if !self.room(current).await {
                            return Ok(());
                        }
                    }
                    segment.extend_from_slice(&part.data);
                }
                b"mdat" if !skip => segment.extend_from_slice(&part.data),
                _ => {}
            }
        }
        let status = child.wait().await?;
        if !status.success() {
            let reason = errors.await.unwrap_or_default();
            return Err(std::io::Error::other(
                reason.lines().take(3).collect::<Vec<_>>().join(" "),
            ));
        }
        // The end. The file may be a little shorter than it says: the rest is empty.
        for n in current..self.starts.len() {
            self.write(n, &std::mem::take(&mut segment)).await?;
        }
        Ok(())
    }

    async fn write(&self, n: usize, data: &[u8]) -> std::io::Result<()> {
        let file = segment_file(&self.dir, n);
        if !exists(&file).await {
            write_atomic(&file, data).await?;
        }
        let _ = self.next.send(n + 1);
        Ok(())
    }

    /// Waits until the player is near enough. False when there is nothing left to make here.
    async fn room(&mut self, next: usize) -> bool {
        let mut made = true;
        for n in next..(next + AHEAD).min(self.starts.len()) {
            made &= exists(&segment_file(&self.dir, n)).await;
        }
        if made {
            return false;
        }
        self.wanted.wait_for(|w| next < *w + AHEAD).await.is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn facts() -> Value {
        json!({ "container": "matroska", "duration": 40.0, "startTime": 0,
            "video": { "index": 0, "codec": "h264", "hdr": "", "interlaced": false },
            "audio": [{ "index": 1, "codec": "ac3" }, { "index": 2, "codec": "aac" }],
            "subtitles": [{ "index": 3, "kind": "styled" }, { "index": 4, "kind": "image" }] })
    }

    #[test]
    fn variants_name_only_what_the_file_holds() {
        for good in [
            "copy-a1-n",
            "copy-a2c-n",
            "720-a1-b3",
            "1080-n-b4",
            "480-a2-n",
        ] {
            assert_eq!(Variant::parse(good, &facts()).unwrap().to_string(), good);
        }
        // AC-3 is not copied, a picture that is copied cannot be drawn on, and odd sizes are refused.
        for bad in [
            "copy-a1c-n",
            "copy-a1-b3",
            "721-a1-n",
            "copy-a9-n",
            "copy-a1",
            "copy-a1-n-n",
            "../-n-n",
        ] {
            assert!(Variant::parse(bad, &facts()).is_none(), "{bad}");
        }
    }

    async fn run(name: &str, args: &[&str]) -> String {
        let out = tokio::process::Command::new(name)
            .args(args)
            .output()
            .await
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    async fn first_sound(file: &Path) -> f64 {
        let file = file.to_str().unwrap();
        let args = [
            "-v",
            "error",
            "-select_streams",
            "a",
            "-show_entries",
            "packet=pts_time",
            "-of",
            "csv=p=0",
            file,
        ];
        run("ffprobe", &args)
            .await
            .lines()
            .filter_map(|l| l.trim_end_matches(',').parse::<f64>().ok())
            .fold(f64::MAX, f64::min)
    }

    /// The real thing, where ffmpeg is installed (the development shell has it).
    #[tokio::test]
    async fn segments_from_different_runs_stand_at_their_own_time() {
        if std::process::Command::new("ffmpeg")
            .arg("-version")
            .output()
            .is_err()
        {
            return;
        }
        let root = std::env::temp_dir().join(format!("dar-stream-{}", crate::root::uuid()));
        std::fs::create_dir_all(&root).unwrap();
        let clip = root.join("clip.mkv");
        run(
            "ffmpeg",
            &[
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=s=320x180:r=24000/1001",
                "-f",
                "lavfi",
                "-i",
                "sine=440",
                "-t",
                "40",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-bf",
                "3",
                "-g",
                "60",
                "-c:a",
                "ac3",
                clip.to_str().unwrap(),
            ],
        )
        .await;
        let probe = super::super::probe::probe(&clip, "clip.mkv").await.unwrap();
        let cache = Arc::new(Cache::open(&root.join("cache"), 1 << 30).await.unwrap());
        let streams = Streams::new(
            cache,
            Limits {
                conversions: 1,
                per_account: 1,
                copies: 2,
                // Set it to test the conversions of a machine that has one.
                gpu: std::env::var("DAR_MEDIA_GPU").ok(),
            },
        );
        let viewer = |p: &str| Viewer {
            account: "a".into(),
            playback: p.into(),
        };
        for (name, exact) in [("copy-a1-n", true), ("360-a1-n", false)] {
            let variant = Variant::parse(name, &probe.facts).unwrap();
            let key = streams
                .open(&clip, "blob", &probe.facts, &variant)
                .await
                .unwrap();
            let starts = streams.starts(&key);
            assert!(starts.len() >= 5, "{starts:?}");
            // The third segment before anything else exists, then the first, then the one between.
            for n in [3, 0, 2] {
                let (init, codecs) = streams.init(&key, &viewer("one"), n).await.unwrap();
                assert!(
                    codecs.starts_with("avc1.") && codecs.ends_with(",mp4a.40.2"),
                    "{codecs}"
                );
                let part = streams.segment(&key, n, &viewer("one")).await.unwrap();
                let whole = root.join("part.mp4");
                let (init, part) = (std::fs::read(init).unwrap(), std::fs::read(part).unwrap());
                let video = super::super::fmp4::first_shown(&init_tracks(&init), &part).unwrap();
                std::fs::write(&whole, [init, part].concat()).unwrap();
                let audio = first_sound(&whole).await;
                assert!(
                    (video - starts[n]).abs() < if exact { 0.002 } else { 0.045 },
                    "{name} {n}: {video} for {}",
                    starts[n]
                );
                // The sound may start a few encoder frames early, never late.
                assert!(
                    (audio - video).abs() < 0.2,
                    "{name} {n}: sound {audio}, picture {video}"
                );
            }
            assert!(
                !streams.lock().streams[&key].gpu_failed,
                "the render device did not do it"
            );
            let list = streams.playlist(&key, "one").unwrap();
            assert_eq!(list.matches("#EXTINF").count(), starts.len());
            streams.stop("one");
        }
        // A second conversion is refused while one runs, and gets its turn when that one stops.
        let v = |h: &str| Variant::parse(&format!("{h}-a1-n"), &probe.facts).unwrap();
        let a = streams
            .open(&clip, "blob", &probe.facts, &v("480"))
            .await
            .unwrap();
        let b = streams
            .open(&clip, "blob", &probe.facts, &v("720"))
            .await
            .unwrap();
        streams.encoder(&a, 0, &viewer("one")).unwrap();
        assert_eq!(
            streams
                .segment(&b, 0, &viewer("two"))
                .await
                .unwrap_err()
                .code,
            "mediaBusy"
        );
        streams.stop("one");
        streams.segment(&b, 0, &viewer("two")).await.unwrap();
        streams.close();
        let _ = std::fs::remove_dir_all(&root);
    }
}
