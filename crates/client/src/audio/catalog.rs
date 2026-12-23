//! Catalog views: Albums, Audiobooks, Podcasts, Artists, Songs (paginated), Genres,
//! Recordings by folder, and Playlists hub.

use std::collections::{HashMap, HashSet};

use leptos::html;
use leptos::prelude::*;
use leptos::task::spawn_local;
use serde_json::json;

use super::cover::{ArtistOrb, AudioCover};
use super::model::{
    API, ArtistRow, AudioItem, AudioLocation, AudioOverview, AudioTitle, AudioView,
    DEFAULT_BOOKS_FOLDER, DEFAULT_MUSIC_FOLDER, DEFAULT_PODCASTS_FOLDER, DEFAULT_RECORDINGS_FOLDER,
    GenreRow, GenresResponse, PagedArtists, PagedItems, PagedTitles, encode_uri_component,
    format_codec, format_duration, format_long_duration, section_folder_path,
};
use crate::api;
use crate::icons::Icon;
use crate::player::use_player;
use crate::ui::{ActionMenu, MenuAction};

const PAGE_SIZE: usize = 100;

/// Albums, Audiobooks, and Podcasts cover grid with sort, genre/status filters, search, and scroll pagination.
#[component]
pub fn TitlesCatalog(
    kind: &'static str,
    library: String,
    overview: RwSignal<Option<AudioOverview>>,
    reload_tick: RwSignal<u32>,
    on_navigate: Callback<AudioLocation>,
    on_open_settings: Callback<()>,
) -> impl IntoView {
    let player = use_player();
    let lib_sv = StoredValue::new(library.clone());

    let query = RwSignal::new(String::new());
    let sort = RwSignal::new("name");
    let filter = RwSignal::new("all");
    let genre = RwSignal::new(String::new());

    let items: RwSignal<Vec<AudioTitle>> = RwSignal::new(Vec::new());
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

    let heading = match kind {
        "audiobook" => "Audiobooks",
        "podcast" => "Podcasts",
        _ => "Albums",
    };
    let section_key = match kind {
        "audiobook" => "audiobooks",
        "podcast" => "podcasts",
        _ => "music",
    };
    let default_dir = match kind {
        "audiobook" => DEFAULT_BOOKS_FOLDER,
        "podcast" => DEFAULT_PODCASTS_FOLDER,
        _ => DEFAULT_MUSIC_FOLDER,
    };
    let fallback_icon = match kind {
        "audiobook" => "book",
        "podcast" => "rss",
        _ => "disc",
    };

    let sort_label = Signal::derive(move || {
        let name = match sort.get() {
            "added" => "Recently added",
            "year" => "Year",
            "artist" => "Artist",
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
            ("artist", "Artist"),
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

    let lib_name = Memo::new(move |_| {
        let lib = lib_sv.get_value();
        if lib.is_empty() {
            return None;
        }
        overview.with(|ov| {
            ov.as_ref()
                .and_then(|o| o.libraries.iter().find(|l| l.id == lib))
                .map(|l| l.name.clone())
        })
    });

    view! {
        <div class="audio-sheet-head">
            <h1>{heading}</h1>
            <span class="audio-count-pill num">{move || total.get()}</span>
            {move || lib_name.get().map(|n| view! {
                <span class="audio-pill is-tonal">{format!("{n} \u{00b7} Read-only")}</span>
            })}
            <div class="audio-head-end">
                <div class="audio-search-box">
                    <Icon name="search"/>
                    <input
                        type="search"
                        aria-label=format!("Filter {heading}")
                        placeholder=format!("Filter {}", heading.to_lowercase())
                        prop:value=move || query.get()
                        on:input=move |ev| query.set(event_target_value(&ev))
                    />
                </div>
                <ActionMenu label=sort_label actions=sort_actions class="audio-sort-menu">
                    <Icon name="sort"/>
                    <span class="audio-sort-text">{move || sort_label.get()}</span>
                </ActionMenu>
            </div>
        </div>

        <div class="audio-subbar">
            <div class="audio-filter-chips" role="group" aria-label="Filter items">
                {[
                    ("all", "All"),
                    ("unwatched", if kind == "album" { "Unplayed" } else { "Unfinished" }),
                    ("watched", if kind == "album" { "Played" } else { "Finished" }),
                    ("unmatched", "Unmatched"),
                ]
                .into_iter()
                .map(|(k, l)| {
                    view! {
                        <button
                            type="button"
                            class=move || if filter.get() == k { "audio-chip is-active" } else { "audio-chip" }
                            aria-pressed=move || (filter.get() == k).to_string()
                            on:click=move |_| filter.set(k)
                        >{l}</button>
                    }
                })
                .collect_view()}
            </div>
            <Show when=move || { !genres.with(HashMap::is_empty) }>
                <ActionMenu label=genre_label actions=genre_actions class="audio-genre-menu">
                    <span class="audio-chip">
                        <span>{move || genre_label.get()}</span>
                        <Icon name="chevron"/>
                    </span>
                </ActionMenu>
            </Show>
        </div>

        <div
            node_ref=scroll_ref
            class="audio-sheet-scroll"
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
                if loading.get() {
                    return view! {
                        <div class="audio-state-box" role="status">
                            <span class="audio-spinner is-large" aria-hidden="true"></span>
                            <p>{format!("Loading {}\u{2026}", heading.to_lowercase())}</p>
                        </div>
                    }.into_any();
                }
                let err = error.get();
                if !err.is_empty() {
                    return view! {
                        <div class="audio-state-box is-error" role="alert">
                            <span class="audio-state-icon is-error"><Icon name="alert"/></span>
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

                let list = items.get();
                if list.is_empty() {
                    if has_filters.get() {
                        return view! {
                            <div class="audio-state-box">
                                <span class="audio-state-icon"><Icon name="search"/></span>
                                <h2>"Nothing found"</h2>
                                <p>"No items match your current filter."</p>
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
                    let dir = overview
                        .with(|ov| ov.as_ref().map(|o| section_folder_path(o, section_key, default_dir).to_owned()))
                        .unwrap_or_else(|| default_dir.to_owned());
                    return view! {
                        <div class="audio-state-box">
                            <span class="audio-state-icon"><Icon name=fallback_icon/></span>
                            <h2>{format!("No {} yet", heading.to_lowercase())}</h2>
                            <p>
                                "Add audio files to "
                                <code class="mono">{dir}</code>
                                " in Files."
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

                let is_book = kind == "audiobook";
                let lib_for_grid = lib_sv.get_value();
                view! {
                    <div class=if is_book { "audio-album-grid is-books" } else { "audio-album-grid" }>
                        {list.into_iter().map(|t| {
                            let id = t.id.clone();
                            let id_play = id.clone();
                            let lib_open = lib_for_grid.clone();
                            let lib_play = lib_for_grid.clone();
                            let name = t.name.clone();
                            let artist = t.artist.clone();
                            let sub = match (artist.is_empty(), t.year > 0) {
                                (false, true) => format!("{artist} \u{00b7} {}", t.year),
                                (false, false) => artist.clone(),
                                (true, true) => t.year.to_string(),
                                (true, false) => format!("{} files", t.items),
                            };
                            let done_badge = is_book && t.watched;
                            let partial = is_book && !t.watched && t.finished > 0 && t.items > 0;
                            view! {
                                <div class="audio-album-card">
                                    <button
                                        type="button"
                                        class="audio-album-open"
                                        on:click=move |_| on_navigate.run(AudioLocation {
                                            view: AudioView::Title(id.clone()),
                                            library: lib_open.clone(),
                                        })
                                    >
                                        <span class=if is_book { "audio-album-cover is-tall" } else { "audio-album-cover" }>
                                            <AudioCover art=t.art title=name.clone() subtitle=artist icon=fallback_icon />
                                            {done_badge.then(|| view! {
                                                <span class="audio-done-badge" title="Finished">
                                                    <Icon name="check"/>
                                                </span>
                                            })}
                                        </span>
                                        <span class="audio-album-title">{name.clone()}</span>
                                        <span class="audio-album-sub num">
                                            {if partial {
                                                format!("{sub} \u{00b7} {}/{}", t.finished, t.items)
                                            } else {
                                                sub
                                            }}
                                        </span>
                                    </button>
                                    <button
                                        type="button"
                                        class="audio-card-play"
                                        aria-label=format!("Play {name}")
                                        on:click=move |_| {
                                            player.play_source(&format!("title:{id_play}"), &lib_play, None, false);
                                        }
                                    >
                                        <Icon name="play"/>
                                    </button>
                                </div>
                            }
                        }).collect_view()}
                    </div>
                    {move || (items.with(Vec::len) < total.get()).then(|| view! {
                        <div class="audio-load-more">
                            <button
                                type="button"
                                class="secondary-button"
                                disabled=move || loading_more.get()
                                on:click=move |_| load_more()
                            >
                                {move || if loading_more.get() { "Loading more\u{2026}" } else { "Load more" }}
                            </button>
                        </div>
                    })}
                }.into_any()
            }}
        </div>
    }
}

/// Artists directory with search and pagination.
#[component]
pub fn ArtistsCatalog(
    library: String,
    reload_tick: RwSignal<u32>,
    on_navigate: Callback<AudioLocation>,
) -> impl IntoView {
    let lib_sv = StoredValue::new(library);
    let query = RwSignal::new(String::new());
    let items: RwSignal<Vec<ArtistRow>> = RwSignal::new(Vec::new());
    let total = RwSignal::new(0usize);
    let loading = RwSignal::new(true);
    let loading_more = RwSignal::new(false);
    let error = RwSignal::new(String::new());
    let req_seq = RwSignal::new(0u32);
    let local_reload = RwSignal::new(0u32);
    let scroll_ref = NodeRef::<html::Div>::new();

    let build_url = move |offset: usize| {
        let mut qs = vec![format!("offset={offset}"), format!("limit={PAGE_SIZE}")];
        let lib = lib_sv.get_value();
        if !lib.is_empty() {
            qs.push(format!("library={}", encode_uri_component(&lib)));
        }
        let q = query.get_untracked();
        if !q.trim().is_empty() {
            qs.push(format!("query={}", encode_uri_component(q.trim())));
        }
        format!("{API}/artists?{}", qs.join("&"))
    };

    Effect::new(move |_| {
        let _ = reload_tick.get();
        let _ = local_reload.get();
        let _ = query.get();
        let seq = req_seq.get_untracked() + 1;
        req_seq.set(seq);
        loading.set(true);
        error.set(String::new());
        let url = build_url(0);
        spawn_local(async move {
            match api::get::<PagedArtists>(&url).await {
                Ok(page) => {
                    if req_seq.try_get_untracked() == Some(seq) {
                        let _ = total.try_set(page.total);
                        let _ = items.try_set(page.items);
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
            if let Ok(page) = api::get::<PagedArtists>(&url).await
                && req_seq.try_get_untracked() == Some(seq)
            {
                let _ = total.try_set(page.total);
                let _ = items.try_update(|list| list.extend(page.items));
            }
            let _ = loading_more.try_set(false);
        });
    };

    view! {
        <div class="audio-sheet-head">
            <h1>"Artists"</h1>
            <span class="audio-count-pill num">{move || total.get()}</span>
            <div class="audio-head-end">
                <div class="audio-search-box">
                    <Icon name="search"/>
                    <input
                        type="search"
                        aria-label="Filter artists"
                        placeholder="Filter artists"
                        prop:value=move || query.get()
                        on:input=move |ev| query.set(event_target_value(&ev))
                    />
                </div>
            </div>
        </div>

        <div
            node_ref=scroll_ref
            class="audio-sheet-scroll"
            on:scroll=move |_| {
                if let Some(el) = scroll_ref.get_untracked()
                    && el.scroll_top() + el.client_height() + 360 >= el.scroll_height()
                {
                    load_more();
                }
            }
        >
            {move || {
                if loading.get() {
                    return view! {
                        <div class="audio-state-box" role="status">
                            <span class="audio-spinner is-large" aria-hidden="true"></span>
                            <p>"Loading artists\u{2026}"</p>
                        </div>
                    }.into_any();
                }
                let err = error.get();
                if !err.is_empty() {
                    return view! {
                        <div class="audio-state-box is-error" role="alert">
                            <span class="audio-state-icon is-error"><Icon name="alert"/></span>
                            <h2>"Could not load artists"</h2>
                            <p>{err}</p>
                            <button
                                type="button"
                                class="primary-button"
                                on:click=move |_| local_reload.update(|n| *n += 1)
                            >"Try again"</button>
                        </div>
                    }.into_any();
                }
                let list = items.get();
                if list.is_empty() {
                    return view! {
                        <div class="audio-state-box">
                            <span class="audio-state-icon"><Icon name="contacts"/></span>
                            <h2>{if query.with(|q| !q.trim().is_empty()) { "Nothing found" } else { "No artists yet" }}</h2>
                            <p>"Artists appear once music files with artist tags are indexed."</p>
                        </div>
                    }.into_any();
                }
                let lib_val = lib_sv.get_value();
                view! {
                    <div class="audio-artist-grid">
                        {list.into_iter().map(|ar| {
                            let name = ar.name.clone();
                            let lib_open = lib_val.clone();
                            let sub = format!(
                                "{} {} \u{00b7} {} {}",
                                ar.albums,
                                if ar.albums == 1 { "album" } else { "albums" },
                                ar.tracks,
                                if ar.tracks == 1 { "song" } else { "songs" }
                            );
                            view! {
                                <button
                                    type="button"
                                    class="audio-artist-card"
                                    on:click=move |_| on_navigate.run(AudioLocation {
                                        view: AudioView::Artist(name.clone()),
                                        library: lib_open.clone(),
                                    })
                                >
                                    <ArtistOrb art=ar.art name=ar.name.clone() />
                                    <strong class="audio-artist-name">{ar.name}</strong>
                                    <span class="audio-artist-sub num">{sub}</span>
                                </button>
                            }
                        }).collect_view()}
                    </div>
                    {move || (items.with(Vec::len) < total.get()).then(|| view! {
                        <div class="audio-load-more">
                            <button
                                type="button"
                                class="secondary-button"
                                disabled=move || loading_more.get()
                                on:click=move |_| load_more()
                            >
                                {move || if loading_more.get() { "Loading more\u{2026}" } else { "Load more" }}
                            </button>
                        </div>
                    })}
                }.into_any()
            }}
        </div>
    }
}

/// Sortable, paginated Songs table (never loads or renders all 50,000 tracks at once).
#[component]
pub fn SongsCatalog(
    initial_genre: String,
    library: String,
    reload_tick: RwSignal<u32>,
    on_navigate: Callback<AudioLocation>,
    on_edit_tags: Callback<Vec<String>>,
    on_add_to_playlist: Callback<Vec<String>>,
) -> impl IntoView {
    let player = use_player();
    let lib_sv = StoredValue::new(library.clone());
    let is_shared = !library.is_empty();

    let query = RwSignal::new(String::new());
    let genre = RwSignal::new(initial_genre);
    let sort = RwSignal::new("name");
    let items: RwSignal<Vec<AudioItem>> = RwSignal::new(Vec::new());
    let total = RwSignal::new(0usize);
    let loading = RwSignal::new(true);
    let loading_more = RwSignal::new(false);
    let error = RwSignal::new(String::new());
    let req_seq = RwSignal::new(0u32);
    let local_reload = RwSignal::new(0u32);
    let selected: RwSignal<HashSet<String>> = RwSignal::new(HashSet::new());
    let scroll_ref = NodeRef::<html::Div>::new();

    let build_url = move |offset: usize| {
        let mut qs = vec![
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
        format!("{API}/tracks?{}", qs.join("&"))
    };

    Effect::new(move |_| {
        let _ = reload_tick.get();
        let _ = local_reload.get();
        let _ = query.get();
        let _ = genre.get();
        let _ = sort.get();
        let seq = req_seq.get_untracked() + 1;
        req_seq.set(seq);
        loading.set(true);
        error.set(String::new());
        selected.set(HashSet::new());
        let url = build_url(0);
        spawn_local(async move {
            match api::get::<PagedItems>(&url).await {
                Ok(page) => {
                    if req_seq.try_get_untracked() == Some(seq) {
                        let _ = total.try_set(page.total);
                        let _ = items.try_set(page.items);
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
            "artist" => "Artist",
            "album" => "Album",
            "added" => "Recently added",
            "duration" => "Duration",
            "plays" => "Plays",
            _ => "Title",
        };
        format!("Sort: {name}")
    });

    let sort_actions = Callback::new(move |()| {
        let cur = sort.get_untracked();
        [
            ("name", "Title"),
            ("artist", "Artist"),
            ("album", "Album"),
            ("added", "Recently added"),
            ("duration", "Duration"),
            ("plays", "Plays"),
        ]
        .into_iter()
        .map(|(k, l)| {
            MenuAction::plain(l)
                .current(cur == k)
                .run(move || sort.set(k))
        })
        .collect()
    });

    let sel_count = Memo::new(move |_| selected.with(HashSet::len));

    view! {
        <div class="audio-sheet-head">
            <h1>"Songs"</h1>
            <span class="audio-count-pill num">{move || total.get()}</span>
            {move || (!genre.get().is_empty()).then(|| view! {
                <button
                    type="button"
                    class="audio-chip is-active"
                    aria-label=format!("Clear genre filter {}", genre.get())
                    on:click=move |_| genre.set(String::new())
                >
                    <span>{genre.get()}</span>
                    <Icon name="close"/>
                </button>
            })}
            <div class="audio-head-end">
                <div class="audio-search-box">
                    <Icon name="search"/>
                    <input
                        type="search"
                        aria-label="Filter songs"
                        placeholder="Filter songs"
                        prop:value=move || query.get()
                        on:input=move |ev| query.set(event_target_value(&ev))
                    />
                </div>
                <ActionMenu label=sort_label actions=sort_actions class="audio-sort-menu">
                    <Icon name="sort"/>
                    <span class="audio-sort-text">{move || sort_label.get()}</span>
                </ActionMenu>
            </div>
        </div>

        <Show when=move || { sel_count.get() > 0 }>
            <div class="audio-bulk-bar" role="region" aria-label="Selected songs">
                <strong class="num">{move || format!("{} selected", sel_count.get())}</strong>
                <button
                    type="button"
                    class="text-button"
                    on:click=move |_| {
                        let ids: Vec<String> = selected.get_untracked().into_iter().collect();
                        if !ids.is_empty() {
                            player.play_files(ids, None);
                        }
                    }
                >
                    <Icon name="play"/><span>"Play"</span>
                </button>
                <button
                    type="button"
                    class="text-button"
                    on:click=move |_| {
                        let ids: Vec<String> = selected.get_untracked().into_iter().collect();
                        if !ids.is_empty() {
                            player.enqueue(json!({ "source": "files", "ids": ids }), false);
                        }
                    }
                >
                    <Icon name="queue"/><span>"Add to queue"</span>
                </button>
                <button
                    type="button"
                    class="text-button"
                    on:click=move |_| {
                        let ids: Vec<String> = selected.get_untracked().into_iter().collect();
                        if !ids.is_empty() {
                            on_add_to_playlist.try_run(ids);
                        }
                    }
                >
                    <Icon name="plus"/><span>"Add to playlist"</span>
                </button>
                {(!is_shared).then(|| view! {
                    <button
                        type="button"
                        class="text-button"
                        on:click=move |_| {
                            let ids: Vec<String> = selected.get_untracked().into_iter().collect();
                            if !ids.is_empty() {
                                on_edit_tags.try_run(ids);
                            }
                        }
                    >
                        <Icon name="pencil"/><span>"Edit tags"</span>
                    </button>
                })}
                <button
                    type="button"
                    class="text-button audio-bulk-clear"
                    on:click=move |_| selected.set(HashSet::new())
                >"Clear"</button>
            </div>
        </Show>

        <div
            node_ref=scroll_ref
            class="audio-sheet-scroll"
            on:scroll=move |_| {
                if let Some(el) = scroll_ref.get_untracked()
                    && el.scroll_top() + el.client_height() + 400 >= el.scroll_height()
                {
                    load_more();
                }
            }
        >
            {move || {
                if loading.get() {
                    return view! {
                        <div class="audio-state-box" role="status">
                            <span class="audio-spinner is-large" aria-hidden="true"></span>
                            <p>"Loading songs\u{2026}"</p>
                        </div>
                    }.into_any();
                }
                let err = error.get();
                if !err.is_empty() {
                    return view! {
                        <div class="audio-state-box is-error" role="alert">
                            <span class="audio-state-icon is-error"><Icon name="alert"/></span>
                            <h2>"Could not load songs"</h2>
                            <p>{err}</p>
                            <button
                                type="button"
                                class="primary-button"
                                on:click=move |_| local_reload.update(|n| *n += 1)
                            >"Try again"</button>
                        </div>
                    }.into_any();
                }
                let list = items.get();
                if list.is_empty() {
                    return view! {
                        <div class="audio-state-box">
                            <span class="audio-state-icon"><Icon name="media"/></span>
                            <h2>{if !query.with(|q| q.trim().is_empty()) || !genre.with(String::is_empty) { "Nothing found" } else { "No songs yet" }}</h2>
                            <p>"Add music files in Files to browse and play songs here."</p>
                        </div>
                    }.into_any();
                }

                let lib_val = lib_sv.get_value();
                view! {
                    <div class="audio-table" role="table" aria-label="Songs">
                        <div class="audio-table-head" role="row">
                            <span role="columnheader" class="audio-col-sel">
                                {(!is_shared).then(|| view! {
                                    <span class="sr-only">"Select"</span>
                                })}
                            </span>
                            <span role="columnheader">
                                <button
                                    type="button"
                                    class=move || if sort.get() == "name" { "audio-th-btn is-sorted" } else { "audio-th-btn" }
                                    on:click=move |_| sort.set("name")
                                >"Title"</button>
                            </span>
                            <span role="columnheader" class="audio-hide-phone">
                                <button
                                    type="button"
                                    class=move || if sort.get() == "artist" { "audio-th-btn is-sorted" } else { "audio-th-btn" }
                                    on:click=move |_| sort.set("artist")
                                >"Artist"</button>
                            </span>
                            <span role="columnheader" class="audio-hide-phone">
                                <button
                                    type="button"
                                    class=move || if sort.get() == "album" { "audio-th-btn is-sorted" } else { "audio-th-btn" }
                                    on:click=move |_| sort.set("album")
                                >"Album"</button>
                            </span>
                            <span role="columnheader" class="audio-hide-phone">"Format"</span>
                            <span role="columnheader" class="audio-col-dur">
                                <button
                                    type="button"
                                    class=move || if sort.get() == "duration" { "audio-th-btn is-sorted" } else { "audio-th-btn" }
                                    on:click=move |_| sort.set("duration")
                                >"Time"</button>
                            </span>
                            <span role="columnheader" class="audio-col-act"><span class="sr-only">"Actions"</span></span>
                        </div>

                        {list.into_iter().enumerate().map(|(idx, tr)| {
                            let id = tr.id.clone();
                            let id_chk = id.clone();
                            let id_play = id.clone();
                            let id_cur = id.clone();
                            let title_id = tr.title_id.clone();
                            let title_id_menu = title_id.clone();
                            let lib_play = lib_val.clone();
                            let lib_open = lib_val.clone();
                            let lib_menu = lib_val.clone();
                            let unreadable = tr.unreadable();
                            let shared_item = tr.shared;
                            let fmt = format_codec(&tr.container, &tr.audio);
                            let is_playing = Memo::new(move |_| {
                                player.current.with(|c| c.as_ref().is_some_and(|t| t.id == id_cur))
                            });
                            let tr_title = tr.title.clone();
                            let tr_artist = tr.artist.clone();
                            let tr_album = tr.album.clone();
                            let genre_now = genre.get_untracked();

                            let actions = Callback::new(move |()| {
                                let id1 = id.clone();
                                let id2 = id.clone();
                                let id3 = id.clone();
                                let id4 = id.clone();
                                let id5 = id.clone();
                                let tid = title_id_menu.clone();
                                let lib_m = lib_menu.clone();
                                let mut out = Vec::new();
                                if !unreadable {
                                    out.push(MenuAction::new("Play", "play").run(move || {
                                        player.play_files(vec![id1.clone()], Some(id1.clone()));
                                    }));
                                    out.push(MenuAction::new("Play next", "skipNext").run(move || {
                                        player.enqueue(json!({ "source": "files", "ids": [id2.clone()] }), true);
                                    }));
                                    out.push(MenuAction::new("Add to queue", "queue").run(move || {
                                        player.enqueue(json!({ "source": "files", "ids": [id3.clone()] }), false);
                                    }));
                                }
                                out.push(MenuAction::new("Add to playlist", "plus").run(move || {
                                    on_add_to_playlist.try_run(vec![id4.clone()]);
                                }));
                                if !tid.is_empty() {
                                    out.push(MenuAction::new("Open album", "media").run(move || {
                                        on_navigate.run(AudioLocation {
                                            view: AudioView::Title(tid.clone()),
                                            library: lib_m.clone(),
                                        });
                                    }));
                                }
                                if !shared_item {
                                    out.push(
                                        MenuAction::new("Edit tags", "pencil")
                                            .separator()
                                            .run(move || {
                                                on_edit_tags.try_run(vec![id5.clone()]);
                                            }),
                                    );
                                }
                                out
                            });

                            let is_checked = Memo::new(move |_| selected.with(|s| s.contains(&id_chk)));
                            let id_toggle = tr.id.clone();
                            view! {
                                <div
                                    role="row"
                                    class=move || {
                                        let mut cls = String::from("audio-table-row");
                                        if is_playing.get() {
                                            cls.push_str(" is-playing");
                                        }
                                        if unreadable {
                                            cls.push_str(" is-unreadable");
                                        }
                                        cls
                                    }
                                >
                                    <span role="cell" class="audio-col-sel">
                                        {if !shared_item {
                                            view! {
                                                <input
                                                    type="checkbox"
                                                    aria-label=format!("Select {tr_title}")
                                                    prop:checked=move || is_checked.get()
                                                    on:change=move |_| {
                                                        selected.update(|s| {
                                                            if !s.remove(&id_toggle) {
                                                                s.insert(id_toggle.clone());
                                                            }
                                                        });
                                                    }
                                                />
                                            }.into_any()
                                        } else {
                                            view! { <span class="num audio-muted">{idx + 1}</span> }.into_any()
                                        }}
                                    </span>
                                    <span role="cell" class="audio-cell-title">
                                        <button
                                            type="button"
                                            class="audio-row-play-btn"
                                            disabled=unreadable
                                            on:click=move |_| {
                                                let src = if !genre_now.is_empty() {
                                                    format!("genre:{genre_now}")
                                                } else {
                                                    "tracks".to_owned()
                                                };
                                                player.play_source(&src, &lib_play, Some(id_play.clone()), false);
                                            }
                                        >
                                            {move || is_playing.get().then(|| view! {
                                                <span class="audio-playing-ic" aria-hidden="true"><Icon name="speaker"/></span>
                                            })}
                                            <span class="audio-row-title-stack">
                                                <strong>{tr_title.clone()}</strong>
                                                <small class="audio-show-phone">
                                                    {if tr_artist.is_empty() { tr_album.clone() } else { tr_artist.clone() }}
                                                </small>
                                            </span>
                                        </button>
                                    </span>
                                    <span role="cell" class="audio-muted audio-hide-phone">{tr_artist}</span>
                                    <span role="cell" class="audio-hide-phone">
                                        {if !title_id.is_empty() {
                                            view! {
                                                <button
                                                    type="button"
                                                    class="audio-inline-link"
                                                    on:click=move |_| on_navigate.run(AudioLocation {
                                                        view: AudioView::Title(title_id.clone()),
                                                        library: lib_open.clone(),
                                                    })
                                                >{tr_album}</button>
                                            }.into_any()
                                        } else {
                                            view! { <span class="audio-muted">{tr_album}</span> }.into_any()
                                        }}
                                    </span>
                                    <span role="cell" class="audio-hide-phone">
                                        {if unreadable {
                                            view! { <span class="audio-pill is-err">"Unreadable"</span> }.into_any()
                                        } else if !fmt.is_empty() {
                                            view! { <span class="audio-pill">{fmt}</span> }.into_any()
                                        } else {
                                            ().into_any()
                                        }}
                                    </span>
                                    <span role="cell" class="audio-col-dur num audio-muted">
                                        {if unreadable { "Error".to_owned() } else { format_duration(tr.duration) }}
                                    </span>
                                    <span role="cell" class="audio-col-act">
                                        <ActionMenu
                                            label=format!("Actions for {}", tr.title)
                                            actions=actions
                                        >
                                            <Icon name="more"/>
                                        </ActionMenu>
                                    </span>
                                </div>
                            }
                        }).collect_view()}
                    </div>
                    {move || (items.with(Vec::len) < total.get()).then(|| view! {
                        <div class="audio-load-more">
                            <button
                                type="button"
                                class="secondary-button"
                                disabled=move || loading_more.get()
                                on:click=move |_| load_more()
                            >
                                {move || if loading_more.get() { "Loading more\u{2026}" } else { "Load more" }}
                            </button>
                        </div>
                    })}
                }.into_any()
            }}
        </div>
    }
}

/// Genres grid: click a genre to browse its songs, or play directly.
#[component]
pub fn GenresCatalog(
    library: String,
    reload_tick: RwSignal<u32>,
    on_navigate: Callback<AudioLocation>,
) -> impl IntoView {
    let player = use_player();
    let lib_sv = StoredValue::new(library);
    let genres: RwSignal<Vec<GenreRow>> = RwSignal::new(Vec::new());
    let loading = RwSignal::new(true);
    let error = RwSignal::new(String::new());
    let local_reload = RwSignal::new(0u32);

    Effect::new(move |_| {
        let _ = reload_tick.get();
        let _ = local_reload.get();
        loading.set(true);
        error.set(String::new());
        let lib = lib_sv.get_value();
        let url = if lib.is_empty() {
            format!("{API}/genres")
        } else {
            format!("{API}/genres?library={}", encode_uri_component(&lib))
        };
        spawn_local(async move {
            match api::get::<GenresResponse>(&url).await {
                Ok(resp) => {
                    let _ = genres.try_set(resp.genres);
                    let _ = loading.try_set(false);
                }
                Err(e) => {
                    let _ = error.try_set(e.message);
                    let _ = loading.try_set(false);
                }
            }
        });
    });

    view! {
        <div class="audio-sheet-head">
            <h1>"Genres"</h1>
            <span class="audio-count-pill num">{move || genres.with(Vec::len)}</span>
        </div>
        <div class="audio-sheet-scroll">
            {move || {
                if loading.get() {
                    return view! {
                        <div class="audio-state-box" role="status">
                            <span class="audio-spinner is-large" aria-hidden="true"></span>
                            <p>"Loading genres\u{2026}"</p>
                        </div>
                    }.into_any();
                }
                let err = error.get();
                if !err.is_empty() {
                    return view! {
                        <div class="audio-state-box is-error" role="alert">
                            <span class="audio-state-icon is-error"><Icon name="alert"/></span>
                            <h2>"Could not load genres"</h2>
                            <p>{err}</p>
                            <button
                                type="button"
                                class="primary-button"
                                on:click=move |_| local_reload.update(|n| *n += 1)
                            >"Try again"</button>
                        </div>
                    }.into_any();
                }
                let list = genres.get();
                if list.is_empty() {
                    return view! {
                        <div class="audio-state-box">
                            <span class="audio-state-icon"><Icon name="headphones"/></span>
                            <h2>"No genres yet"</h2>
                            <p>"Genres come from the embedded genre tags of your music files."</p>
                        </div>
                    }.into_any();
                }
                let lib_val = lib_sv.get_value();
                view! {
                    <div class="audio-genre-grid">
                        {list.into_iter().map(|g| {
                            let name = g.name.clone();
                            let name_play = name.clone();
                            let lib_open = lib_val.clone();
                            let lib_play = lib_val.clone();
                            let sub = format!(
                                "{} {} \u{00b7} {}",
                                g.tracks,
                                if g.tracks == 1 { "song" } else { "songs" },
                                format_long_duration(g.duration)
                            );
                            view! {
                                <div class="audio-genre-card">
                                    <button
                                        type="button"
                                        class="audio-genre-open"
                                        on:click=move |_| on_navigate.run(AudioLocation {
                                            view: AudioView::Songs { genre: name.clone() },
                                            library: lib_open.clone(),
                                        })
                                    >
                                        <strong>{g.name}</strong>
                                        <span class="num">{sub}</span>
                                    </button>
                                    <button
                                        type="button"
                                        class="audio-genre-play"
                                        aria-label=format!("Play {name_play}")
                                        on:click=move |_| {
                                            player.play_source(&format!("genre:{name_play}"), &lib_play, None, false);
                                        }
                                    >
                                        <Icon name="play"/>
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

/// Recordings list grouped by folder with resume progress and folder filter chips.
#[component]
pub fn RecordingsCatalog(
    library: String,
    overview: RwSignal<Option<AudioOverview>>,
    reload_tick: RwSignal<u32>,
    on_edit_tags: Callback<Vec<String>>,
    on_add_to_playlist: Callback<Vec<String>>,
    on_open_settings: Callback<()>,
) -> impl IntoView {
    let player = use_player();
    let lib_sv = StoredValue::new(library);
    let folder: RwSignal<Option<String>> = RwSignal::new(None);
    let query = RwSignal::new(String::new());
    let sort = RwSignal::new("modified");

    let items: RwSignal<Vec<AudioItem>> = RwSignal::new(Vec::new());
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
            "section=recordings".to_owned(),
            format!("offset={offset}"),
            format!("limit={PAGE_SIZE}"),
            format!("sort={}", sort.get_untracked()),
        ];
        let lib = lib_sv.get_value();
        if !lib.is_empty() {
            qs.push(format!("library={}", encode_uri_component(&lib)));
        }
        if let Some(f) = folder.get_untracked() {
            qs.push(format!("folder={}", encode_uri_component(&f)));
        }
        let q = query.get_untracked();
        if !q.trim().is_empty() {
            qs.push(format!("query={}", encode_uri_component(q.trim())));
        }
        format!("{API}/files?{}", qs.join("&"))
    };

    Effect::new(move |_| {
        let _ = reload_tick.get();
        let _ = local_reload.get();
        let _ = folder.get();
        let _ = query.get();
        let _ = sort.get();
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
            "name" => "Name",
            "added" => "Recently added",
            _ => "Modified",
        };
        format!("Sort: {name}")
    });

    let sort_actions = Callback::new(move |()| {
        let cur = sort.get_untracked();
        [
            ("modified", "Modified"),
            ("added", "Recently added"),
            ("name", "Name"),
        ]
        .into_iter()
        .map(|(k, l)| {
            MenuAction::plain(l)
                .current(cur == k)
                .run(move || sort.set(k))
        })
        .collect()
    });

    view! {
        <div class="audio-sheet-head">
            <h1>"Recordings"</h1>
            <span class="audio-count-pill num">{move || total.get()}</span>
            <div class="audio-head-end">
                <div class="audio-search-box">
                    <Icon name="search"/>
                    <input
                        type="search"
                        aria-label="Filter recordings"
                        placeholder="Filter recordings"
                        prop:value=move || query.get()
                        on:input=move |ev| query.set(event_target_value(&ev))
                    />
                </div>
                <ActionMenu label=sort_label actions=sort_actions class="audio-sort-menu">
                    <Icon name="sort"/>
                    <span class="audio-sort-text">{move || sort_label.get()}</span>
                </ActionMenu>
            </div>
        </div>

        <Show when=move || { folders.with(|f| f.len() > 1) }>
            <div class="audio-subbar">
                <div class="audio-filter-chips" role="group" aria-label="Folders">
                    <button
                        type="button"
                        class=move || if folder.get().is_none() { "audio-chip is-active" } else { "audio-chip" }
                        on:click=move |_| folder.set(None)
                    >"All folders"</button>
                    {move || {
                        let mut list: Vec<(String, u64)> = folders.get().into_iter().collect();
                        list.sort_by(|a, b| a.0.cmp(&b.0));
                        list.into_iter().map(|(path, count)| {
                            let label = if path.is_empty() { "Top folder".to_owned() } else { path.clone() };
                            let path_cmp = path.clone();
                            let path_set = path.clone();
                            view! {
                                <button
                                    type="button"
                                    class=move || if folder.get().as_deref() == Some(path_cmp.as_str()) { "audio-chip is-active" } else { "audio-chip" }
                                    on:click=move |_| folder.set(Some(path_set.clone()))
                                >
                                    <span>{label}</span>
                                    <span class="audio-chip-count num">{count}</span>
                                </button>
                            }
                        }).collect_view()
                    }}
                </div>
            </div>
        </Show>

        <div
            node_ref=scroll_ref
            class="audio-sheet-scroll"
            on:scroll=move |_| {
                if let Some(el) = scroll_ref.get_untracked()
                    && el.scroll_top() + el.client_height() + 360 >= el.scroll_height()
                {
                    load_more();
                }
            }
        >
            {move || {
                if loading.get() {
                    return view! {
                        <div class="audio-state-box" role="status">
                            <span class="audio-spinner is-large" aria-hidden="true"></span>
                            <p>"Loading recordings\u{2026}"</p>
                        </div>
                    }.into_any();
                }
                let err = error.get();
                if !err.is_empty() {
                    return view! {
                        <div class="audio-state-box is-error" role="alert">
                            <span class="audio-state-icon is-error"><Icon name="alert"/></span>
                            <h2>"Could not load recordings"</h2>
                            <p>{err}</p>
                            <button
                                type="button"
                                class="primary-button"
                                on:click=move |_| local_reload.update(|n| *n += 1)
                            >"Try again"</button>
                        </div>
                    }.into_any();
                }
                let list = items.get();
                if list.is_empty() {
                    let dir = overview
                        .with(|ov| ov.as_ref().map(|o| section_folder_path(o, "recordings", DEFAULT_RECORDINGS_FOLDER).to_owned()))
                        .unwrap_or_else(|| DEFAULT_RECORDINGS_FOLDER.to_owned());
                    return view! {
                        <div class="audio-state-box">
                            <span class="audio-state-icon"><Icon name="mic"/></span>
                            <h2>{if !query.with(|q| q.trim().is_empty()) { "Nothing found" } else { "No recordings yet" }}</h2>
                            <p>
                                "Voice memos and loose recordings in "
                                <code class="mono">{dir}</code>
                                " appear here with saved playback position."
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

                // Group by folder path for clean folder sections.
                let mut grouped: Vec<(String, Vec<AudioItem>)> = Vec::new();
                for item in list {
                    if let Some(last) = grouped.last_mut().filter(|(f, _)| *f == item.folder) {
                        last.1.push(item);
                    } else {
                        grouped.push((item.folder.clone(), vec![item]));
                    }
                }
                let show_headers = grouped.len() > 1 || grouped.first().is_some_and(|(f, _)| !f.is_empty());

                view! {
                    <div class="audio-rec-groups">
                        {grouped.into_iter().map(|(folder_name, rows)| {
                            let group_ids: Vec<String> = rows
                                .iter()
                                .filter(|r| !r.unreadable())
                                .map(|r| r.id.clone())
                                .collect();
                            view! {
                                <section class="audio-rec-group">
                                    {show_headers.then(|| view! {
                                        <h2 class="audio-folder-heading">
                                            <Icon name="folder"/>
                                            <span>{if folder_name.is_empty() { "Recordings".to_owned() } else { folder_name }}</span>
                                        </h2>
                                    })}
                                    <div class="audio-rec-list">
                                        {rows.into_iter().map(|rec| {
                                            let id = rec.id.clone();
                                            let id_play = id.clone();
                                            let id_cur = id.clone();
                                            let ids_all = group_ids.clone();
                                            let unreadable = rec.unreadable();
                                            let shared_item = rec.shared;
                                            let fmt = format_codec(&rec.container, &rec.audio);
                                            let pos = rec.state.as_ref().map_or(0.0, |s| s.position);
                                            let finished = rec.state.as_ref().is_some_and(|s| s.finished);
                                            let pct = if rec.duration > 0.0 {
                                                (pos / rec.duration).clamp(0.0, 1.0)
                                            } else {
                                                0.0
                                            };
                                            let is_playing = Memo::new(move |_| {
                                                player.current.with(|c| c.as_ref().is_some_and(|t| t.id == id_cur))
                                            });
                                            let actions = Callback::new(move |()| {
                                                let id1 = id.clone();
                                                let id2 = id.clone();
                                                let id3 = id.clone();
                                                let id4 = id.clone();
                                                let id5 = id.clone();
                                                let mut out = Vec::new();
                                                if !unreadable {
                                                    out.push(MenuAction::new("Play", "play").run(move || {
                                                        player.play_files(vec![id1.clone()], Some(id1.clone()));
                                                    }));
                                                    out.push(MenuAction::new("Play next", "skipNext").run(move || {
                                                        player.enqueue(json!({ "source": "files", "ids": [id2.clone()] }), true);
                                                    }));
                                                    out.push(MenuAction::new("Add to queue", "queue").run(move || {
                                                        player.enqueue(json!({ "source": "files", "ids": [id3.clone()] }), false);
                                                    }));
                                                }
                                                out.push(MenuAction::new("Add to playlist", "plus").run(move || {
                                                    on_add_to_playlist.try_run(vec![id4.clone()]);
                                                }));
                                                if !shared_item {
                                                    out.push(
                                                        MenuAction::new("Edit tags", "pencil")
                                                            .separator()
                                                            .run(move || {
                                                                on_edit_tags.try_run(vec![id5.clone()]);
                                                            }),
                                                    );
                                                }
                                                out
                                            });
                                            view! {
                                                <div class=move || {
                                                    let mut cls = String::from("audio-rec-row");
                                                    if is_playing.get() {
                                                        cls.push_str(" is-playing");
                                                    }
                                                    if unreadable {
                                                        cls.push_str(" is-unreadable");
                                                    }
                                                    cls
                                                }>
                                                    <button
                                                        type="button"
                                                        class="audio-rec-play"
                                                        disabled=unreadable
                                                        aria-label=format!("Play {}", rec.title)
                                                        on:click=move |_| {
                                                            player.play_files(ids_all.clone(), Some(id_play.clone()));
                                                        }
                                                    >
                                                        <Icon name=Signal::derive(move || if is_playing.get() && player.playing.get() { "pause" } else { "play" })/>
                                                    </button>
                                                    <div class="audio-rec-meta">
                                                        <div class="audio-rec-title-line">
                                                            <strong>{rec.title.clone()}</strong>
                                                            {finished.then(|| view! {
                                                                <span class="audio-pill is-ok">"Finished"</span>
                                                            })}
                                                            {if unreadable {
                                                                view! { <span class="audio-pill is-err">"Unreadable"</span> }.into_any()
                                                            } else if !fmt.is_empty() {
                                                                view! { <span class="audio-pill">{fmt}</span> }.into_any()
                                                            } else {
                                                                ().into_any()
                                                            }}
                                                        </div>
                                                        <div class="audio-rec-sub num">
                                                            {if pos > 0.0 && !finished {
                                                                format!("Resume {} / {}", format_duration(pos), format_duration(rec.duration))
                                                            } else {
                                                                format_duration(rec.duration)
                                                            }}
                                                        </div>
                                                        {(pos > 0.0 && !finished).then(|| view! {
                                                            <progress class="audio-rec-progress" value=pct max="1" aria-hidden="true"/>
                                                        })}
                                                    </div>
                                                    <ActionMenu label=format!("Actions for {}", rec.title) actions=actions>
                                                        <Icon name="more"/>
                                                    </ActionMenu>
                                                </div>
                                            }
                                        }).collect_view()}
                                    </div>
                                </section>
                            }
                        }).collect_view()}
                    </div>
                    {move || (items.with(Vec::len) < total.get()).then(|| view! {
                        <div class="audio-load-more">
                            <button
                                type="button"
                                class="secondary-button"
                                disabled=move || loading_more.get()
                                on:click=move |_| load_more()
                            >
                                {move || if loading_more.get() { "Loading more\u{2026}" } else { "Load more" }}
                            </button>
                        </div>
                    })}
                }.into_any()
            }}
        </div>
    }
}

/// Playlists hub listing the viewer's playlists.
#[component]
pub fn PlaylistsCatalog(
    overview: RwSignal<Option<AudioOverview>>,
    on_navigate: Callback<AudioLocation>,
    on_new_playlist: Callback<()>,
) -> impl IntoView {
    let player = use_player();

    view! {
        <div class="audio-sheet-head">
            <h1>"Playlists"</h1>
            <span class="audio-count-pill num">
                {move || overview.with(|ov| ov.as_ref().map_or(0, |o| o.lists.len()))}
            </span>
            <div class="audio-head-end">
                <button
                    type="button"
                    class="primary-button audio-sm-btn"
                    on:click=move |_| { on_new_playlist.try_run(()); }
                >
                    <Icon name="plus"/>
                    <span>"New playlist"</span>
                </button>
            </div>
        </div>
        <div class="audio-sheet-scroll">
            {move || {
                let lists = overview.with(|ov| ov.as_ref().map(|o| o.lists.clone()).unwrap_or_default());
                if lists.is_empty() {
                    return view! {
                        <div class="audio-state-box">
                            <span class="audio-state-icon"><Icon name="queue"/></span>
                            <h2>"No playlists yet"</h2>
                            <p>"Create a playlist to collect songs, or save the active queue from the playback bar."</p>
                            <button
                                type="button"
                                class="primary-button"
                                on:click=move |_| { on_new_playlist.try_run(()); }
                            >"New playlist"</button>
                        </div>
                    }.into_any();
                }
                view! {
                    <div class="audio-genre-grid">
                        {lists.into_iter().map(|pl| {
                            let id = pl.id.clone();
                            let id_play = id.clone();
                            let name = pl.name.clone();
                            let sub = format!(
                                "{} {}",
                                pl.count,
                                if pl.count == 1 { "track" } else { "tracks" }
                            );
                            view! {
                                <div class="audio-genre-card">
                                    <button
                                        type="button"
                                        class="audio-genre-open"
                                        on:click=move |_| on_navigate.run(AudioLocation {
                                            view: AudioView::Playlist(id.clone()),
                                            library: String::new(),
                                        })
                                    >
                                        <strong>{name.clone()}</strong>
                                        <span class="num">{sub}</span>
                                    </button>
                                    <button
                                        type="button"
                                        class="audio-genre-play"
                                        disabled={pl.count == 0}
                                        aria-label=format!("Play {name}")
                                        on:click=move |_| {
                                            player.play_source(&format!("list:{id_play}"), "", None, false);
                                        }
                                    >
                                        <Icon name="play"/>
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
