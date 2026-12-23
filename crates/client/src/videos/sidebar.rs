//! Videos sidebar (Variant B): create collection, Files folders, Watchlist, collections,
//! shared libraries, and library status card.

use leptos::prelude::*;

use super::model::{
    DEFAULT_HOME_FOLDER, DEFAULT_MOVIES_FOLDER, DEFAULT_SERIES_FOLDER, VideoOverview,
    VideosLocation, VideosView, section_folder_path,
};
use crate::icons::Icon;

#[component]
pub fn VideosSidebar(
    location: RwSignal<VideosLocation>,
    overview: RwSignal<Option<VideoOverview>>,
    on_navigate: Callback<VideosLocation>,
    on_new_collection: Callback<()>,
    on_open_settings: Callback<()>,
) -> impl IntoView {
    let is_own = move || location.with(|l| l.library.is_empty());

    let go = move |view: VideosView| {
        let lib = location.with_untracked(|l| l.library.clone());
        on_navigate.run(VideosLocation { view, library: lib });
    };

    let go_own = move |view: VideosView| {
        on_navigate.run(VideosLocation {
            view,
            library: String::new(),
        });
    };

    let folder_label = move |section: &'static str, fallback: &'static str| -> String {
        overview.with(|ov| {
            ov.as_ref()
                .map(|o| section_folder_path(o, section, fallback).to_owned())
                .unwrap_or_else(|| fallback.to_owned())
        })
    };

    let section_count = move |key: &'static str, is_title: bool| -> String {
        if !is_own() {
            return String::new();
        }
        overview.with(|ov| {
            let Some(ov) = ov.as_ref() else {
                return String::new();
            };
            let n = if is_title {
                ov.titles.get(key).copied().unwrap_or(0)
            } else {
                ov.counts.get(key).copied().unwrap_or(0)
            };
            if n > 0 { n.to_string() } else { String::new() }
        })
    };

    view! {
        <aside class="sidebar videos-sidebar" aria-label="Videos navigation">
            <button
                type="button"
                class="new-button ui-new"
                on:click=move |_| { on_new_collection.try_run(()); }
            >
                <Icon name="plus"/>
                <span>"New collection"</span>
            </button>

            <nav class="vid-side-scroll" aria-label="Videos folders and lists">
                <div class="vid-side-heading">"Folders in Files"</div>

                <button
                    type="button"
                    class=move || if location.get().view == VideosView::Movies { "nav-item active" } else { "nav-item" }
                    aria-current=move || (location.get().view == VideosView::Movies).then_some("page")
                    on:click=move |_| go(VideosView::Movies)
                >
                    <Icon name="folder"/>
                    <span class="vid-nav-label">{move || folder_label("movies", DEFAULT_MOVIES_FOLDER)}</span>
                    <span class="nav-count">{move || section_count("movie", true)}</span>
                </button>

                <button
                    type="button"
                    class=move || if location.get().view == VideosView::Series { "nav-item active" } else { "nav-item" }
                    aria-current=move || (location.get().view == VideosView::Series).then_some("page")
                    on:click=move |_| go(VideosView::Series)
                >
                    <Icon name="folder"/>
                    <span class="vid-nav-label">{move || folder_label("series", DEFAULT_SERIES_FOLDER)}</span>
                    <span class="nav-count">{move || section_count("series", true)}</span>
                </button>

                <button
                    type="button"
                    class=move || if location.get().view == VideosView::HomeVideos { "nav-item active" } else { "nav-item" }
                    aria-current=move || (location.get().view == VideosView::HomeVideos).then_some("page")
                    on:click=move |_| go(VideosView::HomeVideos)
                >
                    <Icon name="folder"/>
                    <span class="vid-nav-label">{move || folder_label("home", DEFAULT_HOME_FOLDER)}</span>
                    <span class="nav-count">{move || section_count("home", false)}</span>
                </button>

                <div class="vid-side-heading-row">
                    <span>"Collections"</span>
                    <button
                        type="button"
                        class="icon-button vid-side-add"
                        aria-label="New collection"
                        on:click=move |_| { on_new_collection.try_run(()); }
                    >
                        <Icon name="plus"/>
                    </button>
                </div>

                <button
                    type="button"
                    class=move || if is_own() && location.get().view == VideosView::Watchlist { "nav-item active" } else { "nav-item" }
                    aria-current=move || (is_own() && location.get().view == VideosView::Watchlist).then_some("page")
                    on:click=move |_| go_own(VideosView::Watchlist)
                >
                    <Icon name="bookmark"/>
                    <span class="vid-nav-label">"Watchlist"</span>
                    <span class="nav-count">
                        {move || overview.with(|ov| {
                            ov.as_ref()
                                .and_then(|o| o.watchlist())
                                .filter(|w| w.count > 0)
                                .map(|w| w.count.to_string())
                                .unwrap_or_default()
                        })}
                    </span>
                </button>

                {move || {
                    let unmatched = overview.with(|ov| ov.as_ref().map(|o| o.unmatched).unwrap_or(0));
                    let active = location.get().view == VideosView::Unmatched;
                    (unmatched > 0 || active).then(|| view! {
                        <button
                            type="button"
                            class=move || if location.get().view == VideosView::Unmatched { "nav-item active" } else { "nav-item" }
                            aria-current=move || (location.get().view == VideosView::Unmatched).then_some("page")
                            on:click=move |_| go_own(VideosView::Unmatched)
                        >
                            <Icon name="alert"/>
                            <span class="vid-nav-label">"Unmatched"</span>
                            {(unmatched > 0).then(|| view! {
                                <span class="vid-pill-warn num">{unmatched}</span>
                            })}
                        </button>
                    })
                }}

                <button
                    type="button"
                    class=move || if is_own() && location.get().view == VideosView::Collections { "nav-item active" } else { "nav-item" }
                    aria-current=move || (is_own() && location.get().view == VideosView::Collections).then_some("page")
                    on:click=move |_| go_own(VideosView::Collections)
                >
                    <Icon name="stack"/>
                    <span class="vid-nav-label">"All collections"</span>
                    <span class="nav-count">
                        {move || overview.with(|ov| {
                            ov.as_ref()
                                .map(|o| o.collections().len())
                                .filter(|&n| n > 0)
                                .map(|n| n.to_string())
                                .unwrap_or_default()
                        })}
                    </span>
                </button>

                {move || {
                    let lists = overview.with(|ov| ov.as_ref().map(|o| o.collections()).unwrap_or_default());
                    lists.into_iter().map(|col| {
                        let id = col.id.clone();
                        let id_cur = id.clone();
                        let id_go = id.clone();
                        view! {
                            <button
                                type="button"
                                class=move || if location.get().view == VideosView::List(id_cur.clone()) { "nav-item active" } else { "nav-item" }
                                aria-current=move || (location.get().view == VideosView::List(id.clone())).then_some("page")
                                on:click=move |_| go_own(VideosView::List(id_go.clone()))
                            >
                                <Icon name="stack"/>
                                <span class="vid-nav-label">{col.name}</span>
                                <span class="nav-count">{if col.count > 0 { col.count.to_string() } else { String::new() }}</span>
                            </button>
                        }
                    }).collect_view()
                }}

                {move || {
                    let libs = overview.with(|ov| ov.as_ref().map(|o| o.libraries.clone()).unwrap_or_default());
                    (!libs.is_empty()).then(|| view! {
                        <div class="vid-side-heading">"Shared with you"</div>
                        {(!is_own()).then(|| view! {
                            <button
                                type="button"
                                class="nav-item"
                                on:click=move |_| go_own(VideosView::Home)
                            >
                                <Icon name="back"/>
                                <span class="vid-nav-label">"Your library"</span>
                            </button>
                        })}
                        {libs.into_iter().map(|lib| {
                            let id = lib.id.clone();
                            let id_cur = id.clone();
                            let id_go = id.clone();
                            let first_view = if lib.sections.iter().any(|s| s == "movies") {
                                VideosView::Movies
                            } else if lib.sections.iter().any(|s| s == "series") {
                                VideosView::Series
                            } else {
                                VideosView::HomeVideos
                            };
                            view! {
                                <button
                                    type="button"
                                    class=move || if location.get().library == id_cur { "nav-item active" } else { "nav-item" }
                                    on:click=move |_| on_navigate.run(VideosLocation {
                                        view: first_view.clone(),
                                        library: id_go.clone(),
                                    })
                                >
                                    <Icon name="contacts"/>
                                    <span class="vid-nav-label">{lib.name}</span>
                                    <span class="vid-ro-badge">"Read-only"</span>
                                </button>
                            }
                        }).collect_view()}
                    })
                }}
            </nav>

            {move || overview.get().map(|ov| view! {
                <div class="vid-side-card">
                    <div class="vid-side-card-row">
                        <strong>"Library"</strong>
                        <span class="num">{if ov.files == 1 { "1 video".into() } else { format!("{} videos", ov.files) }}</span>
                    </div>
                    {if ov.indexing {
                        view! {
                            <div class="vid-side-indexing" role="status">
                                <span class="vid-spinner" aria-hidden="true"></span>
                                <span>"Indexing folders\u{2026}"</span>
                            </div>
                        }.into_any()
                    } else {
                        let meta_label = if ov.online.video { "Local + TMDB" } else { "Local only" };
                        view! {
                            <div class="vid-side-card-row vid-side-sub">
                                <span>{meta_label}</span>
                                <button
                                    type="button"
                                    class="vid-side-link"
                                    on:click=move |_| { on_open_settings.try_run(()); }
                                >"Settings"</button>
                            </div>
                        }.into_any()
                    }}
                </div>
            })}
        </aside>
    }
}
