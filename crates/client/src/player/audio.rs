//! The audio player: one queue and one `<audio>` element for the whole client. It is created with
//! the signed-in page and lives until sign-out.

use std::cell::{Cell, RefCell};

use leptos::prelude::*;
use leptos::task::spawn_local;
use send_wrapper::SendWrapper;
use serde::{Deserialize, Serialize};
use serde_json::json;
use wasm_bindgen::prelude::*;
use web_sys::{HtmlAudioElement, HtmlMediaElement};

use super::progress;
use crate::api::{self, BrowserSession};
use crate::ui::{Listener, document, window};

/// A file in the queue: an item of `GET /api/v1/audio/queue`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Track {
    pub id: String,
    pub section: String,
    pub title_id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration: f64,
    pub art: String,
    pub container: String,
    pub audio: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gain: Option<Gain>,
    pub state: Option<TrackState>,
    /// Names this place in the queue; the same file may be in it twice.
    pub key: u32,
    /// The place before shuffling.
    pub order: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Gain {
    pub track: Option<f64>,
    pub album: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TrackState {
    pub position: f64,
    pub finished: bool,
}

impl Track {
    /// Audiobooks, recordings and podcasts: their place is kept, and skipping goes by seconds.
    pub fn spoken(&self) -> bool {
        self.section != "music"
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum Repeat {
    #[default]
    Off,
    All,
    One,
}

/// When playback ends by itself.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Sleep {
    /// At this moment (`Date.now()`).
    At(f64),
    /// With the current file.
    TrackEnd,
}

/// What a reload brings back.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    tracks: Vec<Track>,
    index: usize,
    position: f64,
    shuffle: bool,
    repeat: Repeat,
    volume: Option<f64>,
    rate: Option<f64>,
}

/// Tracks kept over a reload, around the current one.
const KEPT: usize = 500;
/// Seconds between progress reports.
const REPORT: f64 = 10.0;

/// The player. Signals are for reading; change it through the methods.
#[derive(Clone, Copy)]
pub struct Player {
    pub queue: RwSignal<Vec<Track>>,
    pub index: RwSignal<usize>,
    pub playing: RwSignal<bool>,
    /// Waiting for data, or for the server to convert the file.
    pub loading: RwSignal<bool>,
    /// Why the current file does not play; empty when all is well.
    pub error: RwSignal<String>,
    pub position: RwSignal<f64>,
    pub duration: RwSignal<f64>,
    pub shuffle: RwSignal<bool>,
    pub repeat: RwSignal<Repeat>,
    /// 0 to 1.
    pub volume: RwSignal<f64>,
    pub muted: RwSignal<bool>,
    /// 0.5 to 3; used for spoken files only.
    pub rate: RwSignal<f64>,
    pub sleep: RwSignal<Option<Sleep>>,
    /// The file that plays, or `None` with an empty queue.
    pub current: Memo<Option<Track>>,
    shared: crate::shared::Context,
    inner: StoredValue<SendWrapper<Inner>>,
}

struct Inner {
    audio: HtmlAudioElement,
    csrf: String,
    storage: String,
    listeners: RefCell<Vec<Listener>>,
    /// Counts loads, so that an answer for an earlier file is dropped.
    load: Cell<u32>,
    keys: Cell<u32>,
    started: Cell<f64>,
    reported: Cell<f64>,
    /// Where to start once the length is known.
    seek: Cell<f64>,
    /// Where the queue being fetched starts, when not where it was left.
    begin: Cell<Option<f64>>,
    wanted: Cell<bool>,
    /// What else on the page made sound last: a podcast in News, a voice note, a preview.
    other: RefCell<Option<HtmlMediaElement>>,
}

/// The player of the signed-in page.
pub fn use_player() -> Player {
    expect_context()
}

impl Player {
    /// Creates the player and provides it to everything below the current owner.
    pub fn provide(session: &BrowserSession) -> Self {
        let audio: HtmlAudioElement = document()
            .create_element("audio")
            .expect("audio")
            .unchecked_into();
        audio.set_id("dar-audio");
        audio.set_preload("auto");
        if let Some(body) = document().body() {
            let _ = body.append_child(&audio);
        }
        let queue = RwSignal::new(Vec::<Track>::new());
        let index = RwSignal::new(0);
        let this = Self {
            queue,
            index,
            playing: RwSignal::new(false),
            loading: RwSignal::new(false),
            error: RwSignal::new(String::new()),
            position: RwSignal::new(0.0),
            duration: RwSignal::new(0.0),
            shuffle: RwSignal::new(false),
            repeat: RwSignal::new(Repeat::Off),
            volume: RwSignal::new(1.0),
            muted: RwSignal::new(false),
            rate: RwSignal::new(1.0),
            sleep: RwSignal::new(None),
            current: Memo::new(move |_| queue.with(|q| q.get(index.get()).cloned())),
            shared: crate::shared::context(),
            inner: StoredValue::new(SendWrapper::new(Inner {
                audio: audio.clone(),
                csrf: session.csrf_token.clone(),
                storage: format!("dar.audio.{}", session.user.id),
                listeners: RefCell::default(),
                load: Cell::new(0),
                keys: Cell::new(1),
                started: Cell::new(0.0),
                reported: Cell::new(0.0),
                seek: Cell::new(0.0),
                begin: Cell::new(None),
                wanted: Cell::new(false),
                other: RefCell::default(),
            })),
        };
        this.listen(&audio);
        this.restore();
        Effect::new(move |_| {
            this.shared.preferences.value.with(|_| ());
            this.apply();
        });
        on_cleanup(move || {
            this.report();
            this.save();
            this.inner.try_with_value(|i| {
                i.listeners.borrow_mut().clear();
                let _ = i.audio.pause();
                i.audio.remove();
            });
            set_session(&JsValue::NULL, "none");
        });
        provide_context(this);
        this
    }

    fn with<T>(&self, f: impl FnOnce(&Inner) -> T) -> Option<T> {
        self.inner.try_with_value(|i| f(i))
    }

    fn listen(self, audio: &HtmlAudioElement) {
        let on = |name: &'static str, f: fn(Player)| {
            Listener::new(audio, name, false, move |_| {
                if self.inner.try_with_value(|_| ()).is_some() {
                    f(self);
                }
            })
        };
        let list = vec![
            on("play", |p| p.playing.set(true)),
            on("pause", |p| {
                p.playing.set(false);
                p.report();
                p.save();
                p.show_state();
            }),
            on("playing", |p| {
                p.loading.set(false);
                p.error.set(String::new());
                p.show_state();
            }),
            on("canplay", |p| p.loading.set(false)),
            on("waiting", |p| p.loading.set(true)),
            on("loadedmetadata", |p| {
                p.with(|i| {
                    let at = i.seek.replace(0.0);
                    if at > 0.0 {
                        i.audio.set_current_time(at);
                    }
                    if i.audio.duration().is_finite() {
                        p.duration.set(i.audio.duration());
                    }
                });
                p.apply();
            }),
            on("timeupdate", Player::tick),
            on("seeked", |p| {
                p.tick();
                p.report();
                p.show_state();
            }),
            on("ended", Player::ended),
            on("error", |p| {
                let empty = p.with(|i| !i.audio.has_attribute("src")).unwrap_or(true);
                if !empty {
                    p.loading.set(false);
                    p.playing.set(false);
                    p.error.set("This file could not be played.".into());
                }
            }),
            Listener::new(&window(), "pagehide", false, move |_| {
                self.report();
                self.save();
            }),
            Listener::new(&document(), "play", true, move |e| {
                if let Some(el) = e.target().and_then(|t| t.dyn_into().ok()) {
                    self.alone(el);
                }
            }),
        ];
        self.with(|i| *i.listeners.borrow_mut() = list);
        for (name, f) in [
            ("play", (|p, _| p.play()) as fn(Player, JsValue)),
            ("pause", |p, _| p.pause()),
            ("nexttrack", |p, _| p.next()),
            ("previoustrack", |p, _| p.previous()),
            ("seekbackward", |p, _| p.seek_by(-15.0)),
            ("seekforward", |p, _| p.seek_by(30.0)),
            ("seekto", |p, e| {
                let at = js_sys::Reflect::get(&e, &"seekTime".into()).ok();
                if let Some(at) = at.and_then(|v| v.as_f64()) {
                    p.seek(at);
                }
            }),
        ] {
            let run = Closure::<dyn FnMut(JsValue)>::new(move |e: JsValue| {
                if self.inner.try_with_value(|_| ()).is_some() {
                    f(self, e);
                }
            });
            // The handlers stay for the page's life; a signed-out player ignores them.
            media_session("setActionHandler", &[&name.into(), &run.into_js_value()]);
        }
    }

    // ---------- What plays ----------

    /// Replaces the queue with what `source` names (`title:<id>`, `list:<id>`, `mix:<id>`,
    /// `artist:<name>`, `genre:<name>`, `tracks`) and plays from the file `start`, or the first.
    pub fn play_source(self, source: &str, library: &str, start: Option<String>, shuffled: bool) {
        self.prepare();
        let (source, library) = (source.to_owned(), library.to_owned());
        spawn_local(async move {
            match fetch_queue(&json!({ "source": source, "library": library }), self).await {
                Ok(tracks) => self.play_tracks(tracks, start, shuffled),
                Err(e) => {
                    self.loading.try_set(false);
                    self.error.try_set(e);
                }
            }
        });
    }

    /// Like [`Self::play_source`], from `position` in the file `start` (a chapter).
    pub fn play_source_at(self, source: &str, library: &str, start: String, position: f64) {
        self.play_source(source, library, Some(start), false);
        self.with(|i| i.begin.set(Some(position)));
    }

    /// The token for changes, for the player's own views.
    pub fn csrf(self) -> String {
        self.with(|i| i.csrf.clone()).unwrap_or_default()
    }

    /// Replaces the queue with these files.
    pub fn play_files(self, ids: Vec<String>, start: Option<String>) {
        self.prepare();
        spawn_local(async move {
            match fetch_queue(&json!({ "source": "files", "ids": ids }), self).await {
                Ok(tracks) => self.play_tracks(tracks, start, false),
                Err(e) => {
                    self.loading.try_set(false);
                    self.error.try_set(e);
                }
            }
        });
    }

    /// Browsers allow sound only from a click, and the queue arrives after it: a play call made
    /// now unlocks the element for later.
    fn prepare(self) {
        self.error.set(String::new());
        self.loading.set(true);
        self.with(|i| {
            i.begin.set(None);
            if !i.audio.has_attribute("src")
                && let Ok(p) = i.audio.play()
            {
                quiet(p);
            }
        });
    }

    pub fn play_tracks(self, tracks: Vec<Track>, start: Option<String>, shuffled: bool) {
        self.report();
        let mut tracks = self.keyed(tracks, 0.0);
        if tracks.is_empty() {
            self.loading.try_set(false);
            return;
        }
        let mut at = start
            .and_then(|id| tracks.iter().position(|t| t.id == id))
            .unwrap_or(0);
        self.shuffle.set(shuffled);
        if shuffled {
            mix(&mut tracks);
            at = 0;
        }
        self.queue.set(tracks);
        let begin = self.with(|i| i.begin.take()).flatten();
        self.load(at, begin, true);
    }

    /// Adds files after the current one (`next`) or at the end. An empty queue starts to play.
    pub fn enqueue(self, body: serde_json::Value, next: bool) {
        spawn_local(async move {
            let Ok(tracks) = fetch_queue(&body, self).await else {
                self.error.try_set("Those files could not be added.".into());
                return;
            };
            let Some(empty) = self.queue.try_with_untracked(Vec::is_empty) else {
                return;
            };
            if empty {
                return self.play_tracks(tracks, None, false);
            }
            let at = self.index.get_untracked();
            self.queue.update(|q| {
                let place = if next { (at + 1).min(q.len()) } else { q.len() };
                let before = q[place - 1].order;
                let after = q.get(place).map_or(before + 1e6, |t| t.order);
                let step = (after - before).abs() / (tracks.len() + 1) as f64;
                let mut new = self.keyed(tracks, 0.0);
                for (n, t) in new.iter_mut().enumerate() {
                    t.order = before + step * (n + 1) as f64;
                }
                q.splice(place..place, new);
            });
            self.save();
        });
    }

    fn keyed(self, mut tracks: Vec<Track>, first: f64) -> Vec<Track> {
        self.with(|i| {
            for (n, t) in tracks.iter_mut().enumerate() {
                i.keys.set(i.keys.get() + 1);
                t.key = i.keys.get();
                t.order = first + n as f64;
            }
        });
        tracks
    }

    /// Plays a place in the queue.
    pub fn jump(self, key: u32) {
        let at = self
            .queue
            .with_untracked(|q| q.iter().position(|t| t.key == key));
        if let Some(at) = at {
            self.report();
            self.load(at, None, true);
        }
    }

    pub fn remove(self, key: u32) {
        let Some(at) = self
            .queue
            .with_untracked(|q| q.iter().position(|t| t.key == key))
        else {
            return;
        };
        let now = self.index.get_untracked();
        let count = self.queue.with_untracked(Vec::len);
        if count == 1 {
            return self.clear();
        }
        let playing = self.playing.get_untracked();
        if at < now {
            // Both together, so that the current track never seems to change.
            batch(|| {
                self.queue.update(|q| drop(q.remove(at)));
                self.index.set(now - 1);
            });
        } else {
            self.queue.update(|q| drop(q.remove(at)));
            if at == now {
                self.load(at.min(count - 2), None, playing);
            }
        }
        self.save();
    }

    /// Moves a place in the queue before another one, or last.
    pub fn reorder(self, key: u32, before: Option<u32>) {
        let current = self.current.get_untracked().map(|t| t.key);
        batch(|| {
            self.queue.update(|q| {
                let Some(from) = q.iter().position(|t| t.key == key) else {
                    return;
                };
                let track = q.remove(from);
                let to = before
                    .and_then(|b| q.iter().position(|t| t.key == b))
                    .unwrap_or(q.len());
                q.insert(to, track);
                if !self.shuffle.get_untracked() {
                    for (n, t) in q.iter_mut().enumerate() {
                        t.order = n as f64;
                    }
                }
            });
            let at = self
                .queue
                .with_untracked(|q| q.iter().position(|t| Some(t.key) == current));
            self.index.set(at.unwrap_or(0));
        });
        self.save();
    }

    /// One sound at a time: `el` started, so what played before it pauses.
    fn alone(self, el: HtmlMediaElement) {
        let own = self.with(|i| *i.audio == el).unwrap_or(true);
        if !own && el.muted() {
            return;
        }
        let before = self
            .with(|i| i.other.replace((!own).then(|| el.clone())))
            .flatten();
        if let Some(before) = before.filter(|b| *b != el) {
            let _ = before.pause();
        }
        if !own && self.playing.get_untracked() {
            self.pause();
        }
    }

    /// Stops and empties the queue; the playback bar goes away.
    pub fn clear(self) {
        self.report();
        self.with(|i| {
            i.load.set(i.load.get() + 1);
            let _ = i.audio.pause();
            let _ = i.audio.remove_attribute("src");
            i.audio.load();
        });
        batch(|| {
            self.queue.set(Vec::new());
            self.index.set(0);
            self.playing.set(false);
            self.loading.set(false);
            self.error.set(String::new());
            self.position.set(0.0);
            self.duration.set(0.0);
            self.sleep.set(None);
        });
        self.save();
        set_session(&JsValue::NULL, "none");
    }

    // ---------- Transport ----------

    pub fn play(self) {
        let Some(track) = self.current.get_untracked() else {
            return;
        };
        let loaded = self.error.with_untracked(String::is_empty)
            && self
                .with(|i| i.audio.has_attribute("src") && i.audio.error().is_none())
                .unwrap_or(false);
        if !loaded {
            let at = self.position.get_untracked();
            return self.load(self.index.get_untracked(), Some(at), true);
        }
        let _ = track;
        self.with(|i| {
            i.wanted.set(true);
            if let Ok(p) = i.audio.play() {
                quiet(p);
            }
        });
    }

    pub fn pause(self) {
        self.with(|i| {
            i.wanted.set(false);
            let _ = i.audio.pause();
        });
        self.loading.set(false);
    }

    pub fn toggle(self) {
        if self.playing.get_untracked() {
            self.pause();
        } else {
            self.play();
        }
    }

    pub fn has_next(self) -> bool {
        self.repeat.get() == Repeat::All || self.index.get() + 1 < self.queue.with(Vec::len)
    }

    pub fn next(self) {
        let count = self.queue.with_untracked(Vec::len);
        let at = self.index.get_untracked() + 1;
        if count == 0 {
            return;
        }
        self.report();
        if at < count {
            self.load(at, None, true);
        } else if self.repeat.get_untracked() == Repeat::All {
            self.load(0, None, true);
        }
    }

    /// Back to the start of the file, or to the one before when it only just began.
    pub fn previous(self) {
        let at = self.index.get_untracked();
        if self.position.get_untracked() > 4.0 || at == 0 {
            self.seek(0.0);
        } else {
            self.report();
            self.load(at - 1, None, true);
        }
    }

    pub fn seek(self, to: f64) {
        let end = self.duration.get_untracked();
        let to = if end > 0.0 {
            to.clamp(0.0, end)
        } else {
            to.max(0.0)
        };
        self.position.set(to);
        self.with(|i| {
            if i.audio.ready_state() == 0 {
                i.seek.set(to);
            } else {
                i.audio.set_current_time(to);
            }
        });
    }

    pub fn seek_by(self, seconds: f64) {
        self.seek(self.position.get_untracked() + seconds);
    }

    pub fn set_volume(self, volume: f64) {
        self.volume.set(volume.clamp(0.0, 1.0));
        self.muted.set(false);
        self.apply();
        self.save();
    }

    pub fn toggle_mute(self) {
        self.muted.update(|m| *m = !*m);
        self.apply();
    }

    pub fn set_rate(self, rate: f64) {
        self.rate.set(rate.clamp(0.5, 3.0));
        self.apply();
        self.save();
        self.show_state();
    }

    pub fn set_shuffle(self, on: bool) {
        self.shuffle.set(on);
        let key = self.current.get_untracked().map(|t| t.key);
        batch(|| {
            self.queue.update(|q| {
                if on {
                    let from = (self.index.get_untracked() + 1).min(q.len());
                    mix(&mut q[from..]);
                } else {
                    q.sort_by(|a, b| a.order.total_cmp(&b.order));
                }
            });
            let at = self
                .queue
                .with_untracked(|q| q.iter().position(|t| Some(t.key) == key));
            self.index.set(at.unwrap_or(0));
        });
        self.save();
    }

    /// Off, then the whole queue, then this file.
    pub fn cycle_repeat(self) {
        self.repeat.update(|r| {
            *r = match r {
                Repeat::Off => Repeat::All,
                Repeat::All => Repeat::One,
                Repeat::One => Repeat::Off,
            }
        });
        self.save();
    }

    pub fn set_sleep(self, sleep: Option<Sleep>) {
        self.sleep.set(sleep);
    }

    // ---------- Inside ----------

    /// Loads a place in the queue. Spoken files go on where they were left.
    fn load(self, at: usize, position: Option<f64>, play: bool) {
        let Some(track) = self.queue.with_untracked(|q| q.get(at).cloned()) else {
            return;
        };
        let resume = track
            .state
            .as_ref()
            .filter(|s| track.spoken() && s.position < track.duration - 15.0)
            .map_or(0.0, |s| s.position);
        let start = position.unwrap_or(resume);
        batch(|| {
            self.index.set(at);
            self.position.set(start);
            self.duration.set(track.duration);
            self.error.set(String::new());
            self.loading.set(play);
        });
        let load = self
            .with(|i| {
                i.load.set(i.load.get() + 1);
                i.started.set(progress::now());
                i.reported.set(-1.0);
                i.seek.set(start);
                i.wanted.set(play);
                i.load.get()
            })
            .unwrap_or_default();
        self.show_track(&track);
        self.save();
        let url = format!("/api/v1/audio/items/{}/sound", track.id);
        if plays(&track) {
            return self.source(&url, load);
        }
        // Another format: ask for the converted form until it is ready. What plays now ends.
        self.with(|i| {
            let _ = i.audio.pause();
        });
        let url = format!("{url}?aac=1");
        spawn_local(async move {
            loop {
                let answer = api::fetch(
                    &url,
                    api::Req {
                        method: "HEAD",
                        ..Default::default()
                    },
                )
                .await;
                if self.with(|i| i.load.get()) != Some(load) {
                    return;
                }
                match answer.map(|a| a.status()) {
                    Ok(202) => pause(2000).await,
                    Ok(200..=299) => return self.source(&url, load),
                    _ => {
                        self.loading.set(false);
                        self.error.set("This file could not be played.".into());
                        return;
                    }
                }
            }
        });
    }

    fn source(self, url: &str, load: u32) {
        self.with(|i| {
            if i.load.get() != load {
                return;
            }
            i.audio.set_src(url);
            i.audio.load();
            if i.wanted.get()
                && let Ok(p) = i.audio.play()
            {
                quiet(p);
            }
        });
        self.apply();
    }

    /// Volume, loudness and speed for the current file.
    fn apply(self) {
        let Some(track) = self.current.get_untracked() else {
            return;
        };
        let mode = self.shared.preferences.value.with_untracked(|p| {
            p.as_ref()
                .and_then(|p| p.rest.get("audioLoudness"))
                .and_then(|v| v.as_str())
                .unwrap_or("album")
                .to_owned()
        });
        let gain = track.gain.clone().unwrap_or_default();
        let gain = match mode.as_str() {
            "track" => gain.track.or(gain.album),
            "album" => gain.album.or(gain.track),
            _ => None,
        }
        .unwrap_or(0.0);
        // Only ever down: louder than the file would clip.
        let level = 10f64.powf(gain.min(0.0) / 20.0);
        self.with(|i| {
            i.audio.set_volume(self.volume.get_untracked() * level);
            i.audio.set_muted(self.muted.get_untracked());
            let rate = if track.spoken() {
                self.rate.get_untracked()
            } else {
                1.0
            };
            i.audio.set_default_playback_rate(rate);
            i.audio.set_playback_rate(rate);
        });
    }

    fn tick(self) {
        let Some(at) = self
            .with(|i| (i.audio.ready_state() > 0).then(|| i.audio.current_time()))
            .flatten()
        else {
            return;
        };
        self.position.set(at);
        if let Some(Sleep::At(when)) = self.sleep.get_untracked()
            && js_sys::Date::now() >= when
        {
            self.sleep.set(None);
            self.pause();
        }
        let last = self.with(|i| i.reported.get()).unwrap_or(0.0);
        let Some(track) = self.current.get_untracked() else {
            return;
        };
        // A song is reported once after some seconds, so that it counts as played lately, and
        // again at its end. Spoken files keep their place all along.
        let due = if track.spoken() {
            (at - last).abs() >= REPORT
        } else {
            last < 0.0 && at >= REPORT
        };
        if due && self.playing.get_untracked() {
            self.report();
        }
    }

    /// Sends where the current file is.
    fn report(self) {
        let Some(track) = self.current.try_get_untracked().flatten() else {
            return;
        };
        self.with(|i| {
            if i.audio.ready_state() == 0 || i.started.get() == 0.0 {
                return;
            }
            let (at, end) = (i.audio.current_time(), i.audio.duration());
            // Nothing was heard yet, or nothing since the last report.
            if at < 2.0 && i.reported.get() < 0.0 || (at - i.reported.get()).abs() < 0.5 {
                return;
            }
            if !track.spoken() && at < REPORT {
                return;
            }
            i.reported.set(at);
            progress::save("audio", &track.id, at, end, i.started.get(), &i.csrf);
        });
        // The queue goes on from here if this file comes round again.
        if track.spoken() {
            let at = self.position.get_untracked();
            self.queue.update_untracked(|q| {
                if let Some(t) = q.iter_mut().find(|t| t.key == track.key) {
                    t.state = Some(TrackState {
                        position: at,
                        finished: false,
                    });
                }
            });
        }
    }

    fn ended(self) {
        self.report();
        if self.sleep.get_untracked() == Some(Sleep::TrackEnd) {
            self.sleep.set(None);
            self.playing.set(false);
            return self.save();
        }
        let at = self.index.get_untracked();
        let count = self.queue.with_untracked(Vec::len);
        match self.repeat.get_untracked() {
            Repeat::One => self.load(at, Some(0.0), true),
            Repeat::All => self.load((at + 1) % count.max(1), None, true),
            Repeat::Off if at + 1 < count => self.load(at + 1, None, true),
            Repeat::Off => {
                self.playing.set(false);
                self.load(0, Some(0.0), false);
            }
        }
    }

    fn save(self) {
        let Some(index) = self.index.try_get_untracked() else {
            return;
        };
        let from = index.saturating_sub(KEPT / 5);
        let saved = Saved {
            tracks: self
                .queue
                .with_untracked(|q| q.iter().skip(from).take(KEPT).cloned().collect()),
            index: index - from,
            position: self.position.get_untracked(),
            shuffle: self.shuffle.get_untracked(),
            repeat: self.repeat.get_untracked(),
            volume: Some(self.volume.get_untracked()),
            rate: Some(self.rate.get_untracked()),
        };
        self.with(|i| {
            if let (Ok(Some(storage)), Ok(text)) =
                (window().local_storage(), serde_json::to_string(&saved))
            {
                let _ = storage.set_item(&i.storage, &text);
            }
        });
    }

    /// Brings back the queue of the last visit, paused.
    fn restore(self) {
        let text = self.with(|i| {
            window()
                .local_storage()
                .ok()
                .flatten()
                .and_then(|s| s.get_item(&i.storage).ok().flatten())
        });
        let Some(saved) = text
            .flatten()
            .and_then(|t| serde_json::from_str::<Saved>(&t).ok())
        else {
            return;
        };
        self.shuffle.set(saved.shuffle);
        self.repeat.set(saved.repeat);
        self.volume.set(saved.volume.unwrap_or(1.0));
        self.rate.set(saved.rate.unwrap_or(1.0));
        if let Some(track) = saved.tracks.get(saved.index).cloned() {
            let top = saved.tracks.iter().map(|t| t.key).max().unwrap_or(0);
            self.with(|i| i.keys.set(top + 1));
            self.duration.set(track.duration);
            self.position.set(saved.position);
            self.queue.set(saved.tracks);
            self.index.set(saved.index);
        }
    }

    fn show_track(self, track: &Track) {
        let object = js_sys::Object::new();
        let art = js_sys::Object::new();
        let set = |o: &js_sys::Object, k: &str, v: &JsValue| {
            let _ = js_sys::Reflect::set(o, &k.into(), v);
        };
        set(&art, "src", &track.art.as_str().into());
        set(&art, "type", &"image/webp".into());
        set(&object, "title", &track.title.as_str().into());
        set(&object, "artist", &track.artist.as_str().into());
        set(&object, "album", &track.album.as_str().into());
        set(&object, "artwork", &js_sys::Array::of1(&art));
        let metadata = js_sys::Reflect::get(&window(), &"MediaMetadata".into())
            .ok()
            .and_then(|c| c.dyn_into::<js_sys::Function>().ok())
            .and_then(|c| js_sys::Reflect::construct(&c, &js_sys::Array::of1(&object)).ok());
        if let Some(metadata) = metadata {
            set_session(&metadata, "paused");
        }
    }

    fn show_state(self) {
        let playing = self.playing.get_untracked();
        if let Some(session) = session() {
            let state = if playing { "playing" } else { "paused" };
            let _ = js_sys::Reflect::set(&session, &"playbackState".into(), &state.into());
        }
        let end = self.duration.get_untracked();
        if end > 0.0 {
            let o = js_sys::Object::new();
            let rate = self.with(|i| i.audio.playback_rate()).unwrap_or(1.0);
            for (k, v) in [
                ("duration", end),
                ("position", self.position.get_untracked().clamp(0.0, end)),
                ("playbackRate", rate),
            ] {
                let _ = js_sys::Reflect::set(&o, &k.into(), &v.into());
            }
            media_session("setPositionState", &[&o]);
        }
    }
}

async fn fetch_queue(body: &serde_json::Value, player: Player) -> Result<Vec<Track>, String> {
    #[derive(Deserialize)]
    struct Answer {
        items: Vec<Track>,
    }
    let csrf = player.with(|i| i.csrf.clone()).unwrap_or_default();
    let mut body = body.clone();
    if body["library"] == "" {
        body.as_object_mut().map(|b| b.remove("library"));
    }
    api::send::<Answer>("/api/v1/audio/queue", "POST", Some(body), &csrf)
        .await
        .map(|a| a.items)
        .map_err(|e| e.message)
}

/// Whether this browser plays the file as it is. The server knows the same formats
/// (`sound` in `crates/runtime/src/media/http.rs`).
fn plays(track: &Track) -> bool {
    let mime = match (track.container.as_str(), track.audio.as_str()) {
        ("mp3", _) => "audio/mpeg",
        ("mp4" | "mov", "aac") => "audio/mp4; codecs=\"mp4a.40.2\"",
        ("aac", _) => "audio/aac",
        ("flac", _) => "audio/flac",
        ("wav", c) if c.starts_with("pcm_") => "audio/wav",
        ("ogg", "opus") => "audio/ogg; codecs=\"opus\"",
        ("ogg", "vorbis") => "audio/ogg; codecs=\"vorbis\"",
        ("ogg", "flac") => "audio/ogg; codecs=\"flac\"",
        ("webm" | "matroska", "opus") => "audio/webm; codecs=\"opus\"",
        ("webm" | "matroska", "vorbis") => "audio/webm; codecs=\"vorbis\"",
        _ => return false,
    };
    HtmlAudioElement::new().is_ok_and(|a| !a.can_play_type(mime).is_empty())
}

fn mix(tracks: &mut [Track]) {
    for i in (1..tracks.len()).rev() {
        tracks.swap(i, (js_sys::Math::random() * (i + 1) as f64) as usize);
    }
}

async fn pause(ms: i32) {
    let promise = js_sys::Promise::new(&mut |resolve, _| {
        let _ = window().set_timeout_with_callback_and_timeout_and_arguments_0(&resolve, ms);
    });
    let _ = wasm_bindgen_futures::JsFuture::from(promise).await;
}

/// A refused or interrupted `play()` shows in the element's events; its promise says nothing new.
fn quiet(promise: js_sys::Promise) {
    spawn_local(async move {
        let _ = wasm_bindgen_futures::JsFuture::from(promise).await;
    });
}

fn session() -> Option<JsValue> {
    js_sys::Reflect::get(&window().navigator(), &"mediaSession".into())
        .ok()
        .filter(JsValue::is_object)
}

fn media_session(name: &str, args: &[&JsValue]) {
    let Some(session) = session() else { return };
    if let Ok(f) = js_sys::Reflect::get(&session, &name.into())
        && let Some(f) = f.dyn_ref::<js_sys::Function>()
    {
        // Throws for actions a browser does not know.
        let _ = f.apply(
            &session,
            &args.iter().map(|a| (*a).clone()).collect::<js_sys::Array>(),
        );
    }
}

fn set_session(metadata: &JsValue, state: &str) {
    if let Some(session) = session() {
        let _ = js_sys::Reflect::set(&session, &"metadata".into(), metadata);
        let _ = js_sys::Reflect::set(&session, &"playbackState".into(), &state.into());
    }
}
