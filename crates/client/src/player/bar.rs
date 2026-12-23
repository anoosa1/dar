//! The playback bar below every app, shown while the queue holds something.

#[path = "lyrics.rs"]
mod lyrics;
#[path = "now_playing.rs"]
mod now_playing;
#[path = "queue.rs"]
mod queue;

use leptos::html;
use leptos::portal::Portal;
use leptos::prelude::*;
use wasm_bindgen::JsCast;

use self::lyrics::LyricsPanel;
use self::now_playing::NowPlayingOverlay;
use self::queue::QueuePanel;
use super::{Repeat, Sleep, use_player};
use crate::icons::Icon;
use crate::navigation::navigate;
use crate::ui::{ActionMenu, MenuAction, active_element, document, listen, window};

pub fn format_time(seconds: f64) -> String {
    if !seconds.is_finite() || seconds < 0.0 {
        return "0:00".into();
    }
    let s = seconds.floor() as u64;
    let h = s / 3600;
    let m = (s % 3600) / 60;
    let r = s % 60;
    if h > 0 {
        format!("{h}:{m:02}:{r:02}")
    } else {
        format!("{m}:{r:02}")
    }
}

pub fn format_codec_badge(container: &str, audio: &str) -> String {
    let raw = if !audio.is_empty() { audio } else { container };
    match raw.to_lowercase().as_str() {
        "flac" => "FLAC".into(),
        "mp3" => "MP3".into(),
        "aac" => "AAC".into(),
        "opus" => "Opus".into(),
        "vorbis" => "Vorbis".into(),
        "alac" => "ALAC".into(),
        c if c.starts_with("pcm_") || c == "wav" => "WAV".into(),
        other if !other.is_empty() => other.to_uppercase(),
        _ => String::new(),
    }
}

pub fn art_small(art: &str) -> String {
    if art.is_empty() {
        String::new()
    } else if art.contains('?') {
        format!("{art}&size=small")
    } else {
        format!("{art}?size=small")
    }
}

pub fn cover_tone_class(seed: &str) -> &'static str {
    let mut hash: u32 = 2166136261;
    for b in seed.bytes() {
        hash ^= u32::from(b);
        hash = hash.wrapping_mul(16777619);
    }
    match hash % 6 {
        0 => "pb-tone-0",
        1 => "pb-tone-1",
        2 => "pb-tone-2",
        3 => "pb-tone-3",
        4 => "pb-tone-4",
        _ => "pb-tone-5",
    }
}

pub fn open_track_album(title_id: &str, file_id: &str) {
    if !title_id.is_empty() {
        navigate(&format!("/audio?title={title_id}"));
    } else if !file_id.is_empty() {
        navigate(&format!("/audio?track={file_id}"));
    } else {
        navigate("/audio");
    }
}

#[component]
pub fn PlayerCover(
    #[prop(into)] art: String,
    #[prop(into)] seed: String,
    #[prop(into)] alt: String,
) -> impl IntoView {
    let failed = RwSignal::new(art.is_empty());
    let tone = cover_tone_class(&seed);
    let art_sv = StoredValue::new(art);
    let alt_sv = StoredValue::new(alt);
    view! {
        <span class=format!("pb-cover {tone}")>
            {move || if !failed.get() {
                view! {
                    <img
                        src=art_sv.get_value()
                        alt=alt_sv.get_value()
                        loading="lazy"
                        on:error=move |_| failed.set(true)
                    />
                }.into_any()
            } else {
                view! {
                    <span class="pb-cover-fallback" aria-hidden="true">
                        <Icon name="disc"/>
                    </span>
                }.into_any()
            }}
        </span>
    }
}

#[component]
pub fn SeekRange(#[prop(optional)] show_times: bool) -> impl IntoView {
    let player = use_player();
    let dragging: RwSignal<Option<f64>> = RwSignal::new(None);
    let input_ref = NodeRef::<html::Input>::new();

    let display_pos = Memo::new(move |_| dragging.get().unwrap_or_else(|| player.position.get()));
    let duration = Memo::new(move |_| {
        let d = player.duration.get();
        if d.is_finite() && d > 0.0 { d } else { 0.0 }
    });
    let pct = Memo::new(move |_| {
        let d = duration.get();
        if d > 0.0 {
            (display_pos.get() / d * 100.0).clamp(0.0, 100.0)
        } else {
            0.0
        }
    });

    Effect::new(move |_| {
        let p = pct.get();
        if let Some(el) = input_ref.get() {
            let html_el: &web_sys::HtmlElement = el.as_ref();
            let _ = html_el
                .style()
                .set_property("--range-pct", &format!("{p:.2}%"));
        }
    });

    view! {
        <div class="pb-seek-wrap">
            {show_times.then(|| view! {
                <span class="pb-time num">{move || format_time(display_pos.get())}</span>
            })}
            <input
                node_ref=input_ref
                type="range"
                class="pb-range"
                aria-label="Seek"
                min="0"
                max=move || format!("{:.2}", duration.get().max(1.0))
                step="0.5"
                disabled={move || duration.get() <= 0.0}
                prop:value=move || format!("{:.2}", display_pos.get())
                aria-valuetext=move || format!("{} of {}", format_time(display_pos.get()), format_time(duration.get()))
                on:input=move |ev| {
                    if let Ok(v) = event_target_value(&ev).parse::<f64>() {
                        dragging.set(Some(v));
                        player.seek(v);
                    }
                }
                on:change=move |ev| {
                    if let Ok(v) = event_target_value(&ev).parse::<f64>() {
                        player.seek(v);
                    }
                    dragging.set(None);
                }
            />
            {show_times.then(|| view! {
                <span class="pb-time num">{move || format_time(duration.get())}</span>
            })}
        </div>
    }
}

#[component]
pub fn VolumeControl() -> impl IntoView {
    let player = use_player();
    let vol_ref = NodeRef::<html::Input>::new();
    let level = Memo::new(move |_| {
        if player.muted.get() {
            0.0
        } else {
            player.volume.get()
        }
    });

    Effect::new(move |_| {
        let p = (level.get() * 100.0).clamp(0.0, 100.0);
        if let Some(el) = vol_ref.get() {
            let html_el: &web_sys::HtmlElement = el.as_ref();
            let _ = html_el
                .style()
                .set_property("--range-pct", &format!("{p:.1}%"));
        }
    });

    view! {
        <div class="pb-volume">
            <button
                type="button"
                class="pb-icon-btn"
                aria-label=move || if player.muted.get() || player.volume.get() <= 0.0 { "Unmute" } else { "Mute" }
                aria-pressed=move || player.muted.get().to_string()
                on:click=move |_| player.toggle_mute()
            >
                <Icon name=Signal::derive(move || if player.muted.get() || player.volume.get() <= 0.0 { "speakerOff" } else { "speaker" }) class="pb-ic-sm"/>
            </button>
            <input
                node_ref=vol_ref
                type="range"
                class="pb-range pb-vol-range"
                aria-label="Volume"
                min="0"
                max="1"
                step="0.02"
                prop:value=move || format!("{:.2}", level.get())
                aria-valuetext=move || format!("{}%", (level.get() * 100.0).round() as u32)
                on:input=move |ev| {
                    if let Ok(v) = event_target_value(&ev).parse::<f64>() {
                        player.set_volume(v);
                    }
                }
            />
        </div>
    }
}

#[component]
pub fn SleepMenu() -> impl IntoView {
    let player = use_player();
    let label = Signal::derive(move || match player.sleep.get() {
        None => "Sleep timer".to_owned(),
        Some(Sleep::TrackEnd) => "Sleep timer: end of track".to_owned(),
        Some(Sleep::At(when)) => {
            let mins = ((when - js_sys::Date::now()) / 60_000.0).ceil().max(1.0) as u32;
            format!("Sleep timer: {mins}m")
        }
    });
    let actions = Callback::new(move |()| {
        let cur = player.sleep.get_untracked();
        let set_mins = move |mins: f64| {
            player.set_sleep(Some(Sleep::At(js_sys::Date::now() + mins * 60_000.0)));
        };
        vec![
            MenuAction::plain("Off")
                .current(cur.is_none())
                .run(move || player.set_sleep(None)),
            MenuAction::plain("15 minutes").run(move || set_mins(15.0)),
            MenuAction::plain("30 minutes").run(move || set_mins(30.0)),
            MenuAction::plain("45 minutes").run(move || set_mins(45.0)),
            MenuAction::plain("60 minutes").run(move || set_mins(60.0)),
            MenuAction::plain("End of track")
                .current(cur == Some(Sleep::TrackEnd))
                .run(move || player.set_sleep(Some(Sleep::TrackEnd))),
        ]
    });
    let short_badge = move || match player.sleep.get() {
        None => None,
        Some(Sleep::TrackEnd) => Some("End".to_owned()),
        Some(Sleep::At(when)) => {
            let mins = ((when - js_sys::Date::now()) / 60_000.0).ceil().max(1.0) as u32;
            Some(format!("{mins}m"))
        }
    };
    view! {
        <ActionMenu label=label actions=actions class="pb-sleep-menu">
            <span class=move || if player.sleep.get().is_some() { "pb-menu-chip is-active" } else { "pb-menu-chip" }>
                <Icon name="moon" class="pb-ic-sm"/>
                {move || short_badge().map(|b| view! { <span class="pb-chip-label num">{b}</span> })}
            </span>
        </ActionMenu>
    }
}

#[component]
pub fn SpeedMenu() -> impl IntoView {
    let player = use_player();
    let label = Signal::derive(move || format!("Playback speed {:.2}x", player.rate.get()));
    let actions = Callback::new(move |()| {
        let cur = player.rate.get_untracked();
        [0.75_f64, 1.0, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0]
            .into_iter()
            .map(|r| {
                let text = if (r - r.round()).abs() < 0.01 {
                    format!("{}x", r as u32)
                } else {
                    format!("{r}x")
                };
                MenuAction::plain(text)
                    .current((cur - r).abs() < 0.01)
                    .run(move || player.set_rate(r))
            })
            .collect()
    });
    view! {
        <ActionMenu label=label actions=actions class="pb-speed-menu">
            <span class="pb-speed-pill num">
                {move || {
                    let r = player.rate.get();
                    if (r - r.round()).abs() < 0.01 {
                        format!("{}x", r as u32)
                    } else {
                        format!("{r}x")
                    }
                }}
            </span>
        </ActionMenu>
    }
}

/// Desktop side panel for Queue and Lyrics anchored above the playback bar.
#[component]
fn SidePanel(
    tab: RwSignal<&'static str>,
    on_close: Callback<()>,
    on_expand: Callback<()>,
) -> impl IntoView {
    let player = use_player();
    let panel = NodeRef::<html::Aside>::new();
    let previous = send_wrapper::SendWrapper::new(active_element());
    let queue_len = Memo::new(move |_| player.queue.with(Vec::len));

    on_cleanup(move || {
        if let Some(prev) = previous
            .take()
            .filter(|el| el.is_connected() && el.get_bounding_client_rect().width() > 0.0)
        {
            let _ = prev.focus();
        }
    });

    Effect::new(move |_| {
        if let Some(el) = panel.get() {
            let _ = el.focus();
        }
    });

    listen(&window(), "keydown", false, move |ev| {
        let ke: web_sys::KeyboardEvent = ev.unchecked_into();
        if ke.key() == "Escape" && !ke.default_prevented() {
            let in_modal = ke
                .target()
                .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
                .and_then(|el| {
                    el.closest("dialog,[role=menu],[role=listbox]")
                        .ok()
                        .flatten()
                })
                .is_some();
            if !in_modal {
                ke.prevent_default();
                on_close.try_run(());
            }
        }
    });

    view! {
        <Portal>
            <aside
                node_ref=panel
                class="pb-side-panel"
                role="dialog"
                aria-modal="false"
                aria-label="Queue and lyrics"
                tabindex="-1"
            >
                <div class="pb-panel-head">
                    <div class="pb-panel-tabs" role="tablist" aria-label="Player panel">
                        <button
                            type="button"
                            role="tab"
                            class=move || if tab.get() == "queue" { "pb-tab is-active" } else { "pb-tab" }
                            aria-selected=move || (tab.get() == "queue").to_string()
                            on:click=move |_| tab.set("queue")
                        >
                            {move || format!("Queue ({})", queue_len.get())}
                        </button>
                        <button
                            type="button"
                            role="tab"
                            class=move || if tab.get() == "lyrics" { "pb-tab is-active" } else { "pb-tab" }
                            aria-selected=move || (tab.get() == "lyrics").to_string()
                            on:click=move |_| tab.set("lyrics")
                        >
                            "Lyrics"
                        </button>
                    </div>
                    <div class="pb-panel-head-end">
                        <button
                            type="button"
                            class="pb-icon-btn"
                            aria-label="Expand now playing"
                            title="Expand now playing"
                            on:click=move |_| { on_expand.try_run(()); }
                        >
                            <Icon name="expand" class="pb-ic-sm"/>
                        </button>
                        <button
                            type="button"
                            class="pb-icon-btn"
                            aria-label="Close panel"
                            on:click=move |_| { on_close.try_run(()); }
                        >
                            <Icon name="close" class="pb-ic-sm"/>
                        </button>
                    </div>
                </div>
                <div class="pb-panel-body">
                    {move || if tab.get() == "queue" {
                        view! { <QueuePanel/> }.into_any()
                    } else {
                        view! { <LyricsPanel/> }.into_any()
                    }}
                </div>
            </aside>
        </Portal>
    }
}

#[component]
pub fn PlaybackBar() -> impl IntoView {
    let player = use_player();
    let panel_open = RwSignal::new(false);
    let panel_tab = RwSignal::new("queue");
    let fullscreen = RwSignal::new(false);
    let fs_tab = RwSignal::new("queue");

    let shown = Memo::new(move |_| {
        player.current.with(Option::is_some)
            || player.loading.get()
            || !player.error.with(String::is_empty)
    });

    Effect::new(move |_| {
        let active = shown.get();
        if let Some(body) = document().body() {
            let _ = body
                .class_list()
                .toggle_with_force("has-playback-bar", active);
        }
        if !active {
            panel_open.set(false);
            fullscreen.set(false);
        }
    });
    on_cleanup(|| {
        if let Some(body) = document().body() {
            let _ = body.class_list().remove_1("has-playback-bar");
        }
    });

    let toggle_panel = move |which: &'static str| {
        if panel_open.get_untracked() && panel_tab.get_untracked() == which {
            panel_open.set(false);
        } else {
            panel_tab.set(which);
            panel_open.set(true);
        }
    };

    let queue_len = Memo::new(move |_| player.queue.with(Vec::len));
    let phone_progress = Memo::new(move |_| {
        let d = player.duration.get();
        if d > 0.0 {
            (player.position.get() / d).clamp(0.0, 1.0)
        } else {
            0.0
        }
    });

    view! {
        <Show when=move || shown.get()>
            <div class="pb-wrap">
                <section class="playback-bar" aria-label="Playback">
                    <progress
                        class="pb-phone-progress"
                        value=move || phone_progress.get()
                        max="1"
                        aria-hidden="true"
                    />

                    {move || {
                        let Some(track) = player.current.get() else {
                            let err = player.error.get();
                            return view! {
                                <div class="pb-fallback-bar">
                                    {if !err.is_empty() {
                                        view! {
                                            <span class="pb-err-text" role="alert">{err}</span>
                                            <button
                                                type="button"
                                                class="pb-text-btn"
                                                on:click=move |_| player.error.set(String::new())
                                            >"Dismiss"</button>
                                        }.into_any()
                                    } else {
                                        view! {
                                            <span class="pb-loading-text" role="status">"Loading audio\u{2026}"</span>
                                        }.into_any()
                                    }}
                                </div>
                            }.into_any();
                        };
                        let spoken = track.spoken();
                        let title_id = track.title_id.clone();
                        let file_id = track.id.clone();
                        let title_desktop = track.title.clone();
                        let artist_desktop = track.artist.clone();
                        let album_desktop = track.album.clone();
                        let art_thumb = art_small(&track.art);
                        let seed = format!("{}{}", track.album, track.title);
                        let art_phone = art_thumb.clone();
                        let seed_phone = seed.clone();
                        let title_phone = track.title.clone();
                        let sub_phone = if !track.artist.is_empty() {
                            track.artist.clone()
                        } else {
                            track.album.clone()
                        };
                        let sub_desktop = if !artist_desktop.is_empty() {
                            artist_desktop
                        } else {
                            album_desktop
                        };
                        let badge = format_codec_badge(&track.container, &track.audio);

                        view! {
                            <div class="pb-desktop">
                                <div class="pb-now">
                                    <button
                                        type="button"
                                        class="pb-now-btn"
                                        aria-label=format!("Open {}", title_desktop)
                                        on:click=move |_| open_track_album(&title_id, &file_id)
                                    >
                                        <span class="pb-art">
                                            <PlayerCover art=art_thumb seed=seed alt="" />
                                        </span>
                                        <span class="pb-meta">
                                            <strong>{title_desktop.clone()}</strong>
                                            {(!sub_desktop.is_empty()).then(|| view! { <small>{sub_desktop}</small> })}
                                        </span>
                                    </button>
                                    {(!badge.is_empty()).then(|| view! {
                                        <span class="pb-format-pill pb-hide-narrow">{badge}</span>
                                    })}
                                </div>

                                <div class="pb-center">
                                    <div class="pb-controls">
                                        {if spoken {
                                            view! {
                                                <button
                                                    type="button"
                                                    class="pb-icon-btn pb-skip-sec"
                                                    aria-label="Back 15 seconds"
                                                    title="Back 15 seconds"
                                                    on:click=move |_| player.seek_by(-15.0)
                                                >
                                                    <Icon name="rewind15" class="pb-ic-sm"/>
                                                    <span class="pb-skip-label">"15"</span>
                                                </button>
                                            }.into_any()
                                        } else {
                                            view! {
                                                <button
                                                    type="button"
                                                    class=move || if player.shuffle.get() { "pb-icon-btn is-active" } else { "pb-icon-btn" }
                                                    aria-label="Shuffle"
                                                    title="Shuffle"
                                                    aria-pressed=move || player.shuffle.get().to_string()
                                                    on:click=move |_| player.set_shuffle(!player.shuffle.get_untracked())
                                                >
                                                    <Icon name="shuffle" class="pb-ic-sm"/>
                                                </button>
                                            }.into_any()
                                        }}

                                        <button
                                            type="button"
                                            class="pb-icon-btn"
                                            aria-label="Previous"
                                            title="Previous"
                                            on:click=move |_| player.previous()
                                        >
                                            <Icon name="skipPrev" class="pb-ic-sm"/>
                                        </button>

                                        <button
                                            type="button"
                                            class="pb-play-btn"
                                            aria-label=move || if player.playing.get() { "Pause" } else { "Play" }
                                            on:click=move |_| player.toggle()
                                        >
                                            {move || if player.loading.get() && !player.playing.get() {
                                                view! { <span class="pb-spinner" aria-hidden="true"></span> }.into_any()
                                            } else {
                                                view! {
                                                    <Icon name=Signal::derive(move || if player.playing.get() { "pause" } else { "play" }) class="pb-ic-sm"/>
                                                }.into_any()
                                            }}
                                        </button>

                                        <button
                                            type="button"
                                            class="pb-icon-btn"
                                            aria-label="Next"
                                            title="Next"
                                            disabled={move || !player.has_next()}
                                            on:click=move |_| player.next()
                                        >
                                            <Icon name="skipNext" class="pb-ic-sm"/>
                                        </button>

                                        {if spoken {
                                            view! {
                                                <button
                                                    type="button"
                                                    class="pb-icon-btn pb-skip-sec"
                                                    aria-label="Forward 30 seconds"
                                                    title="Forward 30 seconds"
                                                    on:click=move |_| player.seek_by(30.0)
                                                >
                                                    <Icon name="forward30" class="pb-ic-sm"/>
                                                    <span class="pb-skip-label">"30"</span>
                                                </button>
                                                <SpeedMenu/>
                                            }.into_any()
                                        } else {
                                            view! {
                                                <button
                                                    type="button"
                                                    class=move || if player.repeat.get() != Repeat::Off { "pb-icon-btn is-active" } else { "pb-icon-btn" }
                                                    aria-label=move || match player.repeat.get() {
                                                        Repeat::Off => "Repeat off",
                                                        Repeat::All => "Repeat queue",
                                                        Repeat::One => "Repeat track",
                                                    }
                                                    title=move || match player.repeat.get() {
                                                        Repeat::Off => "Repeat off",
                                                        Repeat::All => "Repeat queue",
                                                        Repeat::One => "Repeat track",
                                                    }
                                                    aria-pressed=move || (player.repeat.get() != Repeat::Off).to_string()
                                                    on:click=move |_| player.cycle_repeat()
                                                >
                                                    <Icon name=Signal::derive(move || if player.repeat.get() == Repeat::One { "repeatOne" } else { "repeat" }) class="pb-ic-sm"/>
                                                </button>
                                            }.into_any()
                                        }}
                                    </div>

                                    <SeekRange show_times=true />
                                </div>

                                <div class="pb-end">
                                    {move || {
                                        let err = player.error.get();
                                        if !err.is_empty() {
                                            view! {
                                                <span class="pb-err-chip" role="alert">
                                                    <Icon name="alert" class="pb-ic-xs"/>
                                                    <span class="pb-err-msg">{err}</span>
                                                    <button
                                                        type="button"
                                                        class="pb-retry-btn"
                                                        on:click=move |_| player.play()
                                                    >"Try again"</button>
                                                </span>
                                            }.into_any()
                                        } else if player.loading.get() {
                                            view! {
                                                <span class="pb-status-chip" role="status">"Loading\u{2026}"</span>
                                            }.into_any()
                                        } else {
                                            ().into_any()
                                        }
                                    }}

                                    <SleepMenu/>

                                    <button
                                        type="button"
                                        class=move || if panel_open.get() && panel_tab.get() == "lyrics" { "pb-icon-btn is-active" } else { "pb-icon-btn" }
                                        aria-label="Lyrics"
                                        title="Lyrics"
                                        aria-pressed=move || (panel_open.get() && panel_tab.get() == "lyrics").to_string()
                                        on:click=move |_| toggle_panel("lyrics")
                                    >
                                        <Icon name="lyrics" class="pb-ic-sm"/>
                                    </button>

                                    <button
                                        type="button"
                                        class=move || if panel_open.get() && panel_tab.get() == "queue" { "pb-icon-btn is-active" } else { "pb-icon-btn" }
                                        aria-label=move || format!("Queue ({})", queue_len.get())
                                        title="Queue"
                                        aria-pressed=move || (panel_open.get() && panel_tab.get() == "queue").to_string()
                                        on:click=move |_| toggle_panel("queue")
                                    >
                                        <Icon name="queue" class="pb-ic-sm"/>
                                    </button>

                                    <div class="pb-vol-desktop">
                                        <VolumeControl/>
                                    </div>
                                </div>
                            </div>

                            <div class="pb-phone">
                                <button
                                    type="button"
                                    class="pb-phone-open"
                                    aria-label=format!("Open now playing for {}", title_phone)
                                    on:click=move |_| {
                                        fs_tab.set("queue");
                                        fullscreen.set(true);
                                    }
                                >
                                    <span class="pb-art">
                                        <PlayerCover art=art_phone seed=seed_phone alt="" />
                                    </span>
                                    <span class="pb-meta">
                                        <strong>{title_phone.clone()}</strong>
                                        <small>
                                            {move || {
                                                let err = player.error.get();
                                                if !err.is_empty() {
                                                    err
                                                } else if player.loading.get() {
                                                    "Loading\u{2026}".to_owned()
                                                } else {
                                                    sub_phone.clone()
                                                }
                                            }}
                                        </small>
                                    </span>
                                </button>
                                <div class="pb-phone-btns">
                                    {move || (!player.error.get().is_empty()).then(|| view! {
                                        <button
                                            type="button"
                                            class="pb-retry-btn"
                                            on:click=move |_| player.play()
                                        >"Try again"</button>
                                    })}
                                    <button
                                        type="button"
                                        class="pb-play-btn is-phone"
                                        aria-label=move || if player.playing.get() { "Pause" } else { "Play" }
                                        on:click=move |_| player.toggle()
                                    >
                                        <Icon name=Signal::derive(move || if player.playing.get() { "pause" } else { "play" }) class="pb-ic-sm"/>
                                    </button>
                                    <button
                                        type="button"
                                        class="pb-icon-btn is-phone"
                                        aria-label="Next"
                                        disabled={move || !player.has_next()}
                                        on:click=move |_| player.next()
                                    >
                                        <Icon name="skipNext" class="pb-ic-sm"/>
                                    </button>
                                </div>
                            </div>
                        }.into_any()
                    }}
                </section>
            </div>

            <Show when=move || panel_open.get() && !fullscreen.get()>
                <SidePanel
                    tab=panel_tab
                    on_close=Callback::new(move |_| panel_open.set(false))
                    on_expand=Callback::new(move |_| {
                        fs_tab.set(panel_tab.get_untracked());
                        panel_open.set(false);
                        fullscreen.set(true);
                    })
                />
            </Show>

            <Show when=move || fullscreen.get()>
                <NowPlayingOverlay
                    initial_tab=fs_tab.get_untracked()
                    on_close=Callback::new(move |_| fullscreen.set(false))
                />
            </Show>
        </Show>
    }
}
