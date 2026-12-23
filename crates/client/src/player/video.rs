//! Feeds a `<video>`: the file itself, HLS where the browser plays it, or its segments through
//! Media Source Extensions elsewhere.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use leptos::prelude::*;
use leptos::task::spawn_local;
use serde::Deserialize;
use serde_json::{Value, json};
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;
use web_sys::{HtmlVideoElement, MediaSource, SourceBuffer};

use crate::api::{self, RequestError};
use crate::ui::{Listener, document, window};

/// Seconds loaded ahead of the picture, and kept behind it.
const AHEAD: f64 = 40.0;
const BEHIND: f64 = 60.0;

/// The answer of `POST /api/v1/videos/items/{id}/play`.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Plan {
    /// `direct`, `remux` or `transcode`.
    pub mode: String,
    /// `file` or `hls`.
    #[serde(rename = "type")]
    pub kind: String,
    pub url: String,
    /// For `hls`: the folder of the segments and when each one starts.
    pub base: String,
    pub segments: Vec<f64>,
    pub variant: String,
    /// The subtitle drawn into the picture, if any.
    pub burned: Option<String>,
    /// Names this playback; send it with the next plan for the same player.
    pub playback: String,
    pub duration: f64,
    pub width: f64,
    pub height: f64,
    pub audio: Vec<AudioTrack>,
    pub audio_index: Option<u32>,
    pub subtitles: Vec<Subtitle>,
    pub qualities: Vec<Quality>,
    pub chapters: Vec<Chapter>,
    pub previews: String,
    pub gpu: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AudioTrack {
    pub index: u32,
    pub codec: String,
    pub language: String,
    pub label: String,
    pub channels: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Subtitle {
    pub id: String,
    pub label: String,
    pub language: String,
    pub forced: bool,
    pub default: bool,
    /// `text`, `styled` or `image`. Image subtitles have no `url`: they can only be burned in.
    pub kind: String,
    /// `embedded` or `file`.
    pub source: String,
    pub url: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Quality {
    /// `original` or a height, as sent back in `quality`.
    pub id: String,
    pub label: String,
    pub height: f64,
    pub bitrate: f64,
}

/// A part worth skipping: `intro` or `credits`.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Marker {
    pub kind: String,
    pub start: f64,
    pub end: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Chapter {
    pub start: f64,
    pub end: f64,
    pub title: String,
}

/// The intro and the credits of a video. The server listens for them on the first request.
pub async fn markers(id: &str) -> Vec<Marker> {
    #[derive(Deserialize)]
    struct Answer {
        markers: Option<Vec<Marker>>,
    }
    for _ in 0..60 {
        match api::get::<Answer>(&format!("/api/v1/videos/items/{id}/markers")).await {
            Ok(Answer { markers: None }) => wait(3000).await,
            Ok(Answer {
                markers: Some(found),
            }) => return found,
            Err(_) => break,
        }
    }
    Vec::new()
}

fn media_source() -> bool {
    js_sys::Reflect::has(&window(), &"MediaSource".into()).unwrap_or(false)
}

/// Apple's own player takes HLS, and brings AirPlay with it. iPhones have nothing else.
fn native_hls() -> bool {
    let apple = js_sys::Reflect::get(&window().navigator(), &"vendor".into())
        .ok()
        .and_then(|v| v.as_string())
        .is_some_and(|v| v.starts_with("Apple"));
    if media_source() && !apple {
        return false;
    }
    probe_element().is_some_and(|v| !v.can_play_type("application/vnd.apple.mpegurl").is_empty())
}

fn probe_element() -> Option<HtmlVideoElement> {
    document().create_element("video").ok()?.dyn_into().ok()
}

/// What this browser plays, for the `browser` field of a play request.
pub fn browser() -> Value {
    let element = probe_element();
    let plays = |mime: &str| {
        media_source() && MediaSource::is_type_supported(mime)
            || element
                .as_ref()
                .is_some_and(|v| !v.can_play_type(mime).is_empty())
    };
    let pick = |list: &[(&str, &str)]| -> Vec<String> {
        list.iter()
            .filter(|(_, mime)| plays(mime))
            .map(|(name, _)| (*name).to_owned())
            .collect()
    };
    let hdr = window()
        .match_media("(dynamic-range: high)")
        .ok()
        .flatten()
        .is_some_and(|m| m.matches());
    json!({
        "video": pick(&[
            ("h264", "video/mp4; codecs=\"avc1.640028\""),
            ("hevc", "video/mp4; codecs=\"hvc1.1.6.L120.90\""),
            ("hevc10", "video/mp4; codecs=\"hvc1.2.4.L120.90\""),
            ("av1", "video/mp4; codecs=\"av01.0.08M.08\""),
            ("av110", "video/mp4; codecs=\"av01.0.08M.10\""),
            ("vp9", "video/mp4; codecs=\"vp09.00.41.08\""),
            ("vp910", "video/mp4; codecs=\"vp09.02.41.10\""),
            ("vp8", "video/webm; codecs=\"vp8\""),
        ]),
        "audio": pick(&[
            ("aac", "audio/mp4; codecs=\"mp4a.40.2\""),
            ("mp3", "audio/mpeg"),
            ("opus", "audio/mp4; codecs=\"opus\""),
            ("flac", "audio/mp4; codecs=\"flac\""),
            ("vorbis", "audio/webm; codecs=\"vorbis\""),
            ("ac3", "audio/mp4; codecs=\"ac-3\""),
            ("eac3", "audio/mp4; codecs=\"ec-3\""),
        ]),
        "containers": pick(&[("mp4", "video/mp4"), ("webm", "video/webm"), ("matroska", "video/x-matroska")]),
        "hdr": hdr,
    })
}

struct Feed {
    video: HtmlVideoElement,
    plan: Plan,
    on_error: Callback<String>,
    source: MediaSource,
    buffer: RefCell<Option<SourceBuffer>>,
    closed: Cell<bool>,
    working: Cell<bool>,
    initial_start: Cell<f64>,
    /// Segments that hold less than they say (the end of a short sound track, for one). They are not
    /// loaded again until the next seek.
    short: RefCell<HashSet<usize>>,
    listeners: RefCell<Vec<Listener>>,
}

/// One attached source. Dropping it detaches the video and ends its conversion.
pub struct VideoSource {
    video: HtmlVideoElement,
    feed: Option<Rc<Feed>>,
    object: Option<String>,
    stop: Option<(String, String)>,
}

impl VideoSource {
    /// Keeps the server-side playback slot alive when dropping this source to immediately attach
    /// another variant with the same `playback` ID (e.g. changing quality, audio, or subtitles).
    pub fn keep_playback(&mut self) {
        self.stop = None;
    }

    /// Starts loading `plan` at `start` seconds. The caller sets `currentTime` nowhere else than
    /// through the element, as usual. Errors that end playback go to `on_error`.
    pub fn attach(
        video: &HtmlVideoElement,
        plan: &Plan,
        start: f64,
        csrf: &str,
        on_error: Callback<String>,
    ) -> Self {
        let mut this = Self {
            video: video.clone(),
            feed: None,
            object: None,
            stop: (plan.kind == "hls").then(|| (plan.playback.clone(), csrf.to_owned())),
        };
        if plan.kind != "hls" || native_hls() || !media_source() {
            let at = if start > 0.0 && plan.kind != "hls" {
                format!("#t={start:.2}")
            } else {
                String::new()
            };
            video.set_src(&format!("{}{at}", plan.url));
            if start > 0.0 {
                video.set_current_time(start);
            }
            return this;
        }
        let Ok(source) = MediaSource::new() else {
            on_error.run("This browser cannot play this video.".into());
            return this;
        };
        let Ok(object) = web_sys::Url::create_object_url_with_source(&source) else {
            on_error.run("This browser cannot play this video.".into());
            return this;
        };
        let clamped_start = if start > 0.0 && plan.duration > 0.5 {
            start.min((plan.duration - 0.5).max(0.0))
        } else {
            start.max(0.0)
        };
        let feed = Rc::new(Feed {
            video: video.clone(),
            plan: plan.clone(),
            on_error,
            source: source.clone(),
            buffer: RefCell::new(None),
            closed: Cell::new(false),
            working: Cell::new(false),
            initial_start: Cell::new(clamped_start),
            short: RefCell::default(),
            listeners: RefCell::new(Vec::new()),
        });
        let listen = |target: &web_sys::EventTarget, name: &'static str, f: fn(&Rc<Feed>)| {
            let weak = Rc::downgrade(&feed);
            Listener::new(target, name, false, move |_| {
                if let Some(feed) = weak.upgrade() {
                    f(&feed);
                }
            })
        };
        let listeners = vec![
            listen(&source, "sourceopen", |f| f.clone().open()),
            listen(video, "timeupdate", |f| f.clone().fill()),
            listen(video, "seeking", |f| {
                f.short.borrow_mut().clear();
                f.clone().fill();
            }),
            listen(video, "waiting", |f| f.step_over()),
            listen(video, "play", |f| f.clone().fill()),
        ];
        *feed.listeners.borrow_mut() = listeners;
        video.set_src(&object);
        this.feed = Some(feed);
        this.object = Some(object);
        this
    }
}

impl Drop for VideoSource {
    fn drop(&mut self) {
        if let Some(feed) = &self.feed {
            feed.closed.set(true);
            feed.listeners.borrow_mut().clear();
        }
        let _ = self.video.pause();
        let _ = self.video.remove_attribute("src");
        self.video.load();
        if let Some(object) = &self.object {
            let _ = web_sys::Url::revoke_object_url(object);
        }
        if let Some((playback, csrf)) = self.stop.take() {
            spawn_local(async move {
                let _ = api::send::<Value>(
                    &format!("/api/v1/videos/playback/{playback}/stop"),
                    "POST",
                    Some(json!({})),
                    &csrf,
                )
                .await;
            });
        }
    }
}

async fn bytes(url: &str) -> Result<js_sys::ArrayBuffer, RequestError> {
    let failed = |status| RequestError {
        status,
        message: "The connection was interrupted. Try again.".into(),
    };
    let response = api::fetch(url, api::Req::default()).await?;
    if !response.ok() {
        let status = response.status();
        let text = match response.text() {
            Ok(p) => JsFuture::from(p).await.ok().and_then(|t| t.as_string()),
            Err(_) => None,
        };
        let message = text
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
            .and_then(|v| v["error"]["message"].as_str().map(str::to_owned));
        return Err(RequestError {
            status,
            message: message.unwrap_or_else(|| "This video cannot be played.".into()),
        });
    }
    let status = response.status();
    let data = response.array_buffer().map_err(|_| failed(status))?;
    Ok(JsFuture::from(data)
        .await
        .map_err(|_| failed(status))?
        .unchecked_into())
}

async fn wait(ms: i32) {
    let promise = js_sys::Promise::new(&mut |resolve, _| {
        let _ = window().set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, ms);
    });
    let _ = JsFuture::from(promise).await;
}

impl Feed {
    fn current_pos(&self) -> f64 {
        let initial = self.initial_start.get();
        if initial > 0.0 && self.video.ready_state() == 0 {
            initial
        } else {
            self.video.current_time()
        }
    }

    fn address(&self, name: &str) -> String {
        let near = self.at(self.current_pos());
        format!(
            "{}{name}?p={}&near={near}",
            self.plan.base, self.plan.playback
        )
    }

    /// The segment that holds a time.
    fn at(&self, time: f64) -> usize {
        self.plan
            .segments
            .partition_point(|s| *s <= time + 0.01)
            .max(1)
            - 1
    }

    fn end_of(&self, n: usize) -> f64 {
        self.plan
            .segments
            .get(n + 1)
            .copied()
            .unwrap_or(self.plan.duration)
    }

    fn fail(&self, message: String) {
        if !self.closed.replace(true) {
            self.on_error.run(message);
        }
    }

    fn open(self: Rc<Self>) {
        if self.buffer.borrow().is_some() || self.closed.get() {
            return;
        }
        self.source.set_duration(self.plan.duration);
        spawn_local(async move {
            #[derive(Deserialize)]
            struct Codecs {
                mime: String,
            }
            let mut tries = 0;
            let (mime, init) = loop {
                let got = async {
                    let codecs: Codecs = api::get(&self.address("codecs")).await?;
                    Ok::<_, RequestError>((codecs.mime, bytes(&self.address("init.mp4")).await?))
                }
                .await;
                match got {
                    _ if self.closed.get() => return,
                    Ok(got) => break got,
                    Err(e) => {
                        if !self.again(&e, &mut tries).await {
                            return self.fail(e.message);
                        }
                    }
                }
            };
            let Ok(buffer) = self.source.add_source_buffer(&mime) else {
                return self.fail("This browser cannot play this video.".into());
            };
            *self.buffer.borrow_mut() = Some(buffer);
            if self.append(&init).await.is_err() {
                return self.fail("This browser cannot play this video.".into());
            }
            let start = self.initial_start.replace(0.0);
            if start > 0.0 {
                self.video.set_current_time(start);
            }
            self.fill();
        });
    }

    /// Whether to ask again after an error, having waited.
    async fn again(&self, e: &RequestError, tries: &mut u32) -> bool {
        // Gone, unsupported, busy, or not (or no longer) shared: asking again changes nothing.
        if [400, 401, 403, 404, 415, 502, 503].contains(&e.status) || *tries >= 5 {
            return false;
        }
        *tries += 1;
        wait(700 * *tries as i32).await;
        true
    }

    async fn append(&self, data: &js_sys::ArrayBuffer) -> Result<(), JsValue> {
        let buffer = self.buffer.borrow().clone().ok_or(JsValue::NULL)?;
        settled(&buffer).await;
        if self.closed.get() {
            return Ok(());
        }
        buffer.append_buffer_with_array_buffer(data)?;
        settled(&buffer).await;
        Ok(())
    }

    async fn remove(&self, from: f64, to: f64) {
        let Some(buffer) = self.buffer.borrow().clone() else {
            return;
        };
        if to > from {
            settled(&buffer).await;
            if buffer.remove(from, to).is_ok() {
                settled(&buffer).await;
            }
        }
    }

    /// The first segment within reach that is not loaded.
    fn missing(&self) -> Option<usize> {
        let now = self.video.current_time();
        let ranges = self.video.buffered();
        let holds = |time: f64| {
            (0..ranges.length()).any(|i| {
                ranges.start(i).is_ok_and(|s| s <= time) && ranges.end(i).is_ok_and(|e| e > time)
            })
        };
        let mut n = self.at(now);
        while n < self.plan.segments.len() && self.plan.segments[n] < now + AHEAD {
            let (start, end) = (self.plan.segments[n].max(0.0), self.end_of(n));
            // Look inside the segment: its edges are off by up to a frame.
            let mid = (start + end) / 2.0;
            let inside = if n == self.at(now) {
                (now + 0.15).min(mid).max((start + 0.12).min(mid))
            } else {
                mid
            };
            let held = holds(inside) && holds((end - 0.25).max(inside));
            if !held && !self.short.borrow().contains(&n) {
                return Some(n);
            }
            n += 1;
        }
        None
    }

    /// Steps over a gap too small to see, which some browsers would wait at.
    fn step_over(&self) {
        let now = self.video.current_time();
        let ranges = self.video.buffered();
        for i in 0..ranges.length() {
            if let Ok(start) = ranges.start(i)
                && start > now
                && start - now < 0.5
            {
                return self.video.set_current_time(start + 0.01);
            }
        }
    }

    fn fill(self: Rc<Self>) {
        if self.closed.get() || self.buffer.borrow().is_none() || self.working.replace(true) {
            return;
        }
        spawn_local(async move {
            let mut tries = 0;
            while let Some(n) = self.missing() {
                match bytes(&self.address(&format!("{n}.m4s"))).await {
                    _ if self.closed.get() => return,
                    Err(e) => {
                        if !self.again(&e, &mut tries).await {
                            return self.fail(e.message);
                        }
                        continue;
                    }
                    Ok(data) => {
                        tries = 0;
                        let now = self.video.current_time();
                        self.remove(0.0, now - BEHIND).await;
                        if self.append(&data).await.is_err() {
                            // Full: keep only what is around the picture, then try once more.
                            self.remove(0.0, now - 5.0).await;
                            self.remove(now + AHEAD, self.plan.duration + 60.0).await;
                            if self.append(&data).await.is_err() {
                                return self.fail("This browser cannot play this video.".into());
                            }
                        }
                        if self.missing() == Some(n) {
                            self.short.borrow_mut().insert(n);
                        }
                        if n + 1 == self.plan.segments.len()
                            && self.source.ready_state() == web_sys::MediaSourceReadyState::Open
                        {
                            let _ = self.source.end_of_stream();
                        }
                    }
                }
                if self.closed.get() {
                    return;
                }
            }
            self.working.set(false);
        });
    }
}

/// Waits until a source buffer takes the next operation.
async fn settled(buffer: &SourceBuffer) {
    for _ in 0..2000 {
        if !buffer.updating() {
            return;
        }
        wait(5).await;
    }
}
