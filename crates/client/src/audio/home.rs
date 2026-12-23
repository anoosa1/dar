//! Audio Home view: continue listening, mixes from your library, and recently added.

use leptos::prelude::*;
use leptos::task::spawn_local;

use super::cover::{AudioCover, MixCollage};
use super::model::{
    API, AudioLocation, AudioOverview, AudioView, DEFAULT_BOOKS_FOLDER, DEFAULT_MUSIC_FOLDER,
    DEFAULT_RECORDINGS_FOLDER, MixRow, MixesResponse, format_duration, format_long_duration,
    section_folder_path,
};
use crate::api;
use crate::icons::Icon;
use crate::player::use_player;

#[component]
pub fn AudioHome(
    overview: RwSignal<Option<AudioOverview>>,
    overview_error: RwSignal<String>,
    on_retry_overview: Callback<()>,
    on_navigate: Callback<AudioLocation>,
    on_open_settings: Callback<()>,
) -> impl IntoView {
    let player = use_player();
    let mixes: RwSignal<Vec<MixRow>> = RwSignal::new(Vec::new());
    let mixes_loaded = RwSignal::new(false);

    Effect::new(move |_| {
        let has_files = overview.with(|ov| ov.as_ref().is_some_and(|o| o.files > 0));
        if !has_files || mixes_loaded.get_untracked() {
            return;
        }
        mixes_loaded.set(true);
        spawn_local(async move {
            if let Ok(resp) = api::get::<MixesResponse>(&format!("{API}/mixes")).await {
                let _ = mixes.try_set(resp.mixes);
            }
        });
    });

    let go = move |view: AudioView| {
        on_navigate.run(AudioLocation {
            view,
            library: String::new(),
        });
    };

    view! {
        <div class="audio-sheet-head">
            <h1>"Home"</h1>
            {move || overview.get().filter(|o| o.files > 0).map(|ov| view! {
                <span class="audio-head-sub num">{format!("{} files in your library", ov.files)}</span>
            })}
            <div class="audio-head-end">
                <button
                    type="button"
                    class="secondary-button audio-sm-btn"
                    on:click=move |_| go(AudioView::Songs { genre: String::new() })
                >
                    <Icon name="list"/>
                    <span>"Songs"</span>
                </button>
            </div>
        </div>

        <div class="audio-sheet-scroll">
            {move || {
                let err = overview_error.get();
                if !err.is_empty() && overview.with(Option::is_none) {
                    return view! {
                        <div class="audio-state-box is-error" role="alert">
                            <span class="audio-state-icon is-error"><Icon name="alert"/></span>
                            <h2>"Could not load your audio library"</h2>
                            <p>{err}</p>
                            <button
                                type="button"
                                class="primary-button"
                                on:click=move |_| { on_retry_overview.try_run(()); }
                            >"Try again"</button>
                        </div>
                    }.into_any();
                }

                let Some(ov) = overview.get() else {
                    return view! {
                        <div class="audio-state-box" role="status">
                            <span class="audio-spinner is-large" aria-hidden="true"></span>
                            <p>"Loading your audio library\u{2026}"</p>
                        </div>
                    }.into_any();
                };

                if ov.files == 0 && !ov.indexing && ov.libraries.is_empty() {
                    let music_dir = section_folder_path(&ov, "music", DEFAULT_MUSIC_FOLDER).to_owned();
                    let books_dir = section_folder_path(&ov, "audiobooks", DEFAULT_BOOKS_FOLDER).to_owned();
                    let rec_dir = section_folder_path(&ov, "recordings", DEFAULT_RECORDINGS_FOLDER).to_owned();
                    return view! {
                        <div class="audio-state-box">
                            <span class="audio-state-icon"><Icon name="headphones"/></span>
                            <h2>"No audio files yet"</h2>
                            <p>
                                "Put music in "
                                <code class="mono">{music_dir}</code>
                                ", audiobooks in "
                                <code class="mono">{books_dir}</code>
                                ", or recordings in "
                                <code class="mono">{rec_dir}</code>
                                " in Files to start listening."
                            </p>
                            <div class="audio-state-actions">
                                <a href="/" class="primary-button">"Open Files"</a>
                                <button
                                    type="button"
                                    class="secondary-button"
                                    on:click=move |_| { on_open_settings.try_run(()); }
                                >"Choose folders"</button>
                            </div>
                        </div>
                    }.into_any();
                }

                let mut continue_items = ov.continue_list.clone();
                continue_items.extend(ov.next.clone());
                let recent = ov.recent.clone();
                let mix_list = mixes.get();
                let albums_total = ov.titles.get("album").copied().unwrap_or(0);

                view! {
                    {ov.indexing.then(|| view! {
                        <div class="audio-banner" role="status">
                            <span class="audio-spinner" aria-hidden="true"></span>
                            <div class="audio-banner-text">
                                <strong>"Indexing your audio folders"</strong>
                                <span>"Reading embedded tags, ReplayGain, and cover images in Files."</span>
                            </div>
                            <button
                                type="button"
                                class="secondary-button audio-sm-btn"
                                on:click=move |_| { on_retry_overview.try_run(()); }
                            >"Refresh"</button>
                        </div>
                    })}

                    {(!continue_items.is_empty()).then(|| view! {
                        <section class="audio-sec" aria-label="Continue listening">
                            <div class="audio-sec-head">
                                <h2>"Continue listening"</h2>
                            </div>
                            <div class="audio-jump-grid">
                                {continue_items.into_iter().take(8).map(|entry| {
                                    let title_obj = entry.title.clone();
                                    let item = entry.item;
                                    let unreadable = item.unreadable();
                                    let heading = title_obj
                                        .as_ref()
                                        .map(|t| t.name.clone())
                                        .filter(|n| !n.is_empty())
                                        .unwrap_or_else(|| item.title.clone());
                                    let art = title_obj
                                        .as_ref()
                                        .map(|t| t.art.clone())
                                        .filter(|a| !a.is_empty())
                                        .unwrap_or_else(|| item.art.clone());
                                    let sub = if let Some(st) = &item.state
                                        && st.position > 0.0
                                        && item.section != "music"
                                    {
                                        format!("{} \u{00b7} {} / {}", item.title, format_duration(st.position), format_duration(item.duration))
                                    } else if !item.artist.is_empty() {
                                        item.artist.clone()
                                    } else {
                                        item.section.clone()
                                    };
                                    let tid = title_obj.as_ref().map(|t| t.id.clone()).unwrap_or_else(|| item.title_id.clone());
                                    let fid = item.id.clone();
                                    let tid_open = tid.clone();
                                    let section_icon = match item.section.as_str() {
                                        "audiobooks" => "book",
                                        "recordings" => "mic",
                                        "podcasts" => "rss",
                                        _ => "media",
                                    };
                                    view! {
                                        <div class="audio-jump-card">
                                            <button
                                                type="button"
                                                class="audio-jump-main"
                                                on:click=move |_| {
                                                    if !tid_open.is_empty() {
                                                        go(AudioView::Title(tid_open.clone()));
                                                    } else if !unreadable {
                                                        player.play_files(vec![fid.clone()], Some(fid.clone()));
                                                    }
                                                }
                                            >
                                                <span class="audio-jump-art">
                                                    <AudioCover art=art title=heading.clone() size="small" icon=section_icon />
                                                </span>
                                                <span class="audio-jump-meta">
                                                    <strong>{heading.clone()}</strong>
                                                    <small>{sub}</small>
                                                </span>
                                            </button>
                                            <button
                                                type="button"
                                                class="audio-jump-play"
                                                disabled=unreadable
                                                aria-label=format!("Play {heading}")
                                                on:click=move |_| {
                                                    if !tid.is_empty() {
                                                        player.play_source(&format!("title:{tid}"), "", Some(item.id.clone()), false);
                                                    } else {
                                                        player.play_files(vec![item.id.clone()], Some(item.id.clone()));
                                                    }
                                                }
                                            >
                                                <Icon name="play"/>
                                            </button>
                                        </div>
                                    }
                                }).collect_view()}
                            </div>
                        </section>
                    })}

                    {(!mix_list.is_empty()).then(|| view! {
                        <section class="audio-sec" aria-label="Mixes from your library">
                            <div class="audio-sec-head">
                                <h2>"Mixes from your library"</h2>
                                <span class="audio-head-sub">"Built from your tags and plays"</span>
                            </div>
                            <div class="audio-mix-grid">
                                {mix_list.into_iter().map(|mix| {
                                    let mix_id = mix.id.clone();
                                    let title = mix.name.clone();
                                    let sub = format!(
                                        "{} tracks \u{00b7} {}",
                                        mix.tracks,
                                        format_long_duration(mix.duration)
                                    );
                                    view! {
                                        <button
                                            type="button"
                                            class="audio-mix-card"
                                            on:click=move |_| {
                                                player.play_source(&format!("mix:{mix_id}"), "", None, false);
                                            }
                                        >
                                            <MixCollage art=mix.art title=title.clone() />
                                            <span class="audio-mix-meta">
                                                <strong>{title}</strong>
                                                <small class="num">{sub}</small>
                                            </span>
                                            <span class="audio-mix-play" aria-hidden="true">
                                                <Icon name="play"/>
                                            </span>
                                        </button>
                                    }
                                }).collect_view()}
                            </div>
                        </section>
                    })}

                    {(!recent.is_empty()).then(|| view! {
                        <section class="audio-sec" aria-label="Recently added">
                            <div class="audio-sec-head">
                                <h2>"Recently added"</h2>
                                {(albums_total > 0).then(|| view! {
                                    <button
                                        type="button"
                                        class="audio-sec-link"
                                        on:click=move |_| go(AudioView::Albums)
                                    >
                                        {format!("All {albums_total} albums")}
                                    </button>
                                })}
                            </div>
                            <div class="audio-album-grid">
                                {recent.into_iter().map(|t| {
                                    let id = t.id.clone();
                                    let id_play = id.clone();
                                    let name = t.name.clone();
                                    let artist = t.artist.clone();
                                    let sub = match (artist.is_empty(), t.year > 0) {
                                        (false, true) => format!("{artist} \u{00b7} {}", t.year),
                                        (false, false) => artist.clone(),
                                        (true, true) => t.year.to_string(),
                                        (true, false) => if t.items == 1 {
                                            "1 track".to_owned()
                                        } else {
                                            format!("{} tracks", t.items)
                                        },
                                    };
                                    let icon = match t.kind.as_str() {
                                        "audiobook" => "book",
                                        "podcast" => "rss",
                                        _ => "disc",
                                    };
                                    view! {
                                        <div class="audio-album-card">
                                            <button
                                                type="button"
                                                class="audio-album-open"
                                                on:click=move |_| go(AudioView::Title(id.clone()))
                                            >
                                                <span class="audio-album-cover">
                                                    <AudioCover art=t.art title=name.clone() subtitle=artist icon=icon />
                                                </span>
                                                <span class="audio-album-title">{name.clone()}</span>
                                                <span class="audio-album-sub num">{sub}</span>
                                            </button>
                                            <button
                                                type="button"
                                                class="audio-card-play"
                                                aria-label=format!("Play {name}")
                                                on:click=move |_| {
                                                    player.play_source(&format!("title:{id_play}"), "", None, false);
                                                }
                                            >
                                                <Icon name="play"/>
                                            </button>
                                        </div>
                                    }
                                }).collect_view()}
                            </div>
                        </section>
                    })}
                }.into_any()
            }}
        </div>
    }
}
