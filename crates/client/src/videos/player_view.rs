//! Full-screen cinema video player overlay: Media Source / direct playback via `VideoSource`,
//! custom controls with auto-hide, chapters, sprite scrub previews, WebVTT + burned-in subtitles,
//! audio/quality/speed menus, intro skip, next-episode countdown & "Still watching?", keyboard and
//! touch controls, and progress saving.

use std::cell::RefCell;
use std::rc::Rc;

use leptos::html;
use leptos::portal::Portal;
use leptos::prelude::*;
use leptos::task::spawn_local;
use serde_json::{Map, Value, json};
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::JsFuture;

use super::model::{API, PreviewIndex, VideoItem, VideoItemDetail, episode_code, format_duration};
use super::poster::VideoStill;
use crate::api::{self, BrowserSession};
use crate::icons::Icon;
use crate::player::{self, Marker, Plan, VideoSource, use_player};
use crate::shared::context;
use crate::ui::{active_element, call_method, document, listen, use_body_class, window};

#[derive(Clone, Debug, PartialEq)]
struct VttCue {
    start: f64,
    end: f64,
    text: String,
}

fn parse_vtt_time(raw: &str) -> Option<f64> {
    let clean = raw.trim().replace(',', ".");
    let parts: Vec<&str> = clean.split(':').collect();
    match parts.as_slice() {
        [m, s] => Some(m.parse::<f64>().ok()? * 60.0 + s.parse::<f64>().ok()?),
        [h, m, s] => Some(
            h.parse::<f64>().ok()? * 3600.0
                + m.parse::<f64>().ok()? * 60.0
                + s.parse::<f64>().ok()?,
        ),
        _ => None,
    }
}

fn strip_vtt_tags(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_tag = false;
    for ch in input.chars() {
        match ch {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&nbsp;", " ")
        .trim()
        .to_owned()
}

fn parse_vtt(input: &str) -> Vec<VttCue> {
    let normalized = input
        .trim_start_matches('\u{feff}')
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let mut cues = Vec::new();
    let lines: Vec<&str> = normalized.split('\n').collect();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i].trim();
        if let Some((left, right)) = line.split_once("-->") {
            let start = parse_vtt_time(left);
            let end_token = right.split_whitespace().next().unwrap_or("");
            let end = parse_vtt_time(end_token);
            i += 1;
            let mut body = Vec::new();
            while i < lines.len() && !lines[i].trim().is_empty() {
                let cleaned = strip_vtt_tags(lines[i]);
                if !cleaned.is_empty() {
                    body.push(cleaned);
                }
                i += 1;
            }
            if let (Some(s), Some(e)) = (start, end)
                && !body.is_empty()
            {
                cues.push(VttCue {
                    start: s,
                    end: e,
                    text: body.join("\n"),
                });
            }
        } else {
            i += 1;
        }
    }
    cues
}

async fn fetch_vtt(url: &str) -> Option<Vec<VttCue>> {
    for _ in 0..30 {
        let Ok(resp) = api::fetch(url, api::Req::default()).await else {
            return None;
        };
        if resp.status() == 202 {
            crate::sleep(1500).await;
            continue;
        }
        if !resp.ok() {
            return None;
        }
        let text = resp.text().ok()?;
        let text = JsFuture::from(text).await.ok()?.as_string()?;
        return Some(parse_vtt(&text));
    }
    None
}

async fn fetch_previews(url: &str) -> Option<PreviewIndex> {
    for _ in 0..40 {
        let Ok(resp) = api::fetch(url, api::Req::default()).await else {
            return None;
        };
        if resp.status() == 202 {
            crate::sleep(2000).await;
            continue;
        }
        if !resp.ok() {
            return None;
        }
        let text = resp.text().ok()?;
        let text = JsFuture::from(text).await.ok()?.as_string()?;
        return serde_json::from_str(&text).ok();
    }
    None
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PlayerMenu {
    Quality,
    Audio,
    Subtitles,
    Speed,
}

#[derive(Clone, Debug, PartialEq)]
enum PlayerErrorKind {
    Unsupported,
    Busy,
    AccessLost,
    Network,
}

#[derive(Clone, Debug, PartialEq)]
struct PlayerError {
    kind: PlayerErrorKind,
    message: String,
}

fn classify_error(status: u16, message: String) -> PlayerError {
    if status == 415 {
        PlayerError {
            kind: PlayerErrorKind::Unsupported,
            message: if message.is_empty() {
                "This video format cannot be played in this browser.".into()
            } else {
                message
            },
        }
    } else if status == 503 || message.to_lowercase().contains("converting as many") {
        PlayerError {
            kind: PlayerErrorKind::Busy,
            message: "The server is converting as much as it may.".into(),
        }
    } else if status == 403 || status == 404 {
        PlayerError {
            kind: PlayerErrorKind::AccessLost,
            message: "This video is no longer available or access was revoked.".into(),
        }
    } else {
        PlayerError {
            kind: PlayerErrorKind::Network,
            message: if message.is_empty() {
                "Playback could not start. Check your connection and try again.".into()
            } else {
                message
            },
        }
    }
}

fn audio_track_label(t: &player::video::AudioTrack) -> String {
    let mut parts = Vec::new();
    if !t.label.is_empty() {
        parts.push(t.label.clone());
    } else if !t.language.is_empty() {
        parts.push(t.language.to_uppercase());
    } else {
        parts.push(format!("Track {}", t.index + 1));
    }
    if !t.codec.is_empty() {
        parts.push(t.codec.to_uppercase());
    }
    if t.channels >= 5.5 {
        parts.push("5.1".into());
    } else if t.channels >= 2.0 {
        parts.push("2.0".into());
    }
    parts.join(" \u{00b7} ")
}

fn pick_initial_subtitle(plan: &Plan, pref: &str) -> Option<String> {
    match pref {
        "off" => None,
        "always" => plan
            .subtitles
            .iter()
            .find(|s| s.default && s.url.is_some())
            .or_else(|| plan.subtitles.iter().find(|s| s.url.is_some()))
            .map(|s| s.id.clone()),
        _ => plan
            .subtitles
            .iter()
            .find(|s| s.forced && s.url.is_some())
            .map(|s| s.id.clone()),
    }
}

#[component]
pub fn VideoPlayerOverlay(
    initial_item_id: String,
    initial_start_over: bool,
    session: BrowserSession,
    on_item_changed: Callback<String>,
    on_close: Callback<()>,
) -> impl IntoView {
    use_body_class(&["has-video-player"]);

    // Pause audio playback immediately when video opens.
    use_player().pause();

    let shared = context();
    let csrf_sv = StoredValue::new(session.csrf_token);

    // Focus restoration on close.
    let previous_focus = send_wrapper::SendWrapper::new(active_element());
    let root_ref = NodeRef::<html::Div>::new();
    let video_ref = NodeRef::<html::Video>::new();
    let controls_ref = NodeRef::<html::Div>::new();
    let scrub_ref = NodeRef::<html::Div>::new();
    let preview_ref = NodeRef::<html::Div>::new();
    let preview_img_ref = NodeRef::<html::Div>::new();
    let vol_ref = NodeRef::<html::Input>::new();

    // Owned VideoSource (dropped cleanly on close or switch).
    let source_holder: StoredValue<Rc<RefCell<Option<VideoSource>>>, LocalStorage> =
        StoredValue::new_local(Rc::new(RefCell::new(None)));

    let item_id = RwSignal::new(initial_item_id);
    let start_over = RwSignal::new(initial_start_over);
    let item_detail: RwSignal<Option<VideoItemDetail>> = RwSignal::new(None);
    let plan: RwSignal<Option<Plan>> = RwSignal::new(None);
    let loading = RwSignal::new(true);
    let buffering = RwSignal::new(false);
    let error: RwSignal<Option<PlayerError>> = RwSignal::new(None);

    let playing = RwSignal::new(false);
    let current_time = RwSignal::new(0.0f64);
    let duration = RwSignal::new(0.0f64);
    let buffered_end = RwSignal::new(0.0f64);
    let volume = RwSignal::new(1.0f64);
    let muted = RwSignal::new(false);
    let speed = RwSignal::new(1.0f64);
    let fullscreen = RwSignal::new(false);

    let selected_quality = RwSignal::new(String::new());
    let selected_audio: RwSignal<Option<u32>> = RwSignal::new(None);
    let selected_subtitle: RwSignal<Option<String>> = RwSignal::new(None);
    let vtt_cues: RwSignal<Vec<VttCue>> = RwSignal::new(Vec::new());
    let vtt_loading = RwSignal::new(false);
    let sub_seq = RwSignal::new(0u32);

    let previews: RwSignal<Option<PreviewIndex>> = RwSignal::new(None);
    let hover_time: RwSignal<Option<f64>> = RwSignal::new(None);
    let hover_pct = RwSignal::new(0.0f64);
    let scrubbing = RwSignal::new(false);

    let markers: RwSignal<Vec<Marker>> = RwSignal::new(Vec::new());
    let skipped_intro = RwSignal::new(false);
    let next_dismissed = RwSignal::new(false);
    let next_countdown: RwSignal<Option<u32>> = RwSignal::new(None);
    let still_watching = RwSignal::new(false);
    let auto_streak = RwSignal::new(0u32);

    let open_menu: RwSignal<Option<PlayerMenu>> = RwSignal::new(None);
    let controls_visible = RwSignal::new(true);
    let activity_seq = RwSignal::new(0u32);
    let focus_in_controls = RwSignal::new(false);
    let status_flash = RwSignal::new(String::new());
    let flash_seq = RwSignal::new(0u32);

    // The file whose picture is in the element. Progress is reported for it alone, never for the
    // one being loaded: a dropped source pauses at 0.
    let live = RwSignal::new(String::new());
    let resume_at: RwSignal<Option<f64>> = RwSignal::new(None);
    let started_at = RwSignal::new(player::progress::now());
    let last_saved_at = RwSignal::new(0.0f64);
    let load_seq = RwSignal::new(0u32);
    let reload_trigger = RwSignal::new(0u32);

    // Touch double-tap tracking.
    let last_tap_time = RwSignal::new(0.0f64);
    let last_tap_zone = RwSignal::new(0i32); // -1 left, 0 center, 1 right

    // Read preferences reactively.
    let pref_quality = Memo::new(move |_| {
        shared.preferences.value.with(|p| {
            p.as_ref()
                .and_then(|p| p.rest.get("videosQuality"))
                .and_then(Value::as_str)
                .unwrap_or("original")
                .to_owned()
        })
    });
    let pref_subtitles = Memo::new(move |_| {
        shared.preferences.value.with(|p| {
            p.as_ref()
                .and_then(|p| p.rest.get("videosSubtitles"))
                .and_then(Value::as_str)
                .unwrap_or("forced")
                .to_owned()
        })
    });
    let pref_subtitle_size = Memo::new(move |_| {
        shared.preferences.value.with(|p| {
            p.as_ref()
                .and_then(|p| p.rest.get("videosSubtitleSize"))
                .and_then(Value::as_str)
                .unwrap_or("md")
                .to_owned()
        })
    });
    let pref_autoplay = Memo::new(move |_| {
        shared.preferences.value.with(|p| {
            p.as_ref()
                .and_then(|p| p.rest.get("videosAutoplay"))
                .and_then(Value::as_bool)
                .unwrap_or(true)
        })
    });
    let pref_intros = Memo::new(move |_| {
        shared.preferences.value.with(|p| {
            p.as_ref()
                .and_then(|p| p.rest.get("videosIntros"))
                .and_then(Value::as_str)
                .unwrap_or("button")
                .to_owned()
        })
    });

    let flash = move |msg: String| {
        let seq = flash_seq.get_untracked() + 1;
        flash_seq.set(seq);
        status_flash.set(msg);
        spawn_local(async move {
            crate::sleep(1800).await;
            if flash_seq.try_get_untracked() == Some(seq) {
                let _ = status_flash.try_set(String::new());
            }
        });
    };

    let save_progress = move |force_pos: Option<f64>| {
        let id = live.try_get_untracked().unwrap_or_default();
        if id.is_empty() {
            return;
        }
        let dur = duration.try_get_untracked().unwrap_or(0.0);
        if dur <= 0.0 {
            return;
        }
        let pos = force_pos.unwrap_or_else(|| {
            video_ref
                .get_untracked()
                .map(|v| v.current_time())
                .unwrap_or_else(|| current_time.try_get_untracked().unwrap_or(0.0))
        });
        let started = started_at
            .try_get_untracked()
            .unwrap_or_else(player::progress::now);
        let csrf = csrf_sv.get_value();
        player::progress::save("videos", &id, pos, dur, started, &csrf);
        let _ = last_saved_at.try_set(js_sys::Date::now());
    };

    let bump_controls = move || {
        controls_visible.set(true);
        let seq = activity_seq.get_untracked() + 1;
        activity_seq.set(seq);
        spawn_local(async move {
            crate::sleep(3000).await;
            if activity_seq.try_get_untracked() != Some(seq) {
                return;
            }
            let is_playing = playing.try_get_untracked().unwrap_or(false);
            let menu_open = open_menu
                .try_with_untracked(Option::is_some)
                .unwrap_or(false);
            let focused = focus_in_controls.try_get_untracked().unwrap_or(false);
            let has_err = error.try_with_untracked(Option::is_some).unwrap_or(false);
            let has_next = next_countdown
                .try_with_untracked(Option::is_some)
                .unwrap_or(false)
                || still_watching.try_get_untracked().unwrap_or(false);
            if is_playing && !menu_open && !focused && !has_err && !has_next {
                let _ = controls_visible.try_set(false);
            }
        });
    };

    let reset_manual_input = move || {
        auto_streak.set(0);
        still_watching.set(false);
        bump_controls();
    };

    // Focus player root on mount.
    Effect::new(move |_| {
        if let Some(el) = root_ref.get() {
            let _ = el.focus();
        }
    });

    // Save progress and clean up VideoSource + focus on unmount.
    on_cleanup(move || {
        save_progress(None);
        if let Some(holder) = source_holder.try_get_value() {
            holder.borrow_mut().take();
        }
        if document().fullscreen_element().is_some() {
            document().exit_fullscreen();
        }
        if let Some(prev) = previous_focus
            .take()
            .filter(|p| p.is_connected() && p.get_bounding_client_rect().width() > 0.0)
        {
            let _ = prev.focus();
        }
    });

    // Save progress on pagehide.
    listen(&window(), "pagehide", false, move |_| {
        save_progress(None);
    });

    // Track fullscreen state changes.
    listen(&document(), "fullscreenchange", false, move |_| {
        let _ = fullscreen.try_set(document().fullscreen_element().is_some());
    });

    // Helper to load a text subtitle VTT track.
    let load_text_subtitle = move |url: String| {
        let seq = sub_seq.get_untracked() + 1;
        sub_seq.set(seq);
        vtt_loading.set(true);
        vtt_cues.set(Vec::new());
        spawn_local(async move {
            let cues = fetch_vtt(&url).await.unwrap_or_default();
            if sub_seq.try_get_untracked() == Some(seq) {
                let _ = vtt_cues.try_set(cues);
                let _ = vtt_loading.try_set(false);
            }
        });
    };

    // Helper to attach a `Plan` to `<video>`, keeping or stopping the previous playback.
    let attach_plan =
        move |new_plan: Plan, start: f64, keep_old_playback: bool, auto_play: bool| {
            let Some(video_el) = video_ref.get_untracked() else {
                return;
            };
            let video: &web_sys::HtmlVideoElement = video_el.as_ref();
            live.set(String::new());
            // Drop previous source BEFORE attaching the new one.
            if let Some(holder) = source_holder.try_get_value()
                && let Some(mut old) = holder.borrow_mut().take()
            {
                if keep_old_playback {
                    old.keep_playback();
                }
                drop(old);
            }
            let csrf = csrf_sv.get_value();
            let on_src_err = Callback::new(move |msg: String| {
                let err_obj = classify_error(0, msg);
                let _ = error.try_set(Some(err_obj));
                let _ = loading.try_set(false);
                let _ = buffering.try_set(false);
                let _ = controls_visible.try_set(true);
            });
            let src = VideoSource::attach(video, &new_plan, start, &csrf, on_src_err);
            if let Some(holder) = source_holder.try_get_value() {
                *holder.borrow_mut() = Some(src);
            }
            let spd = speed.get_untracked();
            if (spd - 1.0).abs() > 0.01 {
                video.set_playback_rate(spd);
            }
            video.set_volume(volume.get_untracked());
            video.set_muted(muted.get_untracked());
            if auto_play {
                if let Ok(promise) = video.play() {
                    spawn_local(async move {
                        let _ = JsFuture::from(promise).await;
                    });
                }
            }
        };

    // Main load effect: runs when `item_id` or `reload_trigger` changes.
    Effect::new(move |_| {
        let id = item_id.get();
        let _ = reload_trigger.get();
        let restart = start_over.get_untracked();
        if id.is_empty() {
            return;
        }
        let seq = load_seq.get_untracked() + 1;
        load_seq.set(seq);

        loading.set(true);
        buffering.set(false);
        error.set(None);
        plan.set(None);
        markers.set(Vec::new());
        skipped_intro.set(false);
        next_dismissed.set(false);
        next_countdown.set(None);
        previews.set(None);
        vtt_cues.set(Vec::new());
        selected_subtitle.set(None);
        current_time.set(0.0);
        buffered_end.set(0.0);
        started_at.set(player::progress::now());
        last_saved_at.set(js_sys::Date::now());
        controls_visible.set(true);

        // Stop any previous source before switching items.
        live.set(String::new());
        let again = resume_at.get_untracked();
        resume_at.set(None);
        if let Some(holder) = source_holder.try_get_value() {
            holder.borrow_mut().take();
        }

        let qual_pref = pref_quality.get_untracked();
        let sub_pref = pref_subtitles.get_untracked();
        let csrf = csrf_sv.get_value();

        spawn_local(async move {
            let detail_res = api::get::<VideoItemDetail>(&format!("{API}/items/{id}")).await;
            if load_seq.try_get_untracked() != Some(seq) {
                return;
            }
            let detail = match detail_res {
                Ok(d) => {
                    let _ = item_detail.try_set(Some(d.clone()));
                    d
                }
                Err(e) => {
                    let _ = error.try_set(Some(classify_error(e.status, e.message)));
                    let _ = loading.try_set(false);
                    return;
                }
            };

            let resume_pos = if let Some(at) = again {
                at
            } else if restart {
                0.0
            } else {
                detail
                    .item
                    .state
                    .as_ref()
                    .filter(|s| s.resumable(detail.item.duration))
                    .map(|s| s.position)
                    .unwrap_or(0.0)
            };

            let mut play_body = Map::new();
            play_body.insert("browser".into(), player::browser());
            if !qual_pref.is_empty() && qual_pref != "original" {
                play_body.insert("quality".into(), json!(qual_pref));
            }
            let play_res = api::send::<Plan>(
                &format!("{API}/items/{id}/play"),
                "POST",
                Some(Value::Object(play_body)),
                &csrf,
            )
            .await;
            if load_seq.try_get_untracked() != Some(seq) {
                return;
            }
            match play_res {
                Ok(p) => {
                    let _ = duration.try_set(p.duration.max(detail.item.duration));
                    let _ = selected_quality.try_set(if qual_pref.is_empty() {
                        "original".into()
                    } else {
                        qual_pref.clone()
                    });
                    let _ = selected_audio.try_set(p.audio_index);

                    let init_sub = pick_initial_subtitle(&p, &sub_pref);
                    if let Some(sub_id) = &init_sub
                        && let Some(sub) = p.subtitles.iter().find(|s| &s.id == sub_id)
                        && let Some(url) = &sub.url
                    {
                        let _ = selected_subtitle.try_set(Some(sub_id.clone()));
                        load_text_subtitle(url.clone());
                    }

                    let preview_url = p.previews.clone();
                    let _ = plan.try_set(Some(p.clone()));
                    let _ = current_time.try_set(resume_pos);
                    attach_plan(p, resume_pos, false, true);
                    let _ = loading.try_set(false);

                    // Fetch scrub preview metadata in background.
                    if !preview_url.is_empty() {
                        spawn_local(async move {
                            if let Some(idx) = fetch_previews(&preview_url).await
                                && load_seq.try_get_untracked() == Some(seq)
                                && idx.sheets > 0
                            {
                                let _ = previews.try_set(Some(idx));
                            }
                        });
                    }

                    // Fetch intro/credits markers in background once playback starts.
                    let id_markers = id.clone();
                    spawn_local(async move {
                        let found = player::markers(&id_markers).await;
                        if load_seq.try_get_untracked() == Some(seq) && !found.is_empty() {
                            let _ = markers.try_set(found);
                        }
                    });
                }
                Err(e) => {
                    let _ = error.try_set(Some(classify_error(e.status, e.message)));
                    let _ = loading.try_set(false);
                }
            }
        });
    });

    // Switch stream variant (quality, audio, or burned-in subtitle) preserving playback & time.
    let switch_variant =
        move |next_quality: String, next_audio: Option<u32>, burn_sub: Option<String>| {
            let Some(cur_plan) = plan.get_untracked() else {
                return;
            };
            let id = item_id.get_untracked();
            let pos = video_ref
                .get_untracked()
                .map(|v| v.current_time())
                .unwrap_or_else(|| current_time.get_untracked());
            let was_playing = playing.get_untracked();
            save_progress(None);
            if let Some(v) = video_ref.get_untracked() {
                let _ = v.pause();
            }
            let playback = cur_plan.playback.clone();
            let csrf = csrf_sv.get_value();
            let seq = load_seq.get_untracked();

            buffering.set(true);
            error.set(None);
            open_menu.set(None);

            let mut body = Map::new();
            body.insert("browser".into(), player::browser());
            body.insert("playback".into(), json!(playback));
            if !next_quality.is_empty() && next_quality != "original" {
                body.insert("quality".into(), json!(next_quality));
            }
            if let Some(a) = next_audio {
                body.insert("audio".into(), json!(a));
            }
            if let Some(sub_id) = &burn_sub {
                body.insert("subtitle".into(), json!(sub_id));
                body.insert("burn".into(), json!(true));
            }

            spawn_local(async move {
                match api::send::<Plan>(
                    &format!("{API}/items/{id}/play"),
                    "POST",
                    Some(Value::Object(body)),
                    &csrf,
                )
                .await
                {
                    Ok(new_plan) => {
                        if load_seq.try_get_untracked() != Some(seq) {
                            return;
                        }
                        let _ = selected_quality.try_set(next_quality);
                        let _ = selected_audio.try_set(new_plan.audio_index);
                        let _ = plan.try_set(Some(new_plan.clone()));
                        attach_plan(new_plan, pos, true, was_playing);
                        let _ = buffering.try_set(false);
                    }
                    Err(e) => {
                        if load_seq.try_get_untracked() == Some(seq) {
                            let _ = error.try_set(Some(classify_error(e.status, e.message)));
                            let _ = buffering.try_set(false);
                        }
                    }
                }
            });
        };

    let choose_subtitle = move |sub_id: Option<String>| {
        open_menu.set(None);
        let cur_plan = plan.get_untracked();
        let was_burned = cur_plan.as_ref().and_then(|p| p.burned.clone()).is_some();
        match sub_id {
            None => {
                selected_subtitle.set(None);
                vtt_cues.set(Vec::new());
                sub_seq.update(|n| *n += 1);
                if was_burned {
                    switch_variant(
                        selected_quality.get_untracked(),
                        selected_audio.get_untracked(),
                        None,
                    );
                }
            }
            Some(id) => {
                let Some(sub) = cur_plan
                    .as_ref()
                    .and_then(|p| p.subtitles.iter().find(|s| s.id == id))
                    .cloned()
                else {
                    return;
                };
                selected_subtitle.set(Some(id.clone()));
                if let Some(url) = sub.url {
                    if was_burned {
                        switch_variant(
                            selected_quality.get_untracked(),
                            selected_audio.get_untracked(),
                            None,
                        );
                    }
                    load_text_subtitle(url);
                } else {
                    // Image subtitle: burn into video stream.
                    vtt_cues.set(Vec::new());
                    switch_variant(
                        selected_quality.get_untracked(),
                        selected_audio.get_untracked(),
                        Some(id),
                    );
                }
            }
        }
    };

    // Play next episode (manual or automatic).
    let advance_to_next = move |automatic: bool| {
        let next_ep: Option<VideoItem> =
            item_detail.with_untracked(|d| d.as_ref().and_then(|x| x.next.clone()));
        let Some(next) = next_ep else {
            return;
        };
        save_progress(None);
        live.set(String::new());
        if automatic {
            auto_streak.update(|n| *n += 1);
        } else {
            auto_streak.set(0);
            still_watching.set(false);
        }
        start_over.set(false);
        item_id.set(next.id.clone());
        on_item_changed.try_run(next.id);
    };

    // Trigger next-episode countdown.
    let countdown_seq = RwSignal::new(0u32);
    let start_next_countdown = move || {
        if next_dismissed.get_untracked() || next_countdown.with_untracked(Option::is_some) {
            return;
        }
        let has_next = item_detail.with_untracked(|d| d.as_ref().is_some_and(|x| x.next.is_some()));
        if !has_next {
            return;
        }
        if auto_streak.get_untracked() >= 3 {
            still_watching.set(true);
            controls_visible.set(true);
            return;
        }
        controls_visible.set(true);
        if !pref_autoplay.get_untracked() {
            next_countdown.set(Some(0));
            return;
        }
        let seq = countdown_seq.get_untracked() + 1;
        countdown_seq.set(seq);
        next_countdown.set(Some(10));
        spawn_local(async move {
            let mut rem = 10;
            while rem > 0 {
                if countdown_seq.try_get_untracked() != Some(seq)
                    || next_dismissed.try_get_untracked() == Some(true)
                {
                    return;
                }
                let _ = next_countdown.try_set(Some(rem));
                crate::sleep(1000).await;
                // Someone who pauses the credits wants to stay.
                let held = video_ref
                    .try_get_untracked()
                    .flatten()
                    .is_some_and(|v| v.paused() && !v.ended());
                if !held {
                    rem -= 1;
                }
            }
            if countdown_seq.try_get_untracked() == Some(seq)
                && next_dismissed.try_get_untracked() != Some(true)
            {
                let _ = next_countdown.try_set(None);
                advance_to_next(true);
            }
        });
    };

    // In the credits, or the last ten seconds of longer videos.
    let at_end = move |now: f64| {
        let dur = duration.get_untracked();
        (dur >= 30.0 && dur - now <= 10.0)
            || (dur > 0.0 && now >= dur - 0.2)
            || markers.with_untracked(|ms| ms.iter().any(|m| m.kind == "credits" && now >= m.start))
    };

    // Transport helpers.
    let toggle_play = move || {
        let Some(v) = video_ref.get_untracked() else {
            return;
        };
        reset_manual_input();
        if v.paused() {
            if let Ok(p) = v.play() {
                spawn_local(async move {
                    let _ = JsFuture::from(p).await;
                });
            }
        } else {
            let _ = v.pause();
        }
    };

    let seek_to = move |target: f64| {
        let Some(v) = video_ref.get_untracked() else {
            return;
        };
        let dur = duration.get_untracked();
        let clamped = if dur > 0.0 {
            target.clamp(0.0, (dur - 0.1).max(0.0))
        } else {
            target.max(0.0)
        };
        v.set_current_time(clamped);
        current_time.set(clamped);
        reset_manual_input();
    };

    let seek_by = move |delta: f64| {
        let now = video_ref
            .get_untracked()
            .map(|v| v.current_time())
            .unwrap_or_else(|| current_time.get_untracked());
        seek_to(now + delta);
        if delta < 0.0 {
            flash(format!("{}s", delta.round() as i64));
        } else {
            flash(format!("+{}s", delta.round() as i64));
        }
    };

    let toggle_mute = move || {
        let Some(v) = video_ref.get_untracked() else {
            return;
        };
        let next = !v.muted();
        v.set_muted(next);
        muted.set(next);
        reset_manual_input();
    };

    let set_volume = move |vol: f64| {
        let clamped = vol.clamp(0.0, 1.0);
        if let Some(v) = video_ref.get_untracked() {
            v.set_volume(clamped);
            if clamped > 0.0 && v.muted() {
                v.set_muted(false);
                muted.set(false);
            }
        }
        volume.set(clamped);
        reset_manual_input();
    };

    let toggle_fullscreen = move || {
        reset_manual_input();
        if document().fullscreen_element().is_some() {
            document().exit_fullscreen();
        } else if let Some(root) = root_ref.get_untracked() {
            let _ = root.request_fullscreen();
        }
    };

    let toggle_pip = move || {
        reset_manual_input();
        let doc = document();
        let doc_val: &wasm_bindgen::JsValue = doc.as_ref();
        let active_pip = js_sys::Reflect::get(doc_val, &"pictureInPictureElement".into())
            .ok()
            .is_some_and(|v| !v.is_null() && !v.is_undefined());
        if active_pip {
            call_method(doc_val, "exitPictureInPicture");
        } else if let Some(v) = video_ref.get_untracked() {
            let v_val: &wasm_bindgen::JsValue = v.as_ref();
            call_method(v_val, "requestPictureInPicture");
        }
    };

    let cycle_subtitles = move || {
        let Some(p) = plan.get_untracked() else {
            return;
        };
        if p.subtitles.is_empty() {
            flash("No subtitles".into());
            return;
        }
        let cur = selected_subtitle.get_untracked();
        let next = match cur {
            None => p.subtitles.first().map(|s| s.id.clone()),
            Some(ref id) => {
                let idx = p.subtitles.iter().position(|s| &s.id == id);
                idx.and_then(|i| p.subtitles.get(i + 1))
                    .map(|s| s.id.clone())
            }
        };
        let label = next
            .as_ref()
            .and_then(|id| p.subtitles.iter().find(|s| &s.id == id))
            .map(|s| s.label.clone())
            .unwrap_or_else(|| "Subtitles off".into());
        choose_subtitle(next);
        flash(label);
    };

    // Keyboard shortcuts while player is mounted.
    listen(&window(), "keydown", false, move |ev| {
        let ke: web_sys::KeyboardEvent = ev.unchecked_into();
        if ke.ctrl_key() || ke.meta_key() || ke.alt_key() {
            return;
        }
        let in_input = ke
            .target()
            .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
            .and_then(|el| {
                el.closest("input[type=text],input[type=search],textarea")
                    .ok()
                    .flatten()
            })
            .is_some();
        if in_input {
            return;
        }
        let key = ke.key();
        match key.as_str() {
            "Escape" => {
                ke.prevent_default();
                if open_menu.with_untracked(Option::is_some) {
                    open_menu.set(None);
                } else {
                    save_progress(None);
                    on_close.try_run(());
                }
            }
            " " | "k" | "K" => {
                // Allow Space on buttons inside menus/controls to work naturally unless on stage/root.
                let on_button = key == " "
                    && ke
                        .target()
                        .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
                        .and_then(|el| {
                            el.closest("button,[role=menuitem],[role=menuitemradio]")
                                .ok()
                                .flatten()
                        })
                        .is_some();
                if !on_button {
                    ke.prevent_default();
                    toggle_play();
                }
            }
            "ArrowLeft" => {
                ke.prevent_default();
                seek_by(-5.0);
            }
            "ArrowRight" => {
                ke.prevent_default();
                seek_by(5.0);
            }
            "j" | "J" => {
                ke.prevent_default();
                seek_by(-10.0);
            }
            "l" | "L" => {
                ke.prevent_default();
                seek_by(10.0);
            }
            "ArrowUp" => {
                ke.prevent_default();
                set_volume(volume.get_untracked() + 0.1);
            }
            "ArrowDown" => {
                ke.prevent_default();
                set_volume(volume.get_untracked() - 0.1);
            }
            "m" | "M" => {
                ke.prevent_default();
                toggle_mute();
            }
            "f" | "F" => {
                ke.prevent_default();
                toggle_fullscreen();
            }
            "c" | "C" => {
                ke.prevent_default();
                cycle_subtitles();
            }
            "n" | "N" => {
                if item_detail.with_untracked(|d| d.as_ref().is_some_and(|x| x.next.is_some())) {
                    ke.prevent_default();
                    advance_to_next(false);
                }
            }
            d if d.len() == 1 && d.as_bytes()[0].is_ascii_digit() => {
                let digit = (d.as_bytes()[0] - b'0') as f64;
                let dur = duration.get_untracked();
                if dur > 0.0 {
                    ke.prevent_default();
                    seek_to(dur * (digit / 10.0));
                }
            }
            _ => {}
        }
    });

    // Active subtitle text cue(s) at current_time.
    let active_cue_text = Memo::new(move |_| {
        let now = current_time.get();
        vtt_cues.with(|cues| {
            let lines: Vec<&str> = cues
                .iter()
                .filter(|c| now >= c.start && now <= c.end)
                .map(|c| c.text.as_str())
                .collect();
            lines.join("\n")
        })
    });

    // Active intro marker at current_time.
    let active_intro = Memo::new(move |_| {
        let now = current_time.get();
        markers.with(|ms| {
            ms.iter()
                .find(|m| m.kind == "intro" && now >= m.start && now < m.end - 0.5)
                .cloned()
        })
    });

    // Auto-skip intro if preference is `skip`.
    Effect::new(move |_| {
        if let Some(m) = active_intro.get()
            && pref_intros.get() == "skip"
            && !skipped_intro.get_untracked()
        {
            skipped_intro.set(true);
            seek_to(m.end);
            flash("Skipped intro".into());
        }
    });

    // Sync CSS custom properties on scrub bar & volume range (no inline product styles).
    Effect::new(move |_| {
        let dur = duration.get();
        let pos = current_time.get();
        let buf = buffered_end.get();
        let play_pct = if dur > 0.0 {
            (pos / dur * 100.0).clamp(0.0, 100.0)
        } else {
            0.0
        };
        let buf_pct = if dur > 0.0 {
            (buf / dur * 100.0).clamp(0.0, 100.0)
        } else {
            0.0
        };
        if let Some(el) = scrub_ref.get() {
            let html_el: &web_sys::HtmlElement = el.as_ref();
            let style = html_el.style();
            let _ = style.set_property("--vp-play-pct", &format!("{play_pct:.2}%"));
            let _ = style.set_property("--vp-buf-pct", &format!("{buf_pct:.2}%"));
        }
    });

    Effect::new(move |_| {
        let lvl = if muted.get() { 0.0 } else { volume.get() };
        if let Some(el) = vol_ref.get() {
            let html_el: &web_sys::HtmlElement = el.as_ref();
            let _ = html_el.style().set_property(
                "--range-pct",
                &format!("{:.1}%", (lvl * 100.0).clamp(0.0, 100.0)),
            );
        }
    });

    // Sync sprite preview tooltip CSS custom properties.
    Effect::new(move |_| {
        let Some(ht) = hover_time.get() else {
            return;
        };
        let hp = hover_pct.get();
        if let Some(box_el) = preview_ref.get() {
            let html_el: &web_sys::HtmlElement = box_el.as_ref();
            let _ = html_el
                .style()
                .set_property("--vp-preview-x", &format!("{hp:.2}%"));
        }
        if let Some(idx) = previews.get()
            && let Some(p) = plan.get()
            && let Some(img_el) = preview_img_ref.get()
            && idx.step > 0.0
            && idx.columns > 0
            && idx.rows > 0
            && idx.count > 0
        {
            let frame = ((ht / idx.step).floor() as u32).min(idx.count.saturating_sub(1));
            let per_sheet = idx.columns * idx.rows;
            let sheet = (frame / per_sheet).min(idx.sheets.saturating_sub(1));
            let offset = frame % per_sheet;
            let col = offset % idx.columns;
            let row = offset / idx.columns;
            let sheet_url = format!("{}/{sheet}.jpg", p.previews);
            let html_el: &web_sys::HtmlElement = img_el.as_ref();
            let style = html_el.style();
            let _ = style.set_property("--vp-preview-url", &format!("url(\"{sheet_url}\")"));
            let _ = style.set_property("--vp-preview-w", &format!("{}px", idx.width));
            let _ = style.set_property("--vp-preview-h", &format!("{}px", idx.height));
            let _ = style.set_property(
                "--vp-preview-bg-w",
                &format!("{}px", idx.width * idx.columns),
            );
            let _ =
                style.set_property("--vp-preview-bg-h", &format!("{}px", idx.height * idx.rows));
            let _ = style.set_property("--vp-preview-bg-x", &format!("-{}px", col * idx.width));
            let _ = style.set_property("--vp-preview-bg-y", &format!("-{}px", row * idx.height));
        }
    });

    let pip_supported =
        js_sys::Reflect::get(document().as_ref(), &"pictureInPictureEnabled".into())
            .ok()
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
    let fs_supported = js_sys::Reflect::get(document().as_ref(), &"fullscreenEnabled".into())
        .ok()
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let update_hover_from_client_x = move |client_x: f64| {
        let Some(el) = scrub_ref.get_untracked() else {
            return;
        };
        let rect = el.get_bounding_client_rect();
        if rect.width() <= 0.0 {
            return;
        }
        let ratio = ((client_x - rect.left()) / rect.width()).clamp(0.0, 1.0);
        let dur = duration.get_untracked();
        hover_pct.set(ratio * 100.0);
        let target = ratio * dur;
        hover_time.set(Some(target));
    };

    view! {
        <Portal>
            <div
                node_ref=root_ref
                class=move || {
                    if controls_visible.get() {
                        "vp-overlay"
                    } else {
                        "vp-overlay is-idle"
                    }
                }
                data-variant=move || plan.with(|p| p.as_ref().map(|x| x.variant.clone()).unwrap_or_default())
                data-audio-index=move || selected_audio.get().map(|i| i.to_string()).unwrap_or_default()
                role="dialog"
                aria-modal="true"
                aria-label="Video player"
                tabindex="-1"
                on:pointermove=move |_| bump_controls()
            >
                <div
                    class="vp-stage"
                    on:click=move |ev: web_sys::MouseEvent| {
                        // Ignore clicks on buttons/menus/cards inside stage.
                        let on_ctrl = ev
                            .target()
                            .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
                            .and_then(|el| el.closest("button,.vp-menu,.vp-next-card,.vp-error-card,.vp-top-bar").ok().flatten())
                            .is_some();
                        if on_ctrl {
                            return;
                        }
                        if open_menu.with_untracked(Option::is_some) {
                            open_menu.set(None);
                            return;
                        }
                        let is_touch = window()
                            .match_media("(pointer: coarse)")
                            .ok()
                            .flatten()
                            .is_some_and(|m| m.matches());
                        if is_touch {
                            let now = js_sys::Date::now();
                            let w = window().inner_width().ok().and_then(|v| v.as_f64()).unwrap_or(390.0);
                            let x = ev.client_x() as f64;
                            let zone = if x < w / 3.0 {
                                -1
                            } else if x > w * 2.0 / 3.0 {
                                1
                            } else {
                                0
                            };
                            if now - last_tap_time.get_untracked() < 320.0
                                && zone != 0
                                && last_tap_zone.get_untracked() == zone
                            {
                                last_tap_time.set(0.0);
                                seek_by(if zone < 0 { -10.0 } else { 10.0 });
                            } else {
                                last_tap_time.set(now);
                                last_tap_zone.set(zone);
                                if controls_visible.get_untracked() {
                                    controls_visible.set(false);
                                } else {
                                    bump_controls();
                                }
                            }
                        } else {
                            toggle_play();
                        }
                    }
                >
                    <video
                        node_ref=video_ref
                        class="vp-video"
                        playsinline
                        on:play=move |_| {
                            playing.set(true);
                            buffering.set(false);
                            bump_controls();
                        }
                        on:playing=move |_| {
                            playing.set(true);
                            loading.set(false);
                            buffering.set(false);
                            bump_controls();
                        }
                        on:pause=move |_| {
                            playing.set(false);
                            controls_visible.set(true);
                            save_progress(None);
                        }
                        on:waiting=move |_| {
                            buffering.set(true);
                        }
                        on:canplay=move |_| {
                            loading.set(false);
                            buffering.set(false);
                        }
                        on:loadedmetadata=move |_| {
                            live.set(item_id.get_untracked());
                            if let Some(v) = video_ref.get_untracked() {
                                let d = v.duration();
                                if d.is_finite() && d > 0.0 {
                                    duration.set(d);
                                }
                            }
                        }
                        on:timeupdate=move |_| {
                            let Some(v) = video_ref.get_untracked() else {
                                return;
                            };
                            let now = v.current_time();
                            if !scrubbing.get_untracked() {
                                current_time.set(now);
                            }
                            let ranges = v.buffered();
                            let mut max_end = 0.0f64;
                            for i in 0..ranges.length() {
                                if let (Ok(s), Ok(e)) = (ranges.start(i), ranges.end(i))
                                    && s <= now + 0.5
                                    && e > max_end
                                {
                                    max_end = e;
                                }
                            }
                            buffered_end.set(max_end);

                            // Save progress every 10 seconds while playing.
                            if !v.paused() && js_sys::Date::now() - last_saved_at.get_untracked() >= 10_000.0 {
                                save_progress(Some(now));
                            }

                            // Trigger Next episode card at credits marker or last 10s of longer videos.
                            if at_end(now) {
                                start_next_countdown();
                            }
                        }
                        on:seeked=move |_| {
                            save_progress(None);
                            let now = video_ref.get_untracked().map_or(0.0, |v| v.current_time());
                            if next_countdown.with_untracked(Option::is_some) && !at_end(now) {
                                countdown_seq.update(|n| *n += 1);
                                next_countdown.set(None);
                            }
                        }
                        on:ended=move |_| {
                            playing.set(false);
                            controls_visible.set(true);
                            let dur = duration.get_untracked();
                            if dur > 0.0 {
                                save_progress(Some(dur));
                            }
                            start_next_countdown();
                        }
                        on:error=move |_| {
                            if error.with_untracked(Option::is_none)
                                && source_holder.try_get_value().is_some_and(|h| h.borrow().is_some())
                            {
                                let code = video_ref
                                    .get_untracked()
                                    .and_then(|v| v.error())
                                    .map(|e| e.code())
                                    .unwrap_or(0);
                                let err_obj = if code == 4 {
                                    classify_error(415, "This browser cannot decode this video file.".into())
                                } else {
                                    classify_error(0, "Playback stopped due to a video error.".into())
                                };
                                error.set(Some(err_obj));
                                loading.set(false);
                                buffering.set(false);
                                controls_visible.set(true);
                            }
                        }
                    ></video>

                    // Top bar
                    <div class="vp-top-bar">
                        <button
                            type="button"
                            class="vp-btn vp-back-btn"
                            aria-label="Close player"
                            on:click=move |_| {
                                save_progress(None);
                                on_close.try_run(());
                            }
                        >
                            <Icon name="back"/>
                            <span>"Back"</span>
                        </button>
                        <div class="vp-title-wrap">
                            <strong>
                                {move || item_detail.with(|d| {
                                    let Some(d) = d.as_ref() else {
                                        return "Loading\u{2026}".to_owned();
                                    };
                                    d.parent
                                        .as_ref()
                                        .map(|p| p.name.clone())
                                        .filter(|n| !n.is_empty())
                                        .unwrap_or_else(|| d.item.display_title())
                                })}
                            </strong>
                            {move || item_detail.with(|d| {
                                let d = d.as_ref()?;
                                let ep = episode_code(d.item.season, d.item.number, d.item.number_end);
                                let sub = if !ep.is_empty() && !d.item.title.is_empty() {
                                    format!("{ep} \u{00b7} {}", d.item.title)
                                } else if !ep.is_empty() {
                                    ep
                                } else if d.parent.as_ref().is_some_and(|p| p.name != d.item.title) && !d.item.title.is_empty() {
                                    d.item.title.clone()
                                } else {
                                    String::new()
                                };
                                (!sub.is_empty()).then(|| view! { <small>{sub}</small> })
                            })}
                        </div>
                        {move || plan.get().map(|p| {
                            let (mode_cls, mode_label) = match p.mode.as_str() {
                                "remux" => ("vp-stream-line is-remux", "Repackaged"),
                                "transcode" => ("vp-stream-line is-transcode", "Converting"),
                                _ => ("vp-stream-line is-direct", "Direct play"),
                            };
                            view! {
                                <span class=mode_cls aria-label=format!("Playback mode: {mode_label}")>
                                    <span class="vp-stream-dot" aria-hidden="true"></span>
                                    <span>{mode_label}</span>
                                </span>
                            }
                        })}
                    </div>

                    // Loading / buffering indicator
                    {move || ((loading.get() || buffering.get()) && error.with(Option::is_none)).then(|| view! {
                        <div class="vp-center-status" role="status" aria-label="Buffering">
                            <span class="vid-spinner is-large" aria-hidden="true"></span>
                        </div>
                    })}

                    // Flash indicator (seek / subtitle cycle / intro skipped)
                    {move || (!status_flash.get().is_empty()).then(|| view! {
                        <div class="vp-flash" role="status" aria-live="polite">{status_flash.get()}</div>
                    })}

                    // Text subtitle cue overlay
                    {move || {
                        let text = active_cue_text.get();
                        (!text.is_empty()).then(|| {
                            let sz_cls = match pref_subtitle_size.get().as_str() {
                                "sm" => "vp-subtitle-cue is-sm",
                                "lg" => "vp-subtitle-cue is-lg",
                                _ => "vp-subtitle-cue is-md",
                            };
                            view! {
                                <div class=sz_cls aria-live="polite" data-subtitle-cue="">{text}</div>
                            }
                        })
                    }}

                    // Skip intro button
                    {move || {
                        let marker = active_intro.get();
                        (marker.is_some() && error.with(Option::is_none)).then(|| {
                            let end = marker.unwrap().end;
                            view! {
                                <button
                                    type="button"
                                    class="vp-skip-intro"
                                    on:click=move |_| {
                                        skipped_intro.set(true);
                                        seek_to(end);
                                        flash("Skipped intro".into());
                                    }
                                >
                                    <Icon name="skipFwd"/>
                                    <span>"Skip intro"</span>
                                </button>
                            }
                        })
                    }}

                    // Next episode card / Still watching?
                    {move || {
                        if error.with(Option::is_some) || next_dismissed.get() {
                            return None;
                        }
                        let next_ep = item_detail.with(|d| d.as_ref().and_then(|x| x.next.clone()))?;
                        if still_watching.get() {
                            return Some(view! {
                                <div class="vp-next-card" role="region" aria-label="Still watching">
                                    <div class="vp-next-head">
                                        <strong>"Still watching?"</strong>
                                        <button
                                            type="button"
                                            class="vp-mini-close"
                                            aria-label="Close"
                                            on:click=move |_| {
                                                save_progress(None);
                                                on_close.try_run(());
                                            }
                                        ><Icon name="close"/></button>
                                    </div>
                                    <p class="vp-still-copy">
                                        {format!("Up next: {}", next_ep.display_title())}
                                    </p>
                                    <div class="vp-next-acts">
                                        <button
                                            type="button"
                                            class="secondary-button vid-sm-btn vid-on-dark"
                                            on:click=move |_| {
                                                save_progress(None);
                                                on_close.try_run(());
                                            }
                                        >"Close"</button>
                                        <button
                                            type="button"
                                            class="primary-button vid-sm-btn"
                                            on:click=move |_| advance_to_next(false)
                                        >"Continue watching"</button>
                                    </div>
                                </div>
                            }.into_any());
                        }
                        let cd = next_countdown.get()?;
                        let ep_code = episode_code(next_ep.season, next_ep.number, next_ep.number_end);
                        let heading = if ep_code.is_empty() {
                            next_ep.display_title()
                        } else {
                            format!("{ep_code} \u{00b7} {}", next_ep.display_title())
                        };
                        Some(view! {
                            <div class="vp-next-card" role="region" aria-label="Next episode">
                                <div class="vp-next-head">
                                    <span class="num">
                                        {if cd > 0 { format!("Next episode in {cd}s") } else { "Next episode".into() }}
                                    </span>
                                    <button
                                        type="button"
                                        class="vp-mini-close"
                                        aria-label="Cancel next episode"
                                        on:click=move |_| {
                                            next_dismissed.set(true);
                                            next_countdown.set(None);
                                            countdown_seq.update(|n| *n += 1);
                                        }
                                    ><Icon name="close"/></button>
                                </div>
                                <div class="vp-next-row">
                                    <span class="vp-next-thumb">
                                        <VideoStill art=next_ep.art alt="" seed=heading.clone() size="small" />
                                    </span>
                                    <div class="vp-next-meta">
                                        <strong>{heading}</strong>
                                        <small class="num">{format_duration(next_ep.duration)}</small>
                                    </div>
                                </div>
                                <div class="vp-next-acts">
                                    <button
                                        type="button"
                                        class="secondary-button vid-sm-btn vid-on-dark"
                                        on:click=move |_| {
                                            next_dismissed.set(true);
                                            next_countdown.set(None);
                                            countdown_seq.update(|n| *n += 1);
                                        }
                                    >"Cancel"</button>
                                    <button
                                        type="button"
                                        class="primary-button vid-sm-btn"
                                        on:click=move |_| advance_to_next(false)
                                    >
                                        <Icon name="play"/>
                                        <span>"Play next"</span>
                                    </button>
                                </div>
                            </div>
                        }.into_any())
                    }}

                    // Error overlay (415, 503 mediaBusy, 403/404 access lost, network)
                    {move || error.get().map(|err| {
                        let title = match err.kind {
                            PlayerErrorKind::Unsupported => "Unsupported video",
                            PlayerErrorKind::Busy => "Server is busy",
                            PlayerErrorKind::AccessLost => "Video unavailable",
                            PlayerErrorKind::Network => "Playback interrupted",
                        };
                        let show_retry = err.kind != PlayerErrorKind::Unsupported
                            && err.kind != PlayerErrorKind::AccessLost;
                        let show_original = err.kind == PlayerErrorKind::Busy
                            && selected_quality.get_untracked() != "original";
                        view! {
                            <div class="vp-error-overlay" role="alertdialog" aria-label=title>
                                <div class="vp-error-card">
                                    <h3>
                                        <Icon name="alert"/>
                                        <span>{title}</span>
                                    </h3>
                                    <p>{err.message}</p>
                                    <div class="vp-error-acts">
                                        {show_retry.then(|| view! {
                                            <button
                                                type="button"
                                                class="primary-button vid-sm-btn"
                                                on:click=move |_| {
                                                    error.set(None);
                                                    if !live.get_untracked().is_empty() {
                                                        save_progress(None);
                                                        resume_at.set(Some(current_time.get_untracked()));
                                                    }
                                                    reload_trigger.update(|n| *n += 1);
                                                }
                                            >"Try again"</button>
                                        })}
                                        {show_original.then(|| view! {
                                            <button
                                                type="button"
                                                class="secondary-button vid-sm-btn vid-on-dark"
                                                on:click=move |_| {
                                                    error.set(None);
                                                    switch_variant("original".into(), selected_audio.get_untracked(), None);
                                                }
                                            >"Try original quality"</button>
                                        })}
                                        <button
                                            type="button"
                                            class="secondary-button vid-sm-btn vid-on-dark"
                                            on:click=move |_| {
                                                save_progress(None);
                                                on_close.try_run(());
                                            }
                                        >"Close"</button>
                                    </div>
                                </div>
                            </div>
                        }
                    })}

                    // Player menus (Quality, Audio, Subtitles, Speed)
                    {move || {
                        let menu = open_menu.get()?;
                        let p = plan.get()?;
                        Some(match menu {
                            PlayerMenu::Quality => {
                                let cur = selected_quality.get();
                                view! {
                                    <div class="vp-menu" role="menu" aria-label="Quality">
                                        <div class="vp-menu-head">"Quality"</div>
                                        {p.qualities.into_iter().map(|q| {
                                            let qid = q.id.clone();
                                            let is_cur = cur == q.id || (cur.is_empty() && q.id == "original");
                                            let sub_txt = if q.id == "original" {
                                                if q.height > 0.0 {
                                                    format!("{}p source", q.height.round() as u32)
                                                } else {
                                                    "Source file".into()
                                                }
                                            } else if q.bitrate > 0.0 {
                                                format!("{:.1} Mbps", q.bitrate / 1_000_000.0)
                                            } else {
                                                String::new()
                                            };
                                            view! {
                                                <button
                                                    type="button"
                                                    class="vp-menu-item"
                                                    role="menuitemradio"
                                                    aria-checked=is_cur.to_string()
                                                    on:click=move |_| {
                                                        let burned = plan.with_untracked(|p| p.as_ref().and_then(|x| x.burned.clone()));
                                                        switch_variant(qid.clone(), selected_audio.get_untracked(), burned);
                                                    }
                                                >
                                                    <span class="vp-menu-check">{is_cur.then(|| view! { <Icon name="check"/> })}</span>
                                                    <span class="vp-menu-copy">
                                                        <span>{q.label}</span>
                                                        {(!sub_txt.is_empty()).then(|| view! { <small class="num">{sub_txt}</small> })}
                                                    </span>
                                                </button>
                                            }
                                        }).collect_view()}
                                    </div>
                                }.into_any()
                            }
                            PlayerMenu::Audio => {
                                let cur = selected_audio.get();
                                view! {
                                    <div class="vp-menu" role="menu" aria-label="Audio tracks">
                                        <div class="vp-menu-head">"Audio"</div>
                                        {if p.audio.is_empty() {
                                            view! { <div class="vp-menu-empty">"No audio tracks"</div> }.into_any()
                                        } else {
                                            p.audio.into_iter().map(|a| {
                                                let idx = a.index;
                                                let is_cur = cur == Some(idx);
                                                let label = audio_track_label(&a);
                                                view! {
                                                    <button
                                                        type="button"
                                                        class="vp-menu-item"
                                                        role="menuitemradio"
                                                        aria-checked=is_cur.to_string()
                                                        on:click=move |_| {
                                                            let burned = plan.with_untracked(|p| p.as_ref().and_then(|x| x.burned.clone()));
                                                            switch_variant(selected_quality.get_untracked(), Some(idx), burned);
                                                        }
                                                    >
                                                        <span class="vp-menu-check">{is_cur.then(|| view! { <Icon name="check"/> })}</span>
                                                        <span class="vp-menu-copy"><span>{label}</span></span>
                                                    </button>
                                                }
                                            }).collect_view().into_any()
                                        }}
                                    </div>
                                }.into_any()
                            }
                            PlayerMenu::Subtitles => {
                                let cur = selected_subtitle.get();
                                let is_off = cur.is_none();
                                view! {
                                    <div class="vp-menu" role="menu" aria-label="Subtitles">
                                        <div class="vp-menu-head">
                                            <span>"Subtitles"</span>
                                            {vtt_loading.get().then(|| view! { <small>"Loading\u{2026}"</small> })}
                                        </div>
                                        <button
                                            type="button"
                                            class="vp-menu-item"
                                            role="menuitemradio"
                                            aria-checked=is_off.to_string()
                                            on:click=move |_| choose_subtitle(None)
                                        >
                                            <span class="vp-menu-check">{is_off.then(|| view! { <Icon name="check"/> })}</span>
                                            <span class="vp-menu-copy"><span>"Off"</span></span>
                                        </button>
                                        {p.subtitles.into_iter().map(|s| {
                                            let sid = s.id.clone();
                                            let is_cur = cur.as_deref() == Some(s.id.as_str());
                                            let is_image = s.url.is_none();
                                            let mut desc_parts = Vec::new();
                                            if !s.language.is_empty() {
                                                desc_parts.push(s.language.to_uppercase());
                                            }
                                            if s.forced {
                                                desc_parts.push("Forced".into());
                                            }
                                            if s.source == "file" {
                                                desc_parts.push("External".into());
                                            }
                                            let desc = desc_parts.join(" \u{00b7} ");
                                            view! {
                                                <button
                                                    type="button"
                                                    class="vp-menu-item"
                                                    role="menuitemradio"
                                                    aria-checked=is_cur.to_string()
                                                    on:click=move |_| choose_subtitle(Some(sid.clone()))
                                                >
                                                    <span class="vp-menu-check">{is_cur.then(|| view! { <Icon name="check"/> })}</span>
                                                    <span class="vp-menu-copy">
                                                        <span>{s.label}</span>
                                                        {(!desc.is_empty()).then(|| view! { <small>{desc}</small> })}
                                                    </span>
                                                    {is_image.then(|| view! {
                                                        <span class="vp-menu-tag">"Converts"</span>
                                                    })}
                                                </button>
                                            }
                                        }).collect_view()}
                                    </div>
                                }.into_any()
                            }
                            PlayerMenu::Speed => {
                                let cur = speed.get();
                                view! {
                                    <div class="vp-menu" role="menu" aria-label="Playback speed">
                                        <div class="vp-menu-head">"Playback speed"</div>
                                        {[0.5f64, 0.75, 1.0, 1.25, 1.5, 2.0].into_iter().map(|sp| {
                                            let is_cur = (cur - sp).abs() < 0.01;
                                            let label = if (sp - 1.0).abs() < 0.01 {
                                                "1\u{00d7} (Normal)".to_owned()
                                            } else {
                                                format!("{sp}\u{00d7}")
                                            };
                                            view! {
                                                <button
                                                    type="button"
                                                    class="vp-menu-item num"
                                                    role="menuitemradio"
                                                    aria-checked=is_cur.to_string()
                                                    on:click=move |_| {
                                                        speed.set(sp);
                                                        if let Some(v) = video_ref.get_untracked() {
                                                            v.set_playback_rate(sp);
                                                        }
                                                        open_menu.set(None);
                                                    }
                                                >
                                                    <span class="vp-menu-check">{is_cur.then(|| view! { <Icon name="check"/> })}</span>
                                                    <span class="vp-menu-copy"><span>{label}</span></span>
                                                </button>
                                            }
                                        }).collect_view()}
                                    </div>
                                }.into_any()
                            }
                        })
                    }}
                </div>

                // Bottom controls dock
                <div
                    node_ref=controls_ref
                    class="vp-controls"
                    on:focusin=move |_| {
                        focus_in_controls.set(true);
                        controls_visible.set(true);
                    }
                    on:focusout=move |_| {
                        focus_in_controls.set(false);
                        bump_controls();
                    }
                >
                    <div
                        node_ref=scrub_ref
                        class="vp-scrubber"
                        on:pointermove=move |ev: web_sys::PointerEvent| {
                            update_hover_from_client_x(ev.client_x() as f64);
                        }
                        on:pointerleave=move |_| hover_time.set(None)
                    >
                        {move || {
                            let ht = hover_time.get()?;
                            let has_sheet = previews.with(|p| p.as_ref().is_some_and(|i| i.sheets > 0));
                            let chap_title = plan.with(|p| {
                                p.as_ref().and_then(|x| {
                                    x.chapters
                                        .iter()
                                        .find(|c| ht >= c.start && ht < c.end)
                                        .map(|c| c.title.clone())
                                })
                            });
                            Some(view! {
                                <div node_ref=preview_ref class="vp-preview-pop" aria-hidden="true">
                                    {has_sheet.then(|| view! {
                                        <div node_ref=preview_img_ref class="vp-preview-sprite"></div>
                                    })}
                                    <div class="vp-preview-cap num">
                                        {chap_title.filter(|s| !s.is_empty()).map(|ct| view! {
                                            <span class="vp-preview-chap">{ct}</span>
                                        })}
                                        <span>{format_duration(ht)}</span>
                                    </div>
                                </div>
                            })
                        }}

                        <div class="vp-scrub-track">
                            <div class="vp-scrub-buffered"></div>
                            <div class="vp-scrub-filled"></div>
                            {move || {
                                let dur = duration.get();
                                if dur <= 0.0 {
                                    return ().into_any();
                                }
                                let chaps = plan.with(|p| p.as_ref().map(|x| x.chapters.clone()).unwrap_or_default());
                                chaps
                                    .into_iter()
                                    .filter(|c| c.start > 0.5 && c.start < dur)
                                    .map(|c| {
                                        let pct = (c.start / dur * 100.0).clamp(0.0, 100.0);
                                        let tick_ref = NodeRef::<html::Span>::new();
                                        Effect::new(move |_| {
                                            if let Some(el) = tick_ref.get() {
                                                let html_el: &web_sys::HtmlElement = el.as_ref();
                                                let _ = html_el.style().set_property("--vp-mark-pct", &format!("{pct:.2}%"));
                                            }
                                        });
                                        view! {
                                            <span node_ref=tick_ref class="vp-chapter-tick" title=c.title></span>
                                        }
                                    })
                                    .collect_view()
                                    .into_any()
                            }}
                            <span class="vp-scrub-knob" aria-hidden="true"></span>
                        </div>
                        <input
                            type="range"
                            class="vp-scrub-input"
                            aria-label="Seek video"
                            min="0"
                            max=move || format!("{:.2}", duration.get().max(1.0))
                            step="0.5"
                            prop:value=move || format!("{:.2}", current_time.get())
                            aria-valuetext=move || format!("{} of {}", format_duration(current_time.get()), format_duration(duration.get()))
                            on:input=move |ev| {
                                if let Ok(v) = event_target_value(&ev).parse::<f64>() {
                                    scrubbing.set(true);
                                    current_time.set(v);
                                    bump_controls();
                                }
                            }
                            on:change=move |ev| {
                                scrubbing.set(false);
                                if let Ok(v) = event_target_value(&ev).parse::<f64>() {
                                    seek_to(v);
                                }
                            }
                            on:pointerup=move |_| scrubbing.set(false)
                            on:pointercancel=move |_| scrubbing.set(false)
                        />
                    </div>

                    <div class="vp-ctrl-row">
                        <div class="vp-ctrl-start">
                            <button
                                type="button"
                                class="vp-btn is-primary"
                                aria-label=move || if playing.get() { "Pause" } else { "Play" }
                                on:click=move |_| toggle_play()
                            >
                                <Icon name=Signal::derive(move || if playing.get() { "pause" } else { "play" })/>
                            </button>
                            <button
                                type="button"
                                class="vp-btn"
                                aria-label="Back 10 seconds"
                                on:click=move |_| seek_by(-10.0)
                            >
                                <Icon name="skipBack"/>
                            </button>
                            <button
                                type="button"
                                class="vp-btn"
                                aria-label="Forward 10 seconds"
                                on:click=move |_| seek_by(10.0)
                            >
                                <Icon name="skipFwd"/>
                            </button>
                            <div class="vp-volume">
                                <button
                                    type="button"
                                    class="vp-btn"
                                    aria-label={move || if muted.get() || volume.get() <= 0.0 { "Unmute" } else { "Mute" }}
                                    aria-pressed=move || muted.get().to_string()
                                    on:click=move |_| toggle_mute()
                                >
                                    <Icon name={Signal::derive(move || if muted.get() || volume.get() <= 0.0 { "speakerOff" } else { "speaker" })}/>
                                </button>
                                <input
                                    node_ref=vol_ref
                                    type="range"
                                    class="vp-vol-range"
                                    aria-label="Volume"
                                    min="0"
                                    max="1"
                                    step="0.05"
                                    prop:value=move || format!("{:.2}", if muted.get() { 0.0 } else { volume.get() })
                                    on:input=move |ev| {
                                        if let Ok(v) = event_target_value(&ev).parse::<f64>() {
                                            set_volume(v);
                                        }
                                    }
                                />
                            </div>
                            <span class="vp-time num">
                                {move || format!("{} / {}", format_duration(current_time.get()), format_duration(duration.get()))}
                            </span>
                        </div>

                        <div class="vp-ctrl-end">
                            <Show when=move || { plan.with(|p| p.as_ref().is_some_and(|x| !x.audio.is_empty())) }>
                                <button
                                    type="button"
                                    class="vp-btn"
                                    aria-label="Audio tracks"
                                    aria-haspopup="menu"
                                    aria-expanded=move || (open_menu.get() == Some(PlayerMenu::Audio)).to_string()
                                    on:click=move |_| {
                                        reset_manual_input();
                                        open_menu.update(|m| *m = if *m == Some(PlayerMenu::Audio) { None } else { Some(PlayerMenu::Audio) });
                                    }
                                >
                                    <Icon name="music"/>
                                    <span class="vp-btn-label">"Audio"</span>
                                </button>
                            </Show>

                            <Show when=move || { plan.with(|p| p.as_ref().is_some_and(|x| !x.subtitles.is_empty())) }>
                                <button
                                    type="button"
                                    class=move || if selected_subtitle.with(Option::is_some) { "vp-btn is-active" } else { "vp-btn" }
                                    aria-label="Subtitles"
                                    aria-haspopup="menu"
                                    aria-expanded=move || (open_menu.get() == Some(PlayerMenu::Subtitles)).to_string()
                                    on:click=move |_| {
                                        reset_manual_input();
                                        open_menu.update(|m| *m = if *m == Some(PlayerMenu::Subtitles) { None } else { Some(PlayerMenu::Subtitles) });
                                    }
                                >
                                    <Icon name="subtitles"/>
                                    <span class="vp-btn-label">"Subtitles"</span>
                                </button>
                            </Show>

                            <Show when=move || { plan.with(|p| p.as_ref().is_some_and(|x| !x.qualities.is_empty())) }>
                                <button
                                    type="button"
                                    class="vp-btn"
                                    aria-label="Quality"
                                    aria-haspopup="menu"
                                    aria-expanded=move || (open_menu.get() == Some(PlayerMenu::Quality)).to_string()
                                    on:click=move |_| {
                                        reset_manual_input();
                                        open_menu.update(|m| *m = if *m == Some(PlayerMenu::Quality) { None } else { Some(PlayerMenu::Quality) });
                                    }
                                >
                                    <Icon name="sliders"/>
                                    <span class="vp-btn-label">
                                        {move || {
                                            let q = selected_quality.get();
                                            if q.is_empty() || q == "original" { "Original".into() } else { format!("{q}p") }
                                        }}
                                    </span>
                                </button>
                            </Show>

                            <button
                                type="button"
                                class="vp-btn num"
                                aria-label="Playback speed"
                                aria-haspopup="menu"
                                aria-expanded=move || (open_menu.get() == Some(PlayerMenu::Speed)).to_string()
                                on:click=move |_| {
                                    reset_manual_input();
                                    open_menu.update(|m| *m = if *m == Some(PlayerMenu::Speed) { None } else { Some(PlayerMenu::Speed) });
                                }
                            >
                                <span>{move || format!("{}\u{00d7}", speed.get())}</span>
                            </button>

                            {pip_supported.then(|| view! {
                                <button
                                    type="button"
                                    class="vp-btn vp-hide-phone"
                                    aria-label="Picture in picture"
                                    on:click=move |_| toggle_pip()
                                >
                                    <Icon name="pip"/>
                                </button>
                            })}

                            {fs_supported.then(|| view! {
                                <button
                                    type="button"
                                    class="vp-btn"
                                    aria-label=move || if fullscreen.get() { "Exit full screen" } else { "Full screen" }
                                    on:click=move |_| toggle_fullscreen()
                                >
                                    <Icon name=Signal::derive(move || if fullscreen.get() { "shrink" } else { "expand" })/>
                                </button>
                            })}
                        </div>
                    </div>
                </div>
            </div>
        </Portal>
    }
}
