//! Full-screen player overlay: used on phones when tapping the mini-bar, and expandable on desktop.

use leptos::html;
use leptos::portal::Portal;
use leptos::prelude::*;
use wasm_bindgen::JsCast;

use super::lyrics::LyricsPanel;
use super::queue::QueuePanel;
use super::{
    PlayerCover, SeekRange, SleepMenu, SpeedMenu, VolumeControl, format_codec_badge,
    open_track_album,
};
use crate::icons::Icon;
use crate::player::{Repeat, use_player};
use crate::ui::{active_element, listen, window};

#[component]
pub fn NowPlayingOverlay(initial_tab: &'static str, on_close: Callback<()>) -> impl IntoView {
    let player = use_player();
    let tab = RwSignal::new(initial_tab);
    let root = NodeRef::<html::Div>::new();
    let previous = send_wrapper::SendWrapper::new(active_element());

    on_cleanup(move || {
        if let Some(prev) = previous
            .take()
            .filter(|el| el.is_connected() && el.get_bounding_client_rect().width() > 0.0)
        {
            let _ = prev.focus();
        }
    });

    Effect::new(move |_| {
        if let Some(el) = root.get() {
            let _ = el.focus();
        }
    });

    listen(&window(), "keydown", false, move |ev| {
        let ke: web_sys::KeyboardEvent = ev.unchecked_into();
        if ke.key() == "Escape" && !ke.default_prevented() {
            let in_menu = ke
                .target()
                .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
                .and_then(|el| {
                    el.closest("[role=menu],[role=listbox],dialog")
                        .ok()
                        .flatten()
                })
                .is_some();
            if !in_menu {
                ke.prevent_default();
                on_close.try_run(());
            }
        }
    });

    let queue_len = Memo::new(move |_| player.queue.with(Vec::len));

    view! {
        <Portal>
            <div
                node_ref=root
                class="pb-fullscreen"
                role="dialog"
                aria-modal="true"
                aria-label="Now playing"
                tabindex="-1"
            >
                <header class="pb-fs-head">
                    <button
                        type="button"
                        class="pb-icon-btn"
                        aria-label="Close now playing"
                        on:click=move |_| { on_close.try_run(()); }
                    >
                        <Icon name="back"/>
                    </button>
                    <h2>"Now playing"</h2>
                    <div class="pb-fs-head-end">
                        {move || player.current.get().map(|track| {
                            let badge = format_codec_badge(&track.container, &track.audio);
                            (!badge.is_empty()).then(|| view! {
                                <span class="pb-format-pill">{badge}</span>
                            })
                        })}
                        <button
                            type="button"
                            class="pb-icon-btn"
                            aria-label="Close player"
                            on:click=move |_| { on_close.try_run(()); }
                        >
                            <Icon name="close"/>
                        </button>
                    </div>
                </header>

                <div class="pb-fs-body">
                    <div class="pb-fs-stage">
                        {move || player.current.get().map(|track| {
                            let spoken = track.spoken();
                            let title_id = track.title_id.clone();
                            let file_id = track.id.clone();
                            let art = track.art.clone();
                            let seed = format!("{}{}", track.album, track.title);
                            let sub = match (track.artist.is_empty(), track.album.is_empty()) {
                                (false, false) => format!("{} \u{00b7} {}", track.artist, track.album),
                                (false, true) => track.artist.clone(),
                                (true, false) => track.album.clone(),
                                (true, true) => String::new(),
                            };
                            view! {
                                <div class="pb-fs-art">
                                    <PlayerCover art=art seed=seed alt=track.title.clone() />
                                </div>
                                <div class="pb-fs-meta">
                                    <button
                                        type="button"
                                        class="pb-fs-title-btn"
                                        on:click=move |_| {
                                            on_close.try_run(());
                                            open_track_album(&title_id, &file_id);
                                        }
                                    >
                                        <h1>{track.title.clone()}</h1>
                                        {(!sub.is_empty()).then(|| view! { <p>{sub}</p> })}
                                    </button>
                                </div>

                                {move || (!player.error.get().is_empty()).then(|| view! {
                                    <div class="pb-fs-error" role="alert">
                                        <span>{player.error.get()}</span>
                                        <button
                                            type="button"
                                            class="secondary-button"
                                            on:click=move |_| player.play()
                                        >"Try again"</button>
                                    </div>
                                })}

                                {move || (player.loading.get() && player.error.get().is_empty()).then(|| view! {
                                    <p class="pb-fs-loading" role="status">"Loading audio\u{2026}"</p>
                                })}

                                <div class="pb-fs-scrub">
                                    <SeekRange show_times=true />
                                </div>

                                <div class="pb-fs-transport">
                                    {if spoken {
                                        view! {
                                            <button
                                                type="button"
                                                class="pb-icon-btn pb-skip-sec"
                                                aria-label="Back 15 seconds"
                                                on:click=move |_| player.seek_by(-15.0)
                                            >
                                                <Icon name="rewind15"/>
                                                <span class="pb-skip-label">"15"</span>
                                            </button>
                                        }.into_any()
                                    } else {
                                        view! {
                                            <button
                                                type="button"
                                                class=move || if player.shuffle.get() { "pb-icon-btn is-active" } else { "pb-icon-btn" }
                                                aria-label="Shuffle"
                                                aria-pressed=move || player.shuffle.get().to_string()
                                                on:click=move |_| player.set_shuffle(!player.shuffle.get_untracked())
                                            >
                                                <Icon name="shuffle"/>
                                            </button>
                                        }.into_any()
                                    }}

                                    <button
                                        type="button"
                                        class="pb-icon-btn"
                                        aria-label="Previous"
                                        on:click=move |_| player.previous()
                                    >
                                        <Icon name="skipPrev"/>
                                    </button>

                                    <button
                                        type="button"
                                        class="pb-play-btn is-large"
                                        aria-label=move || if player.playing.get() { "Pause" } else { "Play" }
                                        on:click=move |_| player.toggle()
                                    >
                                        <Icon name=Signal::derive(move || if player.playing.get() { "pause" } else { "play" })/>
                                    </button>

                                    <button
                                        type="button"
                                        class="pb-icon-btn"
                                        aria-label="Next"
                                        disabled={move || !player.has_next()}
                                        on:click=move |_| player.next()
                                    >
                                        <Icon name="skipNext"/>
                                    </button>

                                    {if spoken {
                                        view! {
                                            <button
                                                type="button"
                                                class="pb-icon-btn pb-skip-sec"
                                                aria-label="Forward 30 seconds"
                                                on:click=move |_| player.seek_by(30.0)
                                            >
                                                <Icon name="forward30"/>
                                                <span class="pb-skip-label">"30"</span>
                                            </button>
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
                                                aria-pressed=move || (player.repeat.get() != Repeat::Off).to_string()
                                                on:click=move |_| player.cycle_repeat()
                                            >
                                                <Icon name=Signal::derive(move || if player.repeat.get() == Repeat::One { "repeatOne" } else { "repeat" })/>
                                            </button>
                                        }.into_any()
                                    }}
                                </div>

                                <div class="pb-fs-extras">
                                    {spoken.then(|| view! { <SpeedMenu/> })}
                                    <SleepMenu/>
                                    <div class="pb-fs-volume">
                                        <VolumeControl/>
                                    </div>
                                </div>
                            }
                        })}
                    </div>

                    <div class="pb-fs-side">
                        <div class="pb-panel-tabs" role="tablist" aria-label="Queue and lyrics">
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
                        <div class="pb-fs-side-scroll">
                            {move || if tab.get() == "queue" {
                                view! { <QueuePanel/> }.into_any()
                            } else {
                                view! { <LyricsPanel/> }.into_any()
                            }}
                        </div>
                    </div>
                </div>
            </div>
        </Portal>
    }
}
