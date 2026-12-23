//! Lyrics panel: synced lyrics highlight and scroll with playback, and clicking a line seeks.

use leptos::html;
use leptos::prelude::*;
use leptos::task::spawn_local;
use serde::Deserialize;
use wasm_bindgen::JsCast;

use super::format_time;
use crate::api;
use crate::player::use_player;
use crate::ui::window;

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct LyricLine {
    #[serde(default)]
    pub time: Option<f64>,
    #[serde(default)]
    pub text: String,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct LyricsResponse {
    #[serde(default)]
    pub synced: bool,
    #[serde(default)]
    pub lines: Vec<LyricLine>,
}

fn prefers_reduced_motion() -> bool {
    window()
        .match_media("(prefers-reduced-motion: reduce)")
        .ok()
        .flatten()
        .is_some_and(|m| m.matches())
}

#[component]
pub fn LyricsPanel() -> impl IntoView {
    let player = use_player();
    let track_id = Memo::new(move |_| player.current.with(|c| c.as_ref().map(|t| t.id.clone())));
    let lyrics: RwSignal<Option<LyricsResponse>> = RwSignal::new(None);
    let loading = RwSignal::new(false);
    let error = RwSignal::new(String::new());
    let reload = RwSignal::new(0u32);
    let req_seq = RwSignal::new(0u32);
    let list_ref = NodeRef::<html::Div>::new();

    Effect::new(move |_| {
        let _ = reload.get();
        let Some(id) = track_id.get() else {
            lyrics.set(None);
            loading.set(false);
            error.set(String::new());
            return;
        };
        let seq = req_seq.get_untracked() + 1;
        req_seq.set(seq);
        loading.set(true);
        error.set(String::new());
        spawn_local(async move {
            let url = format!("/api/v1/audio/items/{id}/lyrics");
            match api::get::<LyricsResponse>(&url).await {
                Ok(data) => {
                    if req_seq.try_get_untracked() == Some(seq) {
                        let _ = lyrics.try_set(Some(data));
                        let _ = loading.try_set(false);
                    }
                }
                Err(e) => {
                    if req_seq.try_get_untracked() == Some(seq) {
                        let _ = error.try_set(e.message);
                        let _ = loading.try_set(false);
                    }
                }
            }
        });
    });

    let active_idx = Memo::new(move |_| -> Option<usize> {
        let pos = player.position.get();
        lyrics.with(|opt| {
            let lyr = opt.as_ref()?;
            if !lyr.synced || lyr.lines.is_empty() {
                return None;
            }
            let mut found = None;
            for (idx, line) in lyr.lines.iter().enumerate() {
                if let Some(t) = line.time
                    && t <= pos + 0.25
                {
                    found = Some(idx);
                }
            }
            found
        })
    });

    Effect::new(move |_| {
        let Some(idx) = active_idx.get() else {
            return;
        };
        let Some(container) = list_ref.get() else {
            return;
        };
        if let Ok(Some(el)) = container.query_selector(&format!("[data-lyric-idx=\"{idx}\"]"))
            && let Ok(el) = el.dyn_into::<web_sys::HtmlElement>()
        {
            let opts = web_sys::ScrollIntoViewOptions::new();
            opts.set_block(web_sys::ScrollLogicalPosition::Center);
            opts.set_behavior(if prefers_reduced_motion() {
                web_sys::ScrollBehavior::Auto
            } else {
                web_sys::ScrollBehavior::Smooth
            });
            el.scroll_into_view_with_scroll_into_view_options(&opts);
        }
    });

    view! {
        <div class="pb-lyrics-panel" node_ref=list_ref>
            {move || {
                if loading.get() {
                    return view! {
                        <p class="pb-panel-empty" role="status">"Loading lyrics\u{2026}"</p>
                    }.into_any();
                }
                let err = error.get();
                if !err.is_empty() {
                    return view! {
                        <div class="pb-panel-error" role="alert">
                            <p>{err}</p>
                            <button
                                type="button"
                                class="secondary-button"
                                on:click=move |_| reload.update(|n| *n += 1)
                            >"Try again"</button>
                        </div>
                    }.into_any();
                }
                let Some(data) = lyrics.get() else {
                    return view! {
                        <p class="pb-panel-empty">"Nothing is playing."</p>
                    }.into_any();
                };
                if data.lines.is_empty() {
                    return view! {
                        <div class="pb-panel-empty">
                            <p>"No lyrics for this track."</p>
                            <small>"Add embedded lyrics or a matching .lrc file beside the audio file in Files."</small>
                        </div>
                    }.into_any();
                }
                if data.synced {
                    view! {
                        <div class="pb-lyrics-list" role="region" aria-label="Synced lyrics">
                            <p class="pb-lyrics-note">"Synced lyrics. Click a line to seek."</p>
                            {data.lines.into_iter().enumerate().map(|(idx, line)| {
                                let time = line.time.unwrap_or(0.0);
                                let text = if line.text.is_empty() { "\u{2022}".to_owned() } else { line.text };
                                view! {
                                    <button
                                        type="button"
                                        class=move || if active_idx.get() == Some(idx) { "pb-lyric-line is-active" } else { "pb-lyric-line" }
                                        data-lyric-idx=idx.to_string()
                                        aria-current=move || (active_idx.get() == Some(idx)).then_some("true")
                                        on:click=move |_| player.seek(time)
                                    >
                                        <span class="pb-lyric-time num">{format_time(time)}</span>
                                        <span class="pb-lyric-text">{text}</span>
                                    </button>
                                }
                            }).collect_view()}
                        </div>
                    }.into_any()
                } else {
                    view! {
                        <div class="pb-lyrics-list is-plain" role="region" aria-label="Lyrics">
                            {data.lines.into_iter().map(|line| {
                                if line.text.is_empty() {
                                    view! { <div class="pb-lyric-gap" aria-hidden="true"></div> }.into_any()
                                } else {
                                    view! { <p class="pb-lyric-plain">{line.text}</p> }.into_any()
                                }
                            }).collect_view()}
                        </div>
                    }.into_any()
                }
            }}
        </div>
    }
}
