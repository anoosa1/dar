//! Catalog views: Movies & Series poster grids (paginated), Home videos by folder,
//! Unmatched files, Watchlist, Collections hub, and Collection detail.

use std::collections::HashMap;

use leptos::html;
use leptos::prelude::*;
use leptos::task::spawn_local;
use serde_json::json;

use super::model::{
    API, DEFAULT_HOME_FOLDER, DEFAULT_MOVIES_FOLDER, DEFAULT_SERIES_FOLDER, ListDetail, PagedItems,
    PagedTitles, PlayRequest, VideoItem, VideoOverview, VideoTitle, VideosLocation, VideosView,
    encode_uri_component, format_duration, format_long_duration, format_resolution,
    section_folder_path,
};
use super::poster::{VideoPoster, VideoStill};
use crate::api::{self, BrowserSession};
use crate::icons::Icon;
use crate::ui::{ActionMenu, Dialog, MenuAction};

const PAGE_SIZE: usize = 100;

/// Poster card used in Movies, Series, Watchlist, and Collection grids.
#[component]
pub fn CatalogPosterCard(
    title: VideoTitle,
    on_open: Callback<String>,
    #[prop(optional)] on_play: Option<Callback<PlayRequest>>,
) -> impl IntoView {
    let id = title.id.clone();
    let name = title.name.clone();
    let file_id = title.file_id.clone();
    let res = format_resolution(title.height);
    let badge = if title.shared {
        "Shared".to_owned()
    } else {
        res
    };
    let sub = {
        let mut parts = Vec::new();
        if title.year > 0 {
            parts.push(title.year.to_string());
        }
        if title.kind == "series" {
            if title.seasons > 0 {
                parts.push(if title.seasons == 1 {
                    "1 season".into()
                } else {
                    format!("{} seasons", title.seasons)
                });
            } else if title.items > 0 {
                parts.push(if title.items == 1 {
                    "1 episode".into()
                } else {
                    format!("{} episodes", title.items)
                });
            }
        } else {
            let dur = format_long_duration(title.duration);
            if !dur.is_empty() {
                parts.push(dur);
            }
        }
        parts.join(" \u{00b7} ")
    };
    let progress = title.progress_pct();
    let icon = if title.kind == "series" { "tv" } else { "film" };
    let year_s = if title.year > 0 {
        title.year.to_string()
    } else {
        String::new()
    };
    let can_quick_play = on_play.is_some() && title.kind == "movie" && !file_id.is_empty();

    view! {
        <div class="vid-poster-card">
            <button
                type="button"
                class="vid-poster-open"
                aria-label=format!("Open {name}")
                on:click=move |_| on_open.run(id.clone())
            >
                <span class="vid-poster-frame">
                    <VideoPoster art=title.art title=name.clone() subtitle=year_s icon=icon />
                    {(!badge.is_empty()).then(|| view! {
                        <span class="vid-badge-tl">{badge}</span>
                    })}
                    {title.watched.then(|| view! {
                        <span class="vid-badge-watched" aria-label="Watched">
                            <Icon name="check"/>
                        </span>
                    })}
                    {(progress > 0.0 && progress < 100.0).then(|| view! {
                        <progress class="vid-card-progress" max="100" value=format!("{progress:.1}")></progress>
                    })}
                </span>
                <span class="vid-poster-title">{name.clone()}</span>
                {(!sub.is_empty()).then(|| view! {
                    <span class="vid-poster-sub num">{sub}</span>
                })}
            </button>
            {can_quick_play.then(|| {
                let on_play = on_play.unwrap();
                let fid = file_id.clone();
                view! {
                    <button
                        type="button"
                        class="vid-card-play"
                        aria-label=format!("Play {name}")
                        on:click=move |_| {
                            on_play.run(PlayRequest {
                                item_id: fid.clone(),
                                start_over: false,
                            });
                        }
                    >
                        <Icon name="play"/>
                    </button>
                }
            })}
        </div>
    }
}

/// Movies and Series poster grid with search, sort, genre, watched/unwatched/unmatched filters,
/// and smooth scroll pagination.
#[component]
pub fn TitlesCatalog(
    kind: &'static str,
    library: String,
    overview: RwSignal<Option<VideoOverview>>,
    reload_tick: RwSignal<u32>,
    on_navigate: Callback<VideosLocation>,
    on_play: Callback<PlayRequest>,
    on_open_settings: Callback<()>,
) -> impl IntoView {
    let lib_sv = StoredValue::new(library.clone());

    let query = RwSignal::new(String::new());
    let sort = RwSignal::new("name");
    let filter = RwSignal::new("all");
    let genre = RwSignal::new(String::new());

    let items: RwSignal<Vec<VideoTitle>> = RwSignal::new(Vec::new());
    let total = RwSignal::new(0usize);
    let genres: RwSignal<HashMap<String, u64>> = RwSignal::new(HashMap::new());
    let loading = RwSignal::new(true);
    let loading_more = RwSignal::new(false);
    let error = RwSignal::new(String::new());
    let req_seq = RwSignal::new(0u32);
    let local_reload = RwSignal::new(0u32);
    let scroll_ref = NodeRef::<html::Div>::new();

    let build_url = move |offset: usize| {
        let mut qs = vec![
            format!("kind={kind}"),
            format!("offset={offset}"),
            format!("limit={PAGE_SIZE}"),
            format!("sort={}", sort.get_untracked()),
        ];
        let lib = lib_sv.get_value();
        if !lib.is_empty() {
            qs.push(format!("library={}", encode_uri_component(&lib)));
        }
        let q = query.get_untracked();
        if !q.trim().is_empty() {
            qs.push(format!("query={}", encode_uri_component(q.trim())));
        }
        let g = genre.get_untracked();
        if !g.is_empty() {
            qs.push(format!("genre={}", encode_uri_component(&g)));
        }
        let f = filter.get_untracked();
        if f != "all" {
            qs.push(format!("filter={f}"));
        }
        format!("{API}/titles?{}", qs.join("&"))
    };

    Effect::new(move |_| {
        let _ = reload_tick.get();
        let _ = local_reload.get();
        let _ = query.get();
        let _ = sort.get();
        let _ = filter.get();
        let _ = genre.get();

        let seq = req_seq.get_untracked() + 1;
        req_seq.set(seq);
        loading.set(true);
        error.set(String::new());
        let url = build_url(0);
        spawn_local(async move {
            match api::get::<PagedTitles>(&url).await {
                Ok(page) => {
                    if req_seq.try_get_untracked() == Some(seq) {
                        let _ = total.try_set(page.total);
                        let _ = items.try_set(page.items);
                        let _ = genres.try_set(page.genres);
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

    let load_more = move || {
        if loading.get_untracked() || loading_more.get_untracked() {
            return;
        }
        let cur = items.with_untracked(Vec::len);
        if cur >= total.get_untracked() {
            return;
        }
        let seq = req_seq.get_untracked();
        loading_more.set(true);
        let url = build_url(cur);
        spawn_local(async move {
            if let Ok(page) = api::get::<PagedTitles>(&url).await
                && req_seq.try_get_untracked() == Some(seq)
            {
                let _ = total.try_set(page.total);
                let _ = items.try_update(|list| list.extend(page.items));
            }
            let _ = loading_more.try_set(false);
        });
    };

    let heading = if kind == "series" { "Series" } else { "Movies" };
    let section_key = if kind == "series" { "series" } else { "movies" };
    let default_dir = if kind == "series" {
        DEFAULT_SERIES_FOLDER
    } else {
        DEFAULT_MOVIES_FOLDER
    };

    let sort_label = Signal::derive(move || {
        let name = match sort.get() {
            "added" => "Recently added",
            "year" => "Year",
            "played" => "Recently played",
            _ => "Name",
        };
        format!("Sort: {name}")
    });

    let sort_actions = Callback::new(move |()| {
        let cur = sort.get_untracked();
        [
            ("name", "Name"),
            ("added", "Recently added"),
            ("year", "Year"),
            ("played", "Recently played"),
        ]
        .into_iter()
        .map(|(k, l)| {
            MenuAction::plain(l)
                .current(cur == k)
                .run(move || sort.set(k))
        })
        .collect()
    });

    let genre_label = Signal::derive(move || {
        let g = genre.get();
        if g.is_empty() {
            "All genres".to_owned()
        } else {
            g
        }
    });

    let genre_actions = Callback::new(move |()| {
        let cur = genre.get_untracked();
        let mut list: Vec<(String, u64)> = genres.get_untracked().into_iter().collect();
        list.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));
        let mut out = vec![
            MenuAction::plain("All genres")
                .current(cur.is_empty())
                .run(move || genre.set(String::new())),
        ];
        for (name, cnt) in list {
            let pick = name.clone();
            let is_cur = cur == name;
            out.push(
                MenuAction::plain(format!("{name} ({cnt})"))
                    .current(is_cur)
                    .run(move || genre.set(pick.clone())),
            );
        }
        out
    });

    let has_filters = Memo::new(move |_| {
        !query.with(|s| s.trim().is_empty())
            || filter.get() != "all"
            || !genre.with(String::is_empty)
    });

    let open_title = Callback::new(move |id: String| {
        on_navigate.run(VideosLocation {
            view: VideosView::Title(id),
            library: lib_sv.get_value(),
        });
    });

    view! {
        <div class="vid-sheet-head">
            <h1>{heading}</h1>
            <span class="vid-count-pill num">{move || total.get()}</span>
            <div class="vid-head-end">
                <div class="vid-search-box">
                    <Icon name="search"/>
                    <input
                        type="search"
                        aria-label=format!("Filter {heading}")
                        placeholder=format!("Filter {}", heading.to_lowercase())
                        prop:value=move || query.get()
                        on:input=move |ev| query.set(event_target_value(&ev))
                    />
                </div>
                <ActionMenu label=sort_label actions=sort_actions class="vid-sort-menu">
                    <Icon name="sort"/>
                    <span class="vid-sort-text">{move || sort_label.get()}</span>
                </ActionMenu>
            </div>
        </div>

        <div class="vid-subbar">
            <div class="vid-filter-chips" role="group" aria-label="Filter videos">
                {[
                    ("all", "All"),
                    ("unwatched", "Unwatched"),
                    ("watched", "Watched"),
                    ("unmatched", "Unmatched"),
                ]
                .into_iter()
                .map(|(k, l)| {
                    view! {
                        <button
                            type="button"
                            class=move || if filter.get() == k { "vid-chip is-active" } else { "vid-chip" }
                            aria-pressed=move || (filter.get() == k).to_string()
                            on:click=move |_| filter.set(k)
                        >{l}</button>
                    }
                })
                .collect_view()}
            </div>
            <Show when=move || { !genres.with(HashMap::is_empty) }>
                <ActionMenu label=genre_label actions=genre_actions class="vid-genre-menu">
                    <span class="vid-chip">
                        <span>{move || genre_label.get()}</span>
                        <Icon name="chevron"/>
                    </span>
                </ActionMenu>
            </Show>
        </div>

        <div
            node_ref=scroll_ref
            class="vid-sheet-scroll"
            on:scroll=move |_| {
                if let Some(el) = scroll_ref.get_untracked() {
                    let near_bottom = el.scroll_top() + el.client_height() + 360 >= el.scroll_height();
                    if near_bottom {
                        load_more();
                    }
                }
            }
        >
            {move || {
                let err = error.get();
                if !err.is_empty() {
                    return view! {
                        <div class="vid-state-box is-error" role="alert">
                            <span class="vid-state-icon is-error"><Icon name="alert"/></span>
                            <h2>{format!("Could not load {}", heading.to_lowercase())}</h2>
                            <p>{err}</p>
                            <button
                                type="button"
                                class="primary-button"
                                on:click=move |_| local_reload.update(|n| *n += 1)
                            >"Try again"</button>
                        </div>
                    }.into_any();
                }

                if loading.get() && items.with(Vec::is_empty) {
                    return view! {
                        <div class="vid-state-box" role="status">
                            <span class="vid-spinner is-large" aria-hidden="true"></span>
                            <p>{format!("Loading {}\u{2026}", heading.to_lowercase())}</p>
                        </div>
                    }.into_any();
                }

                if items.with(Vec::is_empty) {
                    if has_filters.get() {
                        return view! {
                            <div class="vid-state-box">
                                <span class="vid-state-icon"><Icon name="search"/></span>
                                <h2>"No matching videos"</h2>
                                <p>"Try another search term or clear your filters."</p>
                                <button
                                    type="button"
                                    class="secondary-button"
                                    on:click=move |_| {
                                        query.set(String::new());
                                        filter.set("all");
                                        genre.set(String::new());
                                    }
                                >"Clear filters"</button>
                            </div>
                        }.into_any();
                    }
                    let folder = overview.with(|ov| {
                        ov.as_ref()
                            .map(|o| section_folder_path(o, section_key, default_dir).to_owned())
                            .unwrap_or_else(|| default_dir.to_owned())
                    });
                    return view! {
                        <div class="vid-state-box">
                            <span class="vid-state-icon"><Icon name=if kind == "series" { "tv" } else { "film" }/></span>
                            <h2>{format!("No {} yet", heading.to_lowercase())}</h2>
                            <p>
                                "Add video files to "
                                <code class="mono">{folder}</code>
                                " in Files to see them here."
                            </p>
                            <div class="vid-state-actions">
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

                view! {
                    <div class="vid-poster-grid">
                        <For
                            each=move || items.get()
                            key=|t| (t.id.clone(), t.revision, t.watched, t.finished)
                            let:t
                        >
                            <CatalogPosterCard title=t on_open=open_title on_play=on_play />
                        </For>
                    </div>
                    <Show when=move || { items.with(Vec::len) < total.get() }>
                        <div class="vid-load-more">
                            <button
                                type="button"
                                class="secondary-button"
                                disabled=move || loading_more.get()
                                on:click=move |_| load_more()
                            >
                                {move || if loading_more.get() { "Loading more\u{2026}" } else { "Load more" }}
                            </button>
                        </div>
                    </Show>
                }.into_any()
            }}
        </div>
    }
}

/// Home videos grouped by folder (`GET videos/files?section=home`), paged on scroll.
#[component]
pub fn HomeVideosCatalog(
    library: String,
    overview: RwSignal<Option<VideoOverview>>,
    reload_tick: RwSignal<u32>,
    session: BrowserSession,
    on_play: Callback<PlayRequest>,
    on_fix_match_files: Callback<(Vec<String>, String)>,
    on_open_settings: Callback<()>,
    on_notify: Callback<String>,
) -> impl IntoView {
    let lib_sv = StoredValue::new(library);
    let csrf_sv = StoredValue::new(session.csrf_token);
    let query = RwSignal::new(String::new());
    let sort = RwSignal::new("name");
    let folder = RwSignal::new(String::new());

    let items: RwSignal<Vec<VideoItem>> = RwSignal::new(Vec::new());
    let total = RwSignal::new(0usize);
    let folders: RwSignal<HashMap<String, u64>> = RwSignal::new(HashMap::new());
    let loading = RwSignal::new(true);
    let loading_more = RwSignal::new(false);
    let error = RwSignal::new(String::new());
    let req_seq = RwSignal::new(0u32);
    let local_reload = RwSignal::new(0u32);
    let scroll_ref = NodeRef::<html::Div>::new();

    let build_url = move |offset: usize| {
        let mut qs = vec![
            "section=home".to_owned(),
            format!("offset={offset}"),
            format!("limit={PAGE_SIZE}"),
            format!("sort={}", sort.get_untracked()),
        ];
        let lib = lib_sv.get_value();
        if !lib.is_empty() {
            qs.push(format!("library={}", encode_uri_component(&lib)));
        }
        let q = query.get_untracked();
        if !q.trim().is_empty() {
            qs.push(format!("query={}", encode_uri_component(q.trim())));
        }
        let f = folder.get_untracked();
        if !f.is_empty() {
            qs.push(format!("folder={}", encode_uri_component(&f)));
        }
        format!("{API}/files?{}", qs.join("&"))
    };

    Effect::new(move |_| {
        let _ = reload_tick.get();
        let _ = local_reload.get();
        let _ = query.get();
        let _ = sort.get();
        let _ = folder.get();

        let seq = req_seq.get_untracked() + 1;
        req_seq.set(seq);
        loading.set(true);
        error.set(String::new());
        let url = build_url(0);
        spawn_local(async move {
            match api::get::<PagedItems>(&url).await {
                Ok(page) => {
                    if req_seq.try_get_untracked() == Some(seq) {
                        let _ = total.try_set(page.total);
                        let _ = items.try_set(page.items);
                        let _ = folders.try_set(page.folders);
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

    let load_more = move || {
        if loading.get_untracked() || loading_more.get_untracked() {
            return;
        }
        let cur = items.with_untracked(Vec::len);
        if cur >= total.get_untracked() {
            return;
        }
        let seq = req_seq.get_untracked();
        loading_more.set(true);
        let url = build_url(cur);
        spawn_local(async move {
            if let Ok(page) = api::get::<PagedItems>(&url).await
                && req_seq.try_get_untracked() == Some(seq)
            {
                let _ = total.try_set(page.total);
                let _ = items.try_update(|list| list.extend(page.items));
            }
            let _ = loading_more.try_set(false);
        });
    };

    let sort_label = Signal::derive(move || {
        let name = match sort.get() {
            "added" => "Recently added",
            "modified" => "Modified",
            _ => "Name",
        };
        format!("Sort: {name}")
    });

    let sort_actions = Callback::new(move |()| {
        let cur = sort.get_untracked();
        [
            ("name", "Name"),
            ("added", "Recently added"),
            ("modified", "Modified"),
        ]
        .into_iter()
        .map(|(k, l)| {
            MenuAction::plain(l)
                .current(cur == k)
                .run(move || sort.set(k))
        })
        .collect()
    });

    let toggle_watched = move |id: String, next_watched: bool| {
        let csrf = csrf_sv.get_value();
        spawn_local(async move {
            if api::send::<serde_json::Value>(
                &format!("{API}/watched"),
                "POST",
                Some(json!({ "ids": [id], "watched": next_watched })),
                &csrf,
            )
            .await
            .is_ok()
            {
                let _ = local_reload.try_update(|n| *n += 1);
                on_notify.try_run(if next_watched {
                    "Marked as watched.".into()
                } else {
                    "Marked as unwatched.".into()
                });
            }
        });
    };

    view! {
        <div class="vid-sheet-head">
            <h1>"Home videos"</h1>
            <span class="vid-count-pill num">{move || total.get()}</span>
            <div class="vid-head-end">
                <div class="vid-search-box">
                    <Icon name="search"/>
                    <input
                        type="search"
                        aria-label="Filter home videos"
                        placeholder="Filter home videos"
                        prop:value=move || query.get()
                        on:input=move |ev| query.set(event_target_value(&ev))
                    />
                </div>
                <ActionMenu label=sort_label actions=sort_actions class="vid-sort-menu">
                    <Icon name="sort"/>
                    <span class="vid-sort-text">{move || sort_label.get()}</span>
                </ActionMenu>
            </div>
        </div>

        <Show when=move || { !folders.with(HashMap::is_empty) }>
            <div class="vid-subbar">
                <div class="vid-filter-chips" role="group" aria-label="Folders">
                    <button
                        type="button"
                        class=move || if folder.with(String::is_empty) { "vid-chip is-active" } else { "vid-chip" }
                        aria-pressed=move || folder.with(String::is_empty).to_string()
                        on:click=move |_| folder.set(String::new())
                    >"All folders"</button>
                    {move || {
                        let mut list: Vec<(String, u64)> = folders.get().into_iter().collect();
                        list.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));
                        list.into_iter().map(|(path, count)| {
                            let p_cls = path.clone();
                            let p_aria = path.clone();
                            let p_set = path.clone();
                            let label = if path.is_empty() { "Top folder".to_owned() } else { path };
                            view! {
                                <button
                                    type="button"
                                    class=move || if folder.get() == p_cls { "vid-chip is-active" } else { "vid-chip" }
                                    aria-pressed=move || (folder.get() == p_aria).to_string()
                                    on:click=move |_| folder.set(p_set.clone())
                                >
                                    <span>{label}</span>
                                    <span class="vid-chip-count num">{count}</span>
                                </button>
                            }
                        }).collect_view()
                    }}
                </div>
            </div>
        </Show>

        <div
            node_ref=scroll_ref
            class="vid-sheet-scroll"
            on:scroll=move |_| {
                if let Some(el) = scroll_ref.get_untracked() {
                    let near_bottom = el.scroll_top() + el.client_height() + 360 >= el.scroll_height();
                    if near_bottom {
                        load_more();
                    }
                }
            }
        >
            {move || {
                let err = error.get();
                if !err.is_empty() {
                    return view! {
                        <div class="vid-state-box is-error" role="alert">
                            <span class="vid-state-icon is-error"><Icon name="alert"/></span>
                            <h2>"Could not load home videos"</h2>
                            <p>{err}</p>
                            <button
                                type="button"
                                class="primary-button"
                                on:click=move |_| local_reload.update(|n| *n += 1)
                            >"Try again"</button>
                        </div>
                    }.into_any();
                }

                if loading.get() && items.with(Vec::is_empty) {
                    return view! {
                        <div class="vid-state-box" role="status">
                            <span class="vid-spinner is-large" aria-hidden="true"></span>
                            <p>"Loading home videos\u{2026}"</p>
                        </div>
                    }.into_any();
                }

                if items.with(Vec::is_empty) {
                    let home_dir = overview.with(|ov| {
                        ov.as_ref()
                            .map(|o| section_folder_path(o, "home", DEFAULT_HOME_FOLDER).to_owned())
                            .unwrap_or_else(|| DEFAULT_HOME_FOLDER.to_owned())
                    });
                    return view! {
                        <div class="vid-state-box">
                            <span class="vid-state-icon"><Icon name="camera"/></span>
                            <h2>"No home videos yet"</h2>
                            <p>
                                "Put personal clips in "
                                <code class="mono">{home_dir}</code>
                                " in Files to browse them by folder."
                            </p>
                            <div class="vid-state-actions">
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

                view! {
                    <div class="vid-home-grid">
                        <For
                            each=move || items.get()
                            key=|item| (item.id.clone(), item.revision, item.watched())
                            let:item
                        >
                            {
                                let id = item.id.clone();
                                let id_menu = id.clone();
                                let title = item.display_title();
                                let title_menu = title.clone();
                                let unreadable = item.unreadable();
                                let watched = item.watched();
                                let pct = item.progress_pct();
                                let dur = format_duration(item.duration);
                                let sub = {
                                    let mut parts = Vec::new();
                                    if !item.folder.is_empty() {
                                        parts.push(item.folder.clone());
                                    }
                                    let res = format_resolution(item.height);
                                    if !res.is_empty() {
                                        parts.push(res);
                                    }
                                    if unreadable {
                                        parts.push("Unreadable".into());
                                    }
                                    parts.join(" \u{00b7} ")
                                };
                                let shared = item.shared;
                                let menu_actions = Callback::new(move |()| {
                                    let id_play = id_menu.clone();
                                    let id_watch = id_menu.clone();
                                    let id_fix = id_menu.clone();
                                    let title_fix = title_menu.clone();
                                    let mut acts = vec![
                                        MenuAction::new("Play", "play")
                                            .disabled(unreadable)
                                            .run(move || {
                                                on_play.run(PlayRequest {
                                                    item_id: id_play.clone(),
                                                    start_over: false,
                                                });
                                            }),
                                        MenuAction::new(
                                            if watched { "Mark unwatched" } else { "Mark watched" },
                                            "check",
                                        )
                                        .run(move || toggle_watched(id_watch.clone(), !watched)),
                                    ];
                                    if !shared {
                                        acts.push(
                                            MenuAction::new("Fix match", "pencil")
                                                .separator()
                                                .run(move || {
                                                    on_fix_match_files.run((vec![id_fix.clone()], title_fix.clone()));
                                                }),
                                        );
                                    }
                                    acts
                                });

                                view! {
                                    <div class="vid-home-card">
                                        <button
                                            type="button"
                                            class="vid-home-open"
                                            disabled=unreadable
                                            on:click=move |_| {
                                                on_play.run(PlayRequest {
                                                    item_id: id.clone(),
                                                    start_over: false,
                                                });
                                            }
                                        >
                                            <span class="vid-cw-frame">
                                                <VideoStill art=item.art alt=title.clone() size="small" icon="camera" />
                                                <span class="vid-cw-play-badge">
                                                    <Icon name="play"/>
                                                    <span class="num">{dur}</span>
                                                </span>
                                                {watched.then(|| view! {
                                                    <span class="vid-badge-watched" aria-label="Watched">
                                                        <Icon name="check"/>
                                                    </span>
                                                })}
                                                {(pct > 0.0 && pct < 100.0).then(|| view! {
                                                    <progress class="vid-card-progress" max="100" value=format!("{pct:.1}")></progress>
                                                })}
                                            </span>
                                            <span class="vid-home-meta">
                                                <span class="vid-cw-title">{title.clone()}</span>
                                                {(!sub.is_empty()).then(|| view! {
                                                    <span class="vid-cw-sub">{sub}</span>
                                                })}
                                            </span>
                                        </button>
                                        <div class="vid-home-card-menu">
                                            <ActionMenu label=format!("Actions for {title}") actions=menu_actions>
                                                <Icon name="more"/>
                                            </ActionMenu>
                                        </div>
                                    </div>
                                }
                            }
                        </For>
                    </div>
                    <Show when=move || { items.with(Vec::len) < total.get() }>
                        <div class="vid-load-more">
                            <button
                                type="button"
                                class="secondary-button"
                                disabled=move || loading_more.get()
                                on:click=move |_| load_more()
                            >
                                {move || if loading_more.get() { "Loading more\u{2026}" } else { "Load more" }}
                            </button>
                        </div>
                    </Show>
                }.into_any()
            }}
        </div>
    }
}

/// Unmatched movies and series across the owner's library.
#[component]
pub fn UnmatchedCatalog(
    reload_tick: RwSignal<u32>,
    on_navigate: Callback<VideosLocation>,
    on_fix_match_title: Callback<VideoTitle>,
) -> impl IntoView {
    let items: RwSignal<Vec<VideoTitle>> = RwSignal::new(Vec::new());
    let loading = RwSignal::new(true);
    let error = RwSignal::new(String::new());
    let local_reload = RwSignal::new(0u32);

    Effect::new(move |_| {
        let _ = reload_tick.get();
        let _ = local_reload.get();
        loading.set(true);
        error.set(String::new());
        spawn_local(async move {
            let m = api::get::<PagedTitles>(&format!(
                "{API}/titles?kind=movie&filter=unmatched&limit=500"
            ))
            .await;
            let s = api::get::<PagedTitles>(&format!(
                "{API}/titles?kind=series&filter=unmatched&limit=500"
            ))
            .await;
            match (m, s) {
                (Ok(mp), Ok(sp)) => {
                    let mut all = mp.items;
                    all.extend(sp.items);
                    let _ = items.try_set(all);
                    let _ = loading.try_set(false);
                }
                (Err(e), _) | (_, Err(e)) => {
                    let _ = error.try_set(e.message);
                    let _ = loading.try_set(false);
                }
            }
        });
    });

    view! {
        <div class="vid-sheet-head">
            <h1>"Unmatched"</h1>
            <span class="vid-count-pill num">{move || items.with(Vec::len)}</span>
        </div>
        <div class="vid-sheet-scroll">
            {move || {
                let err = error.get();
                if !err.is_empty() {
                    return view! {
                        <div class="vid-state-box is-error" role="alert">
                            <span class="vid-state-icon is-error"><Icon name="alert"/></span>
                            <h2>"Could not load unmatched videos"</h2>
                            <p>{err}</p>
                            <button
                                type="button"
                                class="primary-button"
                                on:click=move |_| local_reload.update(|n| *n += 1)
                            >"Try again"</button>
                        </div>
                    }.into_any();
                }
                if loading.get() {
                    return view! {
                        <div class="vid-state-box" role="status">
                            <span class="vid-spinner is-large" aria-hidden="true"></span>
                            <p>"Loading unmatched videos\u{2026}"</p>
                        </div>
                    }.into_any();
                }
                let list = items.get();
                if list.is_empty() {
                    return view! {
                        <div class="vid-state-box">
                            <span class="vid-state-icon"><Icon name="check"/></span>
                            <h2>"Everything is matched"</h2>
                            <p>"All movies and series in your library have been identified."</p>
                        </div>
                    }.into_any();
                }
                view! {
                    <div class="vid-unmatched-list">
                        {list.into_iter().map(|t| {
                            let id = t.id.clone();
                            let t_fix = t.clone();
                            let name = t.name.clone();
                            let kind_label = if t.kind == "series" { "Series" } else { "Movie" };
                            view! {
                                <div class="vid-unmatched-row">
                                    <button
                                        type="button"
                                        class="vid-unmatched-open"
                                        on:click=move |_| on_navigate.run(VideosLocation {
                                            view: VideosView::Title(id.clone()),
                                            library: String::new(),
                                        })
                                    >
                                        <span class="vid-mini-poster">
                                            <VideoPoster art=t.art title=name.clone() size="small" />
                                        </span>
                                        <span class="vid-unmatched-meta">
                                            <strong>{name}</strong>
                                            <small>{format!("{kind_label} \u{00b7} {} file{}", t.items, if t.items == 1 { "" } else { "s" })}</small>
                                        </span>
                                    </button>
                                    <button
                                        type="button"
                                        class="secondary-button vid-sm-btn"
                                        on:click=move |_| on_fix_match_title.run(t_fix.clone())
                                    >
                                        <Icon name="pencil"/>
                                        <span>"Fix match"</span>
                                    </button>
                                </div>
                            }
                        }).collect_view()}
                    </div>
                }.into_any()
            }}
        </div>
    }
}

/// Collections hub listing all user collections with counts and a New collection button.
#[component]
pub fn CollectionsHub(
    overview: RwSignal<Option<VideoOverview>>,
    on_navigate: Callback<VideosLocation>,
    on_new_collection: Callback<()>,
) -> impl IntoView {
    view! {
        <div class="vid-sheet-head">
            <h1>"Collections"</h1>
            <span class="vid-count-pill num">
                {move || overview.with(|ov| ov.as_ref().map(|o| o.collections().len()).unwrap_or(0))}
            </span>
            <div class="vid-head-end">
                <button
                    type="button"
                    class="primary-button vid-sm-btn"
                    on:click=move |_| { on_new_collection.try_run(()); }
                >
                    <Icon name="plus"/>
                    <span>"New collection"</span>
                </button>
            </div>
        </div>
        <div class="vid-sheet-scroll">
            {move || {
                let cols = overview.with(|ov| ov.as_ref().map(|o| o.collections()).unwrap_or_default());
                if cols.is_empty() {
                    return view! {
                        <div class="vid-state-box">
                            <span class="vid-state-icon"><Icon name="stack"/></span>
                            <h2>"No collections yet"</h2>
                            <p>"Group movies and series into collections for trilogies, directors, or watch nights."</p>
                            <button
                                type="button"
                                class="primary-button"
                                on:click=move |_| { on_new_collection.try_run(()); }
                            >"Create collection"</button>
                        </div>
                    }.into_any();
                }
                view! {
                    <div class="vid-col-grid">
                        {cols.into_iter().map(|col| {
                            let id = col.id.clone();
                            let count_text = if col.count == 1 {
                                "1 title".to_owned()
                            } else {
                                format!("{} titles", col.count)
                            };
                            view! {
                                <button
                                    type="button"
                                    class="vid-col-card"
                                    on:click=move |_| on_navigate.run(VideosLocation {
                                        view: VideosView::List(id.clone()),
                                        library: String::new(),
                                    })
                                >
                                    <span class="vid-col-icon" aria-hidden="true">
                                        <Icon name="stack"/>
                                    </span>
                                    <span class="vid-col-meta">
                                        <strong>{col.name}</strong>
                                        {(!col.description.is_empty()).then(|| view! {
                                            <span class="vid-col-desc">{col.description}</span>
                                        })}
                                        <small class="num">{count_text}</small>
                                    </span>
                                    <Icon name="chevron"/>
                                </button>
                            }
                        }).collect_view()}
                    </div>
                }.into_any()
            }}
        </div>
    }
}

/// Watchlist or Collection detail page (`/videos?view=watchlist` or `/videos?list=<id>`).
#[component]
pub fn ListDetailPage(
    #[prop(optional, into)] id: String,
    #[prop(optional)] is_watchlist: bool,
    overview: RwSignal<Option<VideoOverview>>,
    session: BrowserSession,
    reload_tick: RwSignal<u32>,
    on_navigate: Callback<VideosLocation>,
    on_play: Callback<PlayRequest>,
    on_lists_changed: Callback<()>,
    on_notify: Callback<String>,
) -> impl IntoView {
    let csrf_sv = StoredValue::new(session.csrf_token);
    let fixed_id = StoredValue::new(id);
    let detail: RwSignal<Option<ListDetail>> = RwSignal::new(None);
    let loading = RwSignal::new(true);
    let error = RwSignal::new(String::new());
    let local_reload = RwSignal::new(0u32);

    let edit_open = RwSignal::new(false);
    let edit_name = RwSignal::new(String::new());
    let edit_desc = RwSignal::new(String::new());
    let edit_err = RwSignal::new(String::new());
    let edit_busy = RwSignal::new(false);

    let delete_open = RwSignal::new(false);
    let delete_err = RwSignal::new(String::new());
    let delete_busy = RwSignal::new(false);

    let resolved_id = Memo::new(move |_| {
        if is_watchlist {
            overview.with(|ov| {
                ov.as_ref()
                    .and_then(|o| o.watchlist())
                    .map(|w| w.id.clone())
            })
        } else {
            let id = fixed_id.get_value();
            (!id.is_empty()).then_some(id)
        }
    });

    Effect::new(move |_| {
        let _ = reload_tick.get();
        let _ = local_reload.get();
        let target = resolved_id.get();
        let Some(list_id) = target else {
            loading.set(false);
            detail.set(None);
            return;
        };
        loading.set(true);
        error.set(String::new());
        spawn_local(async move {
            match api::get::<ListDetail>(&format!("{API}/lists/{list_id}")).await {
                Ok(d) => {
                    let _ = detail.try_set(Some(d));
                    let _ = loading.try_set(false);
                }
                Err(e) => {
                    let _ = error.try_set(e.message);
                    let _ = loading.try_set(false);
                }
            }
        });
    });

    let open_title = Callback::new(move |tid: String| {
        on_navigate.run(VideosLocation {
            view: VideosView::Title(tid),
            library: String::new(),
        });
    });

    let remove_row = move |list_id: String, row_id: String, title_id: String, name: String| {
        let csrf = csrf_sv.get_value();
        spawn_local(async move {
            let res = if is_watchlist {
                api::send::<serde_json::Value>(
                    &format!("{API}/watchlist"),
                    "POST",
                    Some(json!({ "titleId": title_id, "listed": false })),
                    &csrf,
                )
                .await
            } else {
                api::send::<serde_json::Value>(
                    &format!("{API}/lists/{list_id}/remove"),
                    "POST",
                    Some(json!({ "rowIds": [row_id] })),
                    &csrf,
                )
                .await
            };
            if res.is_ok() {
                let _ = local_reload.try_update(|n| *n += 1);
                on_lists_changed.try_run(());
                on_notify.try_run(format!("Removed \"{name}\"."));
            }
        });
    };

    let move_row = move |list_id: String, row_id: String, before: Option<String>| {
        let csrf = csrf_sv.get_value();
        spawn_local(async move {
            if api::send::<serde_json::Value>(
                &format!("{API}/lists/{list_id}/move"),
                "POST",
                Some(json!({ "rowId": row_id, "before": before })),
                &csrf,
            )
            .await
            .is_ok()
            {
                let _ = local_reload.try_update(|n| *n += 1);
            }
        });
    };

    let save_edit = move |ev: web_sys::SubmitEvent| {
        ev.prevent_default();
        let Some(d) = detail.get_untracked() else {
            return;
        };
        let name = edit_name.get_untracked().trim().to_owned();
        if name.is_empty() {
            edit_err.set("Enter a collection name.".into());
            return;
        }
        edit_busy.set(true);
        edit_err.set(String::new());
        let desc = edit_desc.get_untracked().trim().to_owned();
        let csrf = csrf_sv.get_value();
        spawn_local(async move {
            match api::send::<ListDetail>(
                &format!("{API}/lists/{}", d.id),
                "PUT",
                Some(json!({ "name": name, "description": desc, "revision": d.revision })),
                &csrf,
            )
            .await
            {
                Ok(updated) => {
                    let _ = detail.try_set(Some(updated));
                    let _ = edit_open.try_set(false);
                    on_lists_changed.try_run(());
                    on_notify.try_run("Collection updated.".into());
                }
                Err(e) => {
                    let _ = edit_err.try_set(if e.status == 409 {
                        "This collection changed elsewhere. Close and reload to edit.".into()
                    } else {
                        e.message
                    });
                }
            }
            let _ = edit_busy.try_set(false);
        });
    };

    let confirm_delete = move |_| {
        let Some(d) = detail.get_untracked() else {
            return;
        };
        delete_busy.set(true);
        delete_err.set(String::new());
        let csrf = csrf_sv.get_value();
        let name = d.name.clone();
        spawn_local(async move {
            match api::send::<serde_json::Value>(
                &format!("{API}/lists/{}", d.id),
                "DELETE",
                Some(json!({ "revision": d.revision })),
                &csrf,
            )
            .await
            {
                Ok(_) => {
                    let _ = delete_open.try_set(false);
                    on_lists_changed.try_run(());
                    on_notify.try_run(format!("Deleted collection \"{name}\"."));
                    on_navigate.run(VideosLocation {
                        view: VideosView::Collections,
                        library: String::new(),
                    });
                }
                Err(e) => {
                    let _ = delete_err.try_set(e.message);
                }
            }
            let _ = delete_busy.try_set(false);
        });
    };

    view! {
        <div class="vid-sheet-head">
            {(!is_watchlist).then(|| view! {
                <button
                    type="button"
                    class="icon-button"
                    aria-label="Back to collections"
                    on:click=move |_| on_navigate.run(VideosLocation {
                        view: VideosView::Collections,
                        library: String::new(),
                    })
                >
                    <Icon name="back"/>
                </button>
            })}
            <h1>{move || {
                if is_watchlist {
                    "Watchlist".to_owned()
                } else {
                    detail.with(|d| d.as_ref().map(|x| x.name.clone()).unwrap_or_else(|| "Collection".into()))
                }
            }}</h1>
            <span class="vid-count-pill num">
                {move || detail.with(|d| d.as_ref().map(|x| x.items.len()).unwrap_or(0))}
            </span>
            {move || {
                let Some(d) = detail.get() else {
                    return None;
                };
                if is_watchlist || d.kind == "watchlist" {
                    return None;
                }
                let d_edit = d.clone();
                Some(view! {
                    <div class="vid-head-end">
                        <button
                            type="button"
                            class="secondary-button vid-sm-btn"
                            on:click=move |_| {
                                edit_name.set(d_edit.name.clone());
                                edit_desc.set(d_edit.description.clone());
                                edit_err.set(String::new());
                                edit_open.set(true);
                            }
                        >
                            <Icon name="pencil"/>
                            <span>"Edit"</span>
                        </button>
                        <button
                            type="button"
                            class="secondary-button vid-sm-btn vid-btn-danger"
                            on:click=move |_| {
                                delete_err.set(String::new());
                                delete_open.set(true);
                            }
                        >
                            <Icon name="trash"/>
                            <span>"Delete"</span>
                        </button>
                    </div>
                })
            }}
        </div>

        <div class="vid-sheet-scroll">
            {move || {
                let err = error.get();
                if !err.is_empty() {
                    return view! {
                        <div class="vid-state-box is-error" role="alert">
                            <span class="vid-state-icon is-error"><Icon name="alert"/></span>
                            <h2>"Could not load list"</h2>
                            <p>{err}</p>
                            <button
                                type="button"
                                class="primary-button"
                                on:click=move |_| local_reload.update(|n| *n += 1)
                            >"Try again"</button>
                        </div>
                    }.into_any();
                }

                if loading.get() {
                    return view! {
                        <div class="vid-state-box" role="status">
                            <span class="vid-spinner is-large" aria-hidden="true"></span>
                            <p>"Loading\u{2026}"</p>
                        </div>
                    }.into_any();
                }

                let list_items = detail.with(|d| d.as_ref().map(|x| x.items.clone()).unwrap_or_default());
                let desc = detail.with(|d| d.as_ref().map(|x| x.description.clone()).unwrap_or_default());
                let lid = detail.with(|d| d.as_ref().map(|x| x.id.clone()).unwrap_or_default());

                if list_items.is_empty() {
                    return view! {
                        <div class="vid-state-box">
                            <span class="vid-state-icon">
                                <Icon name=if is_watchlist { "bookmark" } else { "stack" }/>
                            </span>
                            <h2>{if is_watchlist { "Your watchlist is empty" } else { "This collection is empty" }}</h2>
                            <p>{if is_watchlist {
                                "Add movies or series from any title page to save them for later."
                            } else {
                                "Add movies or series to this collection from any title page."
                            }}</p>
                            <button
                                type="button"
                                class="primary-button"
                                on:click=move |_| on_navigate.run(VideosLocation {
                                    view: VideosView::Movies,
                                    library: String::new(),
                                })
                            >"Browse movies"</button>
                        </div>
                    }.into_any();
                }

                let row_ids: Vec<String> = list_items.iter().map(|t| t.row_id.clone()).collect();

                view! {
                    {(!desc.is_empty()).then(|| view! {
                        <p class="vid-list-desc">{desc}</p>
                    })}
                    <div class="vid-poster-grid">
                        {list_items.into_iter().enumerate().map(|(idx, t)| {
                            let lid_act = lid.clone();
                            let row_id = t.row_id.clone();
                            let tid = t.id.clone();
                            let name = t.name.clone();
                            let prev_row = idx.checked_sub(1).and_then(|i| row_ids.get(i).cloned());
                            let next_after = row_ids.get(idx + 2).cloned();
                            let has_next = idx + 1 < row_ids.len();
                            let actions = Callback::new(move |()| {
                                let mut acts = Vec::new();
                                if !is_watchlist {
                                    if let Some(before) = prev_row.clone() {
                                        let l = lid_act.clone();
                                        let r = row_id.clone();
                                        acts.push(MenuAction::new("Move earlier", "arrowUp").run(move || {
                                            move_row(l.clone(), r.clone(), Some(before.clone()));
                                        }));
                                    }
                                    if has_next {
                                        let l = lid_act.clone();
                                        let r = row_id.clone();
                                        let before = next_after.clone();
                                        acts.push(MenuAction::new("Move later", "arrowDown").run(move || {
                                            move_row(l.clone(), r.clone(), before.clone());
                                        }));
                                    }
                                }
                                let l = lid_act.clone();
                                let r = row_id.clone();
                                let tid_r = tid.clone();
                                let n = name.clone();
                                acts.push(
                                    MenuAction::new(
                                        if is_watchlist { "Remove from watchlist" } else { "Remove from collection" },
                                        "trash",
                                    )
                                    .danger()
                                    .run(move || remove_row(l.clone(), r.clone(), tid_r.clone(), n.clone())),
                                );
                                acts
                            });
                            let label = format!("Actions for {}", t.name);
                            view! {
                                <div class="vid-list-poster-wrap">
                                    <CatalogPosterCard title=t on_open=open_title on_play=on_play />
                                    <div class="vid-list-poster-menu">
                                        <ActionMenu label=label actions=actions>
                                            <Icon name="more"/>
                                        </ActionMenu>
                                    </div>
                                </div>
                            }
                        }).collect_view()}
                    </div>
                }.into_any()
            }}
        </div>

        <Show when=move || edit_open.get()>
            <Dialog title="Edit collection" on_close=Callback::new(move |_| edit_open.set(false))>
                <form class="vid-dialog-form" on:submit=save_edit>
                    <label>
                        "Name"
                        <input
                            type="text"
                            maxlength="200"
                            required
                            autofocus
                            prop:value=move || edit_name.get()
                            on:input=move |ev| edit_name.set(event_target_value(&ev))
                        />
                    </label>
                    <label>
                        "Description"
                        <textarea
                            rows="3"
                            maxlength="2000"
                            prop:value=move || edit_desc.get()
                            on:input=move |ev| edit_desc.set(event_target_value(&ev))
                        ></textarea>
                    </label>
                    {move || (!edit_err.get().is_empty()).then(|| view! {
                        <p class="error" role="alert">{edit_err.get()}</p>
                    })}
                    <div class="dialog-actions">
                        <button
                            type="button"
                            class="secondary-button"
                            on:click=move |_| edit_open.set(false)
                        >"Cancel"</button>
                        <button
                            type="submit"
                            class="primary-button"
                            disabled=move || edit_busy.get()
                        >{move || if edit_busy.get() { "Saving\u{2026}" } else { "Save" }}</button>
                    </div>
                </form>
            </Dialog>
        </Show>

        <Show when=move || delete_open.get()>
            <Dialog title="Delete collection" on_close=Callback::new(move |_| delete_open.set(false))>
                <div class="vid-dialog-form">
                    <p>
                        {move || {
                            let name = detail.with(|d| d.as_ref().map(|x| x.name.clone()).unwrap_or_default());
                            format!("Delete \"{name}\"? Your video files in Files will not be affected.")
                        }}
                    </p>
                    {move || (!delete_err.get().is_empty()).then(|| view! {
                        <p class="error" role="alert">{delete_err.get()}</p>
                    })}
                    <div class="dialog-actions">
                        <button
                            type="button"
                            class="secondary-button"
                            on:click=move |_| delete_open.set(false)
                        >"Cancel"</button>
                        <button
                            type="button"
                            class="primary-button vid-btn-danger-solid"
                            disabled=move || delete_busy.get()
                            on:click=confirm_delete
                        >{move || if delete_busy.get() { "Deleting\u{2026}" } else { "Delete collection" }}</button>
                    </div>
                </div>
            </Dialog>
        </Show>
    }
}
