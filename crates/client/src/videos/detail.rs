//! Full-page Movie and Series details (Variant B Cinema Stage): backdrop hero, facts,
//! versions, seasons & episodes, cast, watchlist/collections/watched actions, Show in Files,
//! and TMDB attribution when matched online.

use std::collections::BTreeMap;

use leptos::prelude::*;
use leptos::task::spawn_local;
use serde_json::json;

use super::editor::FixTarget;
use super::model::{
    API, PlayRequest, VideoItem, VideoItemDetail, VideoOverview, VideoTitleDetail, VideosLocation,
    VideosView, episode_code, files_folder_href, format_bytes, format_duration,
    format_long_duration, format_remaining, format_resolution, format_version_label,
};
use super::poster::{CastAvatar, VideoPoster, VideoStill};
use super::tmdb::TmdbNotice;
use crate::api::{self, BrowserSession};
use crate::icons::Icon;
use crate::ui::{ActionMenu, MenuAction, Select};

/// Orders season numbers ascending with Specials (season 0) placed last.
fn sorted_seasons(files: &[VideoItem]) -> Vec<u32> {
    let mut map: BTreeMap<u32, usize> = BTreeMap::new();
    for f in files {
        *map.entry(f.season).or_default() += 1;
    }
    let mut nums: Vec<u32> = map.keys().copied().filter(|&n| n > 0).collect();
    if map.contains_key(&0) {
        nums.push(0);
    }
    nums
}

/// Picks the best episode to play or resume for a series.
fn pick_series_episode(files: &[VideoItem]) -> Option<&VideoItem> {
    // 1. Most recently played resumable episode.
    let resumable = files
        .iter()
        .filter(|f| !f.unreadable() && f.state.as_ref().is_some_and(|s| s.resumable(f.duration)))
        .max_by(|a, b| {
            let ta = a.state.as_ref().map(|s| s.played_at).unwrap_or(0.0);
            let tb = b.state.as_ref().map(|s| s.played_at).unwrap_or(0.0);
            ta.total_cmp(&tb)
        });
    if resumable.is_some() {
        return resumable;
    }
    // 2. First unwatched regular episode (season > 0), then specials.
    let regular_unwatched = files
        .iter()
        .find(|f| !f.unreadable() && f.season > 0 && !f.watched());
    if regular_unwatched.is_some() {
        return regular_unwatched;
    }
    let any_unwatched = files.iter().find(|f| !f.unreadable() && !f.watched());
    if any_unwatched.is_some() {
        return any_unwatched;
    }
    // 3. First playable episode.
    files
        .iter()
        .find(|f| !f.unreadable() && f.season > 0)
        .or_else(|| files.iter().find(|f| !f.unreadable()))
}

#[component]
pub fn TitleDetailPage(
    id: String,
    library: String,
    overview: RwSignal<Option<VideoOverview>>,
    session: BrowserSession,
    reload_tick: RwSignal<u32>,
    on_navigate: Callback<VideosLocation>,
    on_play: Callback<PlayRequest>,
    on_edit_details: Callback<VideoTitleDetail>,
    on_fix_match: Callback<FixTarget>,
    on_add_to_collection: Callback<String>,
    on_lists_changed: Callback<()>,
    on_notify: Callback<String>,
) -> impl IntoView {
    let id_sv = StoredValue::new(id);
    let lib_sv = StoredValue::new(library);
    let csrf_sv = StoredValue::new(session.csrf_token);

    let detail: RwSignal<Option<VideoTitleDetail>> = RwSignal::new(None);
    let primary_item: RwSignal<Option<VideoItemDetail>> = RwSignal::new(None);
    let loading = RwSignal::new(true);
    let error = RwSignal::new(String::new());
    let local_reload = RwSignal::new(0u32);
    let selected_version = RwSignal::new(String::new());
    let selected_season = RwSignal::new(0u32);
    let season_initialized = RwSignal::new(false);
    let action_busy = RwSignal::new(false);

    Effect::new(move |_| {
        let _ = reload_tick.get();
        let _ = local_reload.get();
        let tid = id_sv.get_value();
        loading.set(true);
        error.set(String::new());
        spawn_local(async move {
            match api::get::<VideoTitleDetail>(&format!("{API}/titles/{tid}")).await {
                Ok(d) => {
                    // Pick default movie version.
                    let cur_ver = selected_version.try_get_untracked().unwrap_or_default();
                    let next_ver = if d.files.iter().any(|f| f.id == cur_ver) {
                        cur_ver
                    } else if !d.title.file_id.is_empty()
                        && d.files.iter().any(|f| f.id == d.title.file_id)
                    {
                        d.title.file_id.clone()
                    } else {
                        d.files
                            .iter()
                            .find(|f| !f.unreadable())
                            .or_else(|| d.files.first())
                            .map(|f| f.id.clone())
                            .unwrap_or_default()
                    };
                    let _ = selected_version.try_set(next_ver.clone());

                    // Pick default season for series once.
                    if d.title.kind == "series" {
                        let seasons = sorted_seasons(&d.files);
                        let cur_s = selected_season.try_get_untracked().unwrap_or(0);
                        if !season_initialized.try_get_untracked().unwrap_or(false)
                            || !seasons.contains(&cur_s)
                        {
                            let preferred = pick_series_episode(&d.files)
                                .map(|e| e.season)
                                .or_else(|| seasons.first().copied())
                                .unwrap_or(1);
                            let _ = selected_season.try_set(preferred);
                            let _ = season_initialized.try_set(true);
                        }
                    }

                    // Fetch first item detail for Files path/parentId ("Show in Files").
                    let first_id = if !next_ver.is_empty() {
                        Some(next_ver)
                    } else {
                        d.files.first().map(|f| f.id.clone())
                    };
                    let _ = detail.try_set(Some(d));
                    let _ = loading.try_set(false);
                    if let Some(fid) = first_id
                        && let Ok(item_d) =
                            api::get::<VideoItemDetail>(&format!("{API}/items/{fid}")).await
                    {
                        let _ = primary_item.try_set(Some(item_d));
                    }
                }
                Err(e) => {
                    let _ = error.try_set(e.message);
                    let _ = loading.try_set(false);
                }
            }
        });
    });

    // Update file path when movie version changes.
    Effect::new(move |_| {
        let ver = selected_version.get();
        if ver.is_empty() {
            return;
        }
        let already = primary_item.with_untracked(|p| p.as_ref().is_some_and(|i| i.item.id == ver));
        if already {
            return;
        }
        spawn_local(async move {
            if let Ok(item_d) = api::get::<VideoItemDetail>(&format!("{API}/items/{ver}")).await {
                let _ = primary_item.try_set(Some(item_d));
            }
        });
    });

    let toggle_watchlist = move |title_id: String, listed: bool| {
        if action_busy.get_untracked() {
            return;
        }
        action_busy.set(true);
        let csrf = csrf_sv.get_value();
        spawn_local(async move {
            match api::send::<serde_json::Value>(
                &format!("{API}/watchlist"),
                "POST",
                Some(json!({ "titleId": title_id, "listed": listed })),
                &csrf,
            )
            .await
            {
                Ok(_) => {
                    let _ = local_reload.try_update(|n| *n += 1);
                    on_lists_changed.try_run(());
                    on_notify.try_run(if listed {
                        "Added to watchlist.".into()
                    } else {
                        "Removed from watchlist.".into()
                    });
                }
                Err(e) => {
                    on_notify.try_run(e.message);
                }
            }
            let _ = action_busy.try_set(false);
        });
    };

    let set_title_watched = move |title_id: String, season: Option<u32>, watched: bool| {
        if action_busy.get_untracked() {
            return;
        }
        action_busy.set(true);
        let csrf = csrf_sv.get_value();
        let body = if let Some(s) = season {
            json!({ "titleId": title_id, "season": s, "watched": watched })
        } else {
            json!({ "titleId": title_id, "watched": watched })
        };
        spawn_local(async move {
            match api::send::<serde_json::Value>(
                &format!("{API}/watched"),
                "POST",
                Some(body),
                &csrf,
            )
            .await
            {
                Ok(_) => {
                    let _ = local_reload.try_update(|n| *n += 1);
                    on_lists_changed.try_run(());
                    on_notify.try_run(if watched {
                        "Marked as watched.".into()
                    } else {
                        "Marked as unwatched.".into()
                    });
                }
                Err(e) => {
                    on_notify.try_run(e.message);
                }
            }
            let _ = action_busy.try_set(false);
        });
    };

    let set_item_watched = move |file_id: String, watched: bool| {
        let csrf = csrf_sv.get_value();
        spawn_local(async move {
            match api::send::<serde_json::Value>(
                &format!("{API}/watched"),
                "POST",
                Some(json!({ "ids": [file_id], "watched": watched })),
                &csrf,
            )
            .await
            {
                Ok(_) => {
                    let _ = local_reload.try_update(|n| *n += 1);
                    on_lists_changed.try_run(());
                    on_notify.try_run(if watched {
                        "Episode marked watched.".into()
                    } else {
                        "Episode marked unwatched.".into()
                    });
                }
                Err(e) => {
                    on_notify.try_run(e.message);
                }
            }
        });
    };

    view! {
        <div class="vid-sheet-scroll vid-detail-scroll">
            {move || {
                let err = error.get();
                if !err.is_empty() {
                    return view! {
                        <div class="vid-detail-pad">
                            <div class="vid-state-box is-error" role="alert">
                                <span class="vid-state-icon is-error"><Icon name="alert"/></span>
                                <h2>"Could not load title"</h2>
                                <p>{err}</p>
                                <div class="vid-state-actions">
                                    <button
                                        type="button"
                                        class="primary-button"
                                        on:click=move |_| local_reload.update(|n| *n += 1)
                                    >"Try again"</button>
                                    <button
                                        type="button"
                                        class="secondary-button"
                                        on:click=move |_| on_navigate.run(VideosLocation {
                                            view: VideosView::Movies,
                                            library: lib_sv.get_value(),
                                        })
                                    >"Back to catalog"</button>
                                </div>
                            </div>
                        </div>
                    }.into_any();
                }

                if loading.get() && detail.with(Option::is_none) {
                    return view! {
                        <div class="vid-detail-pad">
                            <div class="vid-state-box" role="status">
                                <span class="vid-spinner is-large" aria-hidden="true"></span>
                                <p>"Loading details\u{2026}"</p>
                            </div>
                        </div>
                    }.into_any();
                }

                let Some(d) = detail.get() else {
                    return view! { <div class="vid-detail-pad"></div> }.into_any();
                };

                let t = d.title.clone();
                let is_series = t.kind == "series";
                let is_shared = t.shared;
                let back_view = if is_series { VideosView::Series } else { VideosView::Movies };
                let back_label = if is_series { "Series" } else { "Movies" };
                let watchlist_id = overview.with(|ov| ov.as_ref().and_then(|o| o.watchlist()).map(|w| w.id.clone()));
                let in_watchlist = watchlist_id.as_ref().is_some_and(|wid| d.lists.contains(wid));

                let active_movie_file = if !is_series {
                    let chosen_id = selected_version.get();
                    d.files
                        .iter()
                        .find(|f| f.id == chosen_id)
                        .or_else(|| d.files.first())
                        .cloned()
                } else {
                    None
                };

                let series_target = if is_series {
                    pick_series_episode(&d.files).cloned()
                } else {
                    None
                };

                let primary_play_item = if is_series {
                    series_target.clone()
                } else {
                    active_movie_file.clone()
                };

                let primary_resumable = primary_play_item.as_ref().and_then(|f| {
                    f.state
                        .as_ref()
                        .filter(|s| s.resumable(f.duration))
                        .map(|s| s.position)
                });

                let mut facts: Vec<String> = Vec::new();
                if t.year > 0 {
                    facts.push(t.year.to_string());
                }
                if !d.certification.is_empty() {
                    facts.push(d.certification.clone());
                }
                if is_series {
                    if t.seasons > 0 {
                        facts.push(if t.seasons == 1 {
                            "1 season".into()
                        } else {
                            format!("{} seasons", t.seasons)
                        });
                    }
                    if t.items > 0 {
                        facts.push(if t.items == 1 {
                            "1 episode".into()
                        } else {
                            format!("{} episodes", t.items)
                        });
                    }
                } else {
                    let dur = format_long_duration(
                        active_movie_file
                            .as_ref()
                            .map(|f| f.duration)
                            .unwrap_or(t.duration),
                    );
                    if !dur.is_empty() {
                        facts.push(dur);
                    }
                    let res = format_resolution(
                        active_movie_file
                            .as_ref()
                            .map(|f| f.height)
                            .unwrap_or(t.height),
                    );
                    if !res.is_empty() {
                        let hdr = active_movie_file
                            .as_ref()
                            .map(|f| f.hdr.as_str())
                            .unwrap_or("");
                        if !hdr.is_empty() {
                            facts.push(format!("{res} {}", hdr.to_uppercase()));
                        } else {
                            facts.push(res);
                        }
                    }
                }
                if let Some(r) = d.rating.filter(|&r| r > 0.0) {
                    facts.push(format!("{r:.1}/10"));
                }

                let backdrop_src = if !t.backdrop.is_empty() {
                    t.backdrop.clone()
                } else {
                    String::new()
                };

                let d_for_edit = d.clone();
                let tid_watch = t.id.clone();
                let tid_wl = t.id.clone();
                let tid_col = t.id.clone();
                let fix_target = FixTarget::Title {
                    id: t.id.clone(),
                    kind: t.kind.clone(),
                    name: t.name.clone(),
                    year: t.year,
                };
                let title_watched = t.watched;
                let files_parent_href = primary_item
                    .get()
                    .map(|pi| files_folder_href(&pi.parent_id))
                    .unwrap_or_else(|| "/".to_owned());
                let files_path_str = primary_item
                    .get()
                    .map(|pi| pi.path)
                    .unwrap_or_default();

                let seasons = if is_series {
                    sorted_seasons(&d.files)
                } else {
                    Vec::new()
                };

                let show_tmdb = t.matched == "online";

                view! {
                    <div class="vid-detail-backdrop">
                        <div class="vid-detail-backdrop-media">
                            <VideoStill
                                art=backdrop_src
                                alt=""
                                seed=t.name.clone()
                                size="large"
                                icon=if is_series { "tv" } else { "film" }
                            />
                        </div>
                        <div class="vid-detail-backdrop-scrim" aria-hidden="true"></div>
                        <div class="vid-detail-backdrop-bar">
                            <button
                                type="button"
                                class="secondary-button vid-sm-btn vid-on-dark"
                                on:click=move |_| on_navigate.run(VideosLocation {
                                    view: back_view.clone(),
                                    library: lib_sv.get_value(),
                                })
                            >
                                <Icon name="back"/>
                                <span>{back_label}</span>
                            </button>
                            <div class="vid-detail-bar-end">
                                {is_shared.then(|| view! {
                                    <span class="vid-pill vid-on-dark-pill">
                                        <Icon name="lock"/>
                                        <span>"Read-only"</span>
                                    </span>
                                })}
                                {(!is_shared).then(|| {
                                    let d_ed = d_for_edit.clone();
                                    let ft = fix_target.clone();
                                    view! {
                                        <button
                                            type="button"
                                            class="secondary-button vid-sm-btn vid-on-dark"
                                            on:click=move |_| on_edit_details.run(d_ed.clone())
                                        >
                                            <Icon name="pencil"/>
                                            <span>"Edit details"</span>
                                        </button>
                                        <button
                                            type="button"
                                            class="secondary-button vid-sm-btn vid-on-dark"
                                            on:click=move |_| on_fix_match.run(ft.clone())
                                        >
                                            <Icon name="search"/>
                                            <span>"Fix match"</span>
                                        </button>
                                    }
                                })}
                            </div>
                        </div>

                        <div class="vid-detail-backdrop-foot">
                            <div class="vid-detail-poster">
                                <VideoPoster
                                    art=t.art.clone()
                                    title=t.name.clone()
                                    subtitle={if t.year > 0 { t.year.to_string() } else { String::new() }}
                                    icon=if is_series { "tv" } else { "film" }
                                />
                            </div>
                            <div class="vid-detail-head-copy">
                                <h1>{t.name.clone()}</h1>
                                {(!d.tagline.is_empty()).then(|| view! {
                                    <p class="vid-detail-tagline">{d.tagline.clone()}</p>
                                })}
                                <div class="vid-detail-facts num">
                                    {facts.into_iter().map(|f| view! { <span>{f}</span> }).collect_view()}
                                    {title_watched.then(|| view! {
                                        <span class="vid-pill is-ok">
                                            <Icon name="check"/>
                                            <span>"Watched"</span>
                                        </span>
                                    })}
                                    {t.matched.is_empty().then(|| view! {
                                        <span class="vid-pill is-warn">"Unmatched"</span>
                                    })}
                                </div>
                            </div>
                        </div>
                    </div>

                    <div class="vid-detail-body">
                        <div class="vid-detail-actions">
                            {primary_play_item.as_ref().map(|item| {
                                let fid = item.id.clone();
                                let fid_start = item.id.clone();
                                let unreadable = item.unreadable();
                                let play_label = if is_series {
                                    let ep = episode_code(item.season, item.number, item.number_end);
                                    if let Some(pos) = primary_resumable {
                                        format!("Resume {ep} \u{00b7} {}", format_duration(pos))
                                    } else if !ep.is_empty() {
                                        format!("Play {ep}")
                                    } else {
                                        "Play".into()
                                    }
                                } else if let Some(pos) = primary_resumable {
                                    format!("Resume {}", format_duration(pos))
                                } else {
                                    "Play".into()
                                };
                                view! {
                                    <button
                                        type="button"
                                        class="primary-button vid-play-cta"
                                        disabled=unreadable
                                        on:click=move |_| on_play.run(PlayRequest {
                                            item_id: fid.clone(),
                                            start_over: false,
                                        })
                                    >
                                        <Icon name="play"/>
                                        <span>{play_label}</span>
                                    </button>
                                    {primary_resumable.is_some().then(|| view! {
                                        <button
                                            type="button"
                                            class="secondary-button"
                                            disabled=unreadable
                                            on:click=move |_| on_play.run(PlayRequest {
                                                item_id: fid_start.clone(),
                                                start_over: true,
                                            })
                                        >"Start over"</button>
                                    })}
                                }
                            })}

                            <button
                                type="button"
                                class=if in_watchlist { "secondary-button is-active-btn" } else { "secondary-button" }
                                aria-pressed=in_watchlist.to_string()
                                disabled=move || action_busy.get()
                                on:click=move |_| toggle_watchlist(tid_wl.clone(), !in_watchlist)
                            >
                                <Icon name="bookmark"/>
                                <span>{if in_watchlist { "In watchlist" } else { "Watchlist" }}</span>
                            </button>

                            <button
                                type="button"
                                class="secondary-button"
                                on:click=move |_| on_add_to_collection.run(tid_col.clone())
                            >
                                <Icon name="stack"/>
                                <span>"Add to collection"</span>
                            </button>

                            <button
                                type="button"
                                class="secondary-button"
                                disabled=move || action_busy.get()
                                on:click=move |_| set_title_watched(tid_watch.clone(), None, !title_watched)
                            >
                                <Icon name="check"/>
                                <span>{if title_watched { "Mark unwatched" } else { "Mark watched" }}</span>
                            </button>

                            <a class="secondary-button" href=files_parent_href.clone()>
                                <Icon name="folder"/>
                                <span>"Show in Files"</span>
                            </a>
                        </div>

                        {primary_play_item.as_ref().filter(|f| f.unreadable()).map(|f| view! {
                            <div class="vid-banner is-error" role="alert">
                                <Icon name="alert"/>
                                <div class="vid-banner-text">
                                    <strong>{format!("Cannot play {}", f.name)}</strong>
                                    <span>"Dar could not read a playable video stream from this file."</span>
                                </div>
                            </div>
                        })}

                        <div class="vid-detail-cols">
                            <div class="vid-detail-main-col">
                                {(!d.overview.is_empty()).then(|| view! {
                                    <p class="vid-detail-overview">{d.overview.clone()}</p>
                                })}

                                {(!t.genres.is_empty()).then(|| view! {
                                    <div class="vid-genre-tags" aria-label="Genres">
                                        {t.genres.iter().map(|g| view! {
                                            <span class="vid-pill">{g.clone()}</span>
                                        }).collect_view()}
                                    </div>
                                })}

                                {(!d.director.is_empty() || !d.studio.is_empty() || !d.released.is_empty()).then(|| view! {
                                    <dl class="vid-credits-dl">
                                        {(!d.director.is_empty()).then(|| view! {
                                            <div>
                                                <dt>"Director"</dt>
                                                <dd>{d.director.clone()}</dd>
                                            </div>
                                        })}
                                        {(!d.studio.is_empty()).then(|| view! {
                                            <div>
                                                <dt>"Studio"</dt>
                                                <dd>{d.studio.clone()}</dd>
                                            </div>
                                        })}
                                        {(!d.released.is_empty()).then(|| view! {
                                            <div>
                                                <dt>"Released"</dt>
                                                <dd class="num">{d.released.clone()}</dd>
                                            </div>
                                        })}
                                    </dl>
                                })}

                                {(!d.cast.is_empty()).then(|| view! {
                                    <section class="vid-detail-sec" aria-label="Cast">
                                        <h2>"Cast"</h2>
                                        <div class="vid-cast-row">
                                            {d.cast.iter().map(|c| view! {
                                                <div class="vid-cast-card">
                                                    <CastAvatar name=c.name.clone() />
                                                    <span class="vid-cast-name">{c.name.clone()}</span>
                                                    {(!c.role.is_empty()).then(|| view! {
                                                        <span class="vid-cast-role">{c.role.clone()}</span>
                                                    })}
                                                </div>
                                            }).collect_view()}
                                        </div>
                                    </section>
                                })}
                            </div>

                            {(!is_series).then(|| {
                                let multiple_versions = d.files.len() > 1;
                                let version_opts: Vec<(String, String)> = d
                                    .files
                                    .iter()
                                    .map(|f| (f.id.clone(), format_version_label(f)))
                                    .collect();
                                view! {
                                    <div class="vid-detail-side-col">
                                        <div class="vid-prop-card">
                                            {multiple_versions.then(|| view! {
                                                <div class="vid-prop-row is-stacked">
                                                    <span class="vid-prop-label">"Version"</span>
                                                    <Select
                                                        options=version_opts
                                                        value=selected_version
                                                        aria_label="Video version"
                                                    />
                                                </div>
                                            })}
                                            {active_movie_file.as_ref().map(|f| {
                                                let res = format_resolution(f.height);
                                                let codec = if !f.video.is_empty() && !f.audio.is_empty() {
                                                    format!("{} / {}", f.video.to_uppercase(), f.audio.to_uppercase())
                                                } else if !f.video.is_empty() {
                                                    f.video.to_uppercase()
                                                } else {
                                                    String::new()
                                                };
                                                let sz = format_bytes(f.size);
                                                view! {
                                                    {(!res.is_empty()).then(|| view! {
                                                        <div class="vid-prop-row">
                                                            <span class="vid-prop-label">"Picture"</span>
                                                            <span class="vid-prop-val num">
                                                                {if f.hdr.is_empty() { res } else { format!("{res} {}", f.hdr.to_uppercase()) }}
                                                            </span>
                                                        </div>
                                                    })}
                                                    {(!codec.is_empty()).then(|| view! {
                                                        <div class="vid-prop-row">
                                                            <span class="vid-prop-label">"Streams"</span>
                                                            <span class="vid-prop-val mono">{codec}</span>
                                                        </div>
                                                    })}
                                                    {(!f.container.is_empty()).then(|| view! {
                                                        <div class="vid-prop-row">
                                                            <span class="vid-prop-label">"Container"</span>
                                                            <span class="vid-prop-val mono">{f.container.to_uppercase()}</span>
                                                        </div>
                                                    })}
                                                    {(!sz.is_empty()).then(|| view! {
                                                        <div class="vid-prop-row">
                                                            <span class="vid-prop-label">"Size"</span>
                                                            <span class="vid-prop-val num">{sz}</span>
                                                        </div>
                                                    })}
                                                }
                                            })}
                                            {(!files_path_str.is_empty()).then(|| view! {
                                                <div class="vid-prop-row is-stacked">
                                                    <span class="vid-prop-label">"File"</span>
                                                    <span class="vid-prop-path mono">{files_path_str.clone()}</span>
                                                </div>
                                            })}
                                        </div>
                                    </div>
                                }
                            })}
                        </div>

                        {is_series.then(|| {
                            let cur_season = selected_season.get();
                            let season_key = cur_season.to_string();
                            let season_meta = d.season_info.get(&season_key).cloned();
                            let season_eps: Vec<VideoItem> = d
                                .files
                                .iter()
                                .filter(|f| f.season == cur_season)
                                .cloned()
                                .collect();
                            let season_all_watched = !season_eps.is_empty()
                                && season_eps.iter().all(VideoItem::watched);
                            let tid_season = t.id.clone();
                            let series_name = t.name.clone();
                            let series_year = t.year;

                            view! {
                                <section class="vid-detail-sec vid-seasons-sec" aria-label="Episodes">
                                    <div class="vid-seasons-bar">
                                        <div class="vid-season-tabs" role="tablist" aria-label="Seasons">
                                            {seasons.iter().map(|&sn| {
                                                let label = d
                                                    .season_info
                                                    .get(&sn.to_string())
                                                    .map(|m| m.name.clone())
                                                    .filter(|n| !n.is_empty())
                                                    .unwrap_or_else(|| {
                                                        if sn == 0 {
                                                            "Specials".into()
                                                        } else {
                                                            format!("Season {sn}")
                                                        }
                                                    });
                                                let count = d.files.iter().filter(|f| f.season == sn).count();
                                                view! {
                                                    <button
                                                        type="button"
                                                        role="tab"
                                                        aria-selected=move || (selected_season.get() == sn).to_string()
                                                        class=move || if selected_season.get() == sn { "vid-chip is-active" } else { "vid-chip" }
                                                        on:click=move |_| selected_season.set(sn)
                                                    >
                                                        <span>{label}</span>
                                                        <span class="vid-chip-count num">{count}</span>
                                                    </button>
                                                }
                                            }).collect_view()}
                                        </div>
                                        <button
                                            type="button"
                                            class="secondary-button vid-sm-btn"
                                            disabled=move || action_busy.get()
                                            on:click=move |_| set_title_watched(tid_season.clone(), Some(cur_season), !season_all_watched)
                                        >
                                            <Icon name="check"/>
                                            <span>{if season_all_watched { "Mark season unwatched" } else { "Mark season watched" }}</span>
                                        </button>
                                    </div>

                                    {season_meta.and_then(|m| (!m.overview.is_empty()).then_some(m.overview)).map(|ov_txt| view! {
                                        <p class="vid-season-overview">{ov_txt}</p>
                                    })}

                                    <div class="vid-episode-list">
                                        {season_eps.into_iter().map(|ep| {
                                            let ep_id = ep.id.clone();
                                            let ep_id_menu = ep.id.clone();
                                            let ep_id_watch = ep.id.clone();
                                            let ep_num_str = if ep.number_end > ep.number {
                                                format!("E{:02}\u{2013}E{:02}", ep.number, ep.number_end)
                                            } else if ep.number > 0 {
                                                format!("E{:02}", ep.number)
                                            } else {
                                                String::new()
                                            };
                                            let ep_title = ep.display_title();
                                            let ep_watched = ep.watched();
                                            let ep_unreadable = ep.unreadable();
                                            let ep_pct = ep.progress_pct();
                                            let ep_resumable = ep.state.as_ref().is_some_and(|s| s.resumable(ep.duration));
                                            let ep_left = ep.state.as_ref().filter(|s| s.resumable(ep.duration)).map(|s| format_remaining(s.position, ep.duration));
                                            let ep_dur = format_long_duration(ep.duration);
                                            let ep_season = ep.season;
                                            let ep_number = ep.number;
                                            let s_name = series_name.clone();
                                            let ep_title_fix = ep_title.clone();
                                            let ep_href = files_parent_href.clone();
                                            let ep_menu = Callback::new(move |()| {
                                                let fid = ep_id_menu.clone();
                                                let fid_start = ep_id_menu.clone();
                                                let fid_w = ep_id_menu.clone();
                                                let fid_fix = ep_id_menu.clone();
                                                let mut acts = vec![
                                                    MenuAction::new(if ep_resumable { "Resume" } else { "Play" }, "play")
                                                        .disabled(ep_unreadable)
                                                        .run(move || on_play.run(PlayRequest {
                                                            item_id: fid.clone(),
                                                            start_over: false,
                                                        })),
                                                ];
                                                if ep_resumable {
                                                    acts.push(
                                                        MenuAction::new("Start over", "refresh")
                                                            .disabled(ep_unreadable)
                                                            .run(move || on_play.run(PlayRequest {
                                                                item_id: fid_start.clone(),
                                                                start_over: true,
                                                            })),
                                                    );
                                                }
                                                acts.push(
                                                    MenuAction::new(
                                                        if ep_watched { "Mark unwatched" } else { "Mark watched" },
                                                        "check",
                                                    )
                                                    .run(move || set_item_watched(fid_w.clone(), !ep_watched)),
                                                );
                                                if !is_shared {
                                                    let sn = s_name.clone();
                                                    let et = ep_title_fix.clone();
                                                    acts.push(
                                                        MenuAction::new("Fix match", "pencil")
                                                            .separator()
                                                            .run(move || on_fix_match.run(FixTarget::Files {
                                                                ids: vec![fid_fix.clone()],
                                                                kind: "series".into(),
                                                                name: sn.clone(),
                                                                year: series_year,
                                                                season: ep_season,
                                                                number: ep_number,
                                                                title: et.clone(),
                                                            })),
                                                    );
                                                }
                                                acts.push(MenuAction::new("Show in Files", "folder").href(ep_href.clone()));
                                                acts
                                            });
                                            let aria_actions = format!("Actions for {ep_num_str} {ep_title}");

                                            view! {
                                                <article class="vid-episode-row">
                                                    <button
                                                        type="button"
                                                        class="vid-ep-thumb-btn"
                                                        disabled=ep_unreadable
                                                        aria-label=format!("Play {ep_num_str} {ep_title}")
                                                        on:click=move |_| on_play.run(PlayRequest {
                                                            item_id: ep_id.clone(),
                                                            start_over: false,
                                                        })
                                                    >
                                                        <VideoStill art=ep.art alt="" seed=ep_title.clone() size="small" />
                                                        <span class="vid-ep-play-icon" aria-hidden="true">
                                                            <Icon name="play"/>
                                                        </span>
                                                        {(ep_pct > 0.0 && ep_pct < 100.0).then(|| view! {
                                                            <progress class="vid-card-progress" max="100" value=format!("{ep_pct:.1}")></progress>
                                                        })}
                                                    </button>
                                                    <div class="vid-ep-body">
                                                        <div class="vid-ep-title-row">
                                                            {(!ep_num_str.is_empty()).then(|| view! {
                                                                <span class="vid-ep-num num">{ep_num_str.clone()}</span>
                                                            })}
                                                            <strong class="vid-ep-title">{ep_title.clone()}</strong>
                                                            {ep_watched.then(|| view! {
                                                                <span class="vid-pill is-ok">
                                                                    <Icon name="check"/>
                                                                    <span>"Watched"</span>
                                                                </span>
                                                            })}
                                                            {ep_left.filter(|s| !s.is_empty()).map(|left| view! {
                                                                <span class="vid-pill is-tonal num">{left}</span>
                                                            })}
                                                            {ep_unreadable.then(|| view! {
                                                                <span class="vid-pill is-err">"Unreadable"</span>
                                                            })}
                                                        </div>
                                                        {(!ep.overview.is_empty()).then(|| view! {
                                                            <p class="vid-ep-desc">{ep.overview.clone()}</p>
                                                        })}
                                                        <div class="vid-ep-meta num">
                                                            {(!ep_dur.is_empty()).then(|| view! { <span>{ep_dur}</span> })}
                                                            {(!ep.released.is_empty()).then(|| view! { <span>{ep.released.clone()}</span> })}
                                                            {(!ep.name.is_empty()).then(|| view! { <span class="vid-ep-file">{ep.name.clone()}</span> })}
                                                        </div>
                                                    </div>
                                                    <div class="vid-ep-acts">
                                                        <button
                                                            type="button"
                                                            class="icon-button"
                                                            aria-label=if ep_watched {
                                                                format!("Mark {ep_title} unwatched")
                                                            } else {
                                                                format!("Mark {ep_title} watched")
                                                            }
                                                            aria-pressed=ep_watched.to_string()
                                                            on:click=move |_| set_item_watched(ep_id_watch.clone(), !ep_watched)
                                                        >
                                                            <Icon name="check"/>
                                                        </button>
                                                        <ActionMenu label=aria_actions actions=ep_menu>
                                                            <Icon name="more"/>
                                                        </ActionMenu>
                                                    </div>
                                                </article>
                                            }
                                        }).collect_view()}
                                    </div>
                                </section>
                            }
                        })}

                        {show_tmdb.then(|| view! {
                            <div class="vid-detail-foot">
                                <TmdbNotice/>
                            </div>
                        })}
                    </div>
                }.into_any()
            }}
        </div>
    }
}
