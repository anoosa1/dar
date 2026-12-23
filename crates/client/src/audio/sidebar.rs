//! Audio sidebar: primary views, spoken views, playlists, shared libraries, and index card.

use leptos::prelude::*;

use super::model::{AudioLocation, AudioOverview, AudioView};
use crate::icons::Icon;

#[component]
pub fn AudioSidebar(
    location: RwSignal<AudioLocation>,
    overview: RwSignal<Option<AudioOverview>>,
    on_navigate: Callback<AudioLocation>,
    on_new_playlist: Callback<()>,
) -> impl IntoView {
    let is_own = move || location.with(|l| l.library.is_empty());

    let go = move |view: AudioView| {
        let lib = location.with_untracked(|l| l.library.clone());
        on_navigate.run(AudioLocation { view, library: lib });
    };

    let go_own = move |view: AudioView| {
        on_navigate.run(AudioLocation {
            view,
            library: String::new(),
        });
    };

    let nav_count = move |key: &'static str, is_title: bool| -> String {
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
        <aside class="sidebar audio-sidebar" aria-label="Audio navigation">
            <button
                type="button"
                class="new-button ui-new"
                on:click=move |_| { on_new_playlist.try_run(()); }
            >
                <Icon name="plus"/>
                <span>"New playlist"</span>
            </button>

            <nav class="audio-side-scroll" aria-label="Audio sections">
                <button
                    type="button"
                    class=move || if is_own() && location.get().view == AudioView::Home { "nav-item active" } else { "nav-item" }
                    aria-current=move || (is_own() && location.get().view == AudioView::Home).then_some("page")
                    on:click=move |_| go_own(AudioView::Home)
                >
                    <Icon name="home"/>
                    <span class="audio-nav-label">"Home"</span>
                </button>

                <div class="audio-side-heading">"Library"</div>

                <button
                    type="button"
                    class=move || if location.get().view == AudioView::Albums { "nav-item active" } else { "nav-item" }
                    aria-current=move || (location.get().view == AudioView::Albums).then_some("page")
                    on:click=move |_| go(AudioView::Albums)
                >
                    <Icon name="media"/>
                    <span class="audio-nav-label">"Albums"</span>
                    <span class="nav-count">{move || nav_count("album", true)}</span>
                </button>

                <button
                    type="button"
                    class=move || if location.get().view == AudioView::Artists { "nav-item active" } else { "nav-item" }
                    aria-current=move || (location.get().view == AudioView::Artists).then_some("page")
                    on:click=move |_| go(AudioView::Artists)
                >
                    <Icon name="contacts"/>
                    <span class="audio-nav-label">"Artists"</span>
                </button>

                <button
                    type="button"
                    class=move || if matches!(location.get().view, AudioView::Songs { .. }) { "nav-item active" } else { "nav-item" }
                    aria-current=move || matches!(location.get().view, AudioView::Songs { .. }).then_some("page")
                    on:click=move |_| go(AudioView::Songs { genre: String::new() })
                >
                    <Icon name="list"/>
                    <span class="audio-nav-label">"Songs"</span>
                    <span class="nav-count">{move || nav_count("music", false)}</span>
                </button>

                <button
                    type="button"
                    class=move || if location.get().view == AudioView::Genres { "nav-item active" } else { "nav-item" }
                    aria-current=move || (location.get().view == AudioView::Genres).then_some("page")
                    on:click=move |_| go(AudioView::Genres)
                >
                    <Icon name="headphones"/>
                    <span class="audio-nav-label">"Genres"</span>
                </button>

                <div class="audio-side-heading">"Spoken"</div>

                <button
                    type="button"
                    class=move || if location.get().view == AudioView::Audiobooks { "nav-item active" } else { "nav-item" }
                    aria-current=move || (location.get().view == AudioView::Audiobooks).then_some("page")
                    on:click=move |_| go(AudioView::Audiobooks)
                >
                    <Icon name="book"/>
                    <span class="audio-nav-label">"Audiobooks"</span>
                    <span class="nav-count">{move || nav_count("audiobook", true)}</span>
                </button>

                <button
                    type="button"
                    class=move || if location.get().view == AudioView::Recordings { "nav-item active" } else { "nav-item" }
                    aria-current=move || (location.get().view == AudioView::Recordings).then_some("page")
                    on:click=move |_| go(AudioView::Recordings)
                >
                    <Icon name="mic"/>
                    <span class="audio-nav-label">"Recordings"</span>
                    <span class="nav-count">{move || nav_count("recordings", false)}</span>
                </button>

                <button
                    type="button"
                    class=move || if location.get().view == AudioView::Podcasts { "nav-item active" } else { "nav-item" }
                    aria-current=move || (location.get().view == AudioView::Podcasts).then_some("page")
                    on:click=move |_| go(AudioView::Podcasts)
                >
                    <Icon name="rss"/>
                    <span class="audio-nav-label">"Podcasts"</span>
                    <span class="nav-count">{move || nav_count("podcast", true)}</span>
                </button>

                <div class="audio-side-heading-row">
                    <span>"Playlists"</span>
                    <button
                        type="button"
                        class="icon-button audio-side-add"
                        aria-label="New playlist"
                        on:click=move |_| { on_new_playlist.try_run(()); }
                    >
                        <Icon name="plus"/>
                    </button>
                </div>

                <button
                    type="button"
                    class=move || if location.get().view == AudioView::Playlists { "nav-item active" } else { "nav-item" }
                    aria-current=move || (location.get().view == AudioView::Playlists).then_some("page")
                    on:click=move |_| go_own(AudioView::Playlists)
                >
                    <Icon name="queue"/>
                    <span class="audio-nav-label">"All playlists"</span>
                    <span class="nav-count">
                        {move || overview.with(|ov| ov.as_ref().map(|o| o.lists.len()).filter(|&n| n > 0).map(|n| n.to_string()).unwrap_or_default())}
                    </span>
                </button>

                {move || {
                    let lists = overview.with(|ov| ov.as_ref().map(|o| o.lists.clone()).unwrap_or_default());
                    lists.into_iter().map(|pl| {
                        let id = pl.id.clone();
                        let id_cur = id.clone();
                        let id_go = id.clone();
                        view! {
                            <button
                                type="button"
                                class=move || if location.get().view == AudioView::Playlist(id_cur.clone()) { "nav-item active" } else { "nav-item" }
                                aria-current=move || (location.get().view == AudioView::Playlist(id.clone())).then_some("page")
                                on:click=move |_| go_own(AudioView::Playlist(id_go.clone()))
                            >
                                <Icon name="list"/>
                                <span class="audio-nav-label">{pl.name}</span>
                                <span class="nav-count">{if pl.count > 0 { pl.count.to_string() } else { String::new() }}</span>
                            </button>
                        }
                    }).collect_view()
                }}

                {move || {
                    let libs = overview.with(|ov| ov.as_ref().map(|o| o.libraries.clone()).unwrap_or_default());
                    (!libs.is_empty()).then(|| view! {
                        <div class="audio-side-heading">"Shared with you"</div>
                        {(!is_own()).then(|| view! {
                            <button
                                type="button"
                                class="nav-item"
                                on:click=move |_| go_own(AudioView::Home)
                            >
                                <Icon name="back"/>
                                <span class="audio-nav-label">"Your library"</span>
                            </button>
                        })}
                        {libs.into_iter().map(|lib| {
                            let id = lib.id.clone();
                            let id_cur = id.clone();
                            let id_go = id.clone();
                            let first_view = if lib.sections.iter().any(|s| s == "music") {
                                AudioView::Albums
                            } else if lib.sections.iter().any(|s| s == "audiobooks") {
                                AudioView::Audiobooks
                            } else if lib.sections.iter().any(|s| s == "recordings") {
                                AudioView::Recordings
                            } else {
                                AudioView::Podcasts
                            };
                            view! {
                                <button
                                    type="button"
                                    class=move || if location.get().library == id_cur { "nav-item active" } else { "nav-item" }
                                    on:click=move |_| on_navigate.run(AudioLocation {
                                        view: first_view.clone(),
                                        library: id_go.clone(),
                                    })
                                >
                                    <Icon name="contacts"/>
                                    <span class="audio-nav-label">{lib.name}</span>
                                    <span class="audio-ro-badge">"Read-only"</span>
                                </button>
                            }
                        }).collect_view()}
                    })
                }}
            </nav>

            {move || overview.get().map(|ov| view! {
                <div class="audio-side-card">
                    <div class="audio-side-card-row">
                        <strong>"Audio index"</strong>
                        <span class="num">{format!("{} files", ov.files)}</span>
                    </div>
                    {if ov.indexing {
                        view! {
                            <div class="audio-side-indexing" role="status">
                                <span class="audio-spinner" aria-hidden="true"></span>
                                <span>"Indexing folders\u{2026}"</span>
                            </div>
                        }.into_any()
                    } else {
                        view! {
                            <div class="audio-side-sub">"Local tags and sidecars"</div>
                        }.into_any()
                    }}
                </div>
            })}
        </aside>
    }
}
