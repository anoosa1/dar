//! Audio workspace coordinator: routing, overview loading, dialogs, tag editor, and settings.

use leptos::prelude::*;
use leptos::task::spawn_local;
use serde_json::json;
use wasm_bindgen::{JsCast, JsValue};

use super::catalog::{
    ArtistsCatalog, GenresCatalog, PlaylistsCatalog, RecordingsCatalog, SongsCatalog, TitlesCatalog,
};
use super::detail::{ArtistDetailPage, PlaylistDetailPage, TitleDetailPage};
use super::home::AudioHome;
use super::model::{
    API, AudioItemDetail, AudioLocation, AudioOverview, AudioView, PlaylistDetail, read_location,
};
use super::settings::AudioSettings;
use super::sidebar::AudioSidebar;
use super::tags::TagEditorPane;
use crate::api::{self, BrowserSession};
use crate::player::use_player;
use crate::shared::context;
use crate::shell::{Frame, WorkspaceHeader};
use crate::ui::{Dialog, listen, window};

#[component]
pub fn AudioWorkspace(session: BrowserSession, on_signed_out: Callback<()>) -> impl IntoView {
    let (start_loc, start_track) = read_location();
    let location = RwSignal::new(start_loc);
    let overview: RwSignal<Option<AudioOverview>> = RwSignal::new(None);
    let overview_error = RwSignal::new(String::new());
    let reload_tick = RwSignal::new(0u32);
    let settings_open = RwSignal::new(false);
    let edit_tags_ids: RwSignal<Option<Vec<String>>> = RwSignal::new(None);
    let new_playlist_open = RwSignal::new(false);
    let add_to_playlist_ids: RwSignal<Option<Vec<String>>> = RwSignal::new(None);
    let toast = RwSignal::new(String::new());
    let toast_seq = RwSignal::new(0u32);

    let new_pl_name = RwSignal::new(String::new());
    let new_pl_err = RwSignal::new(String::new());
    let new_pl_busy = RwSignal::new(false);

    let add_pl_new_name = RwSignal::new(String::new());
    let add_pl_err = RwSignal::new(String::new());
    let add_pl_busy = RwSignal::new(false);

    let session_sv = StoredValue::new(session);
    let player = use_player();
    let shared = context();

    let notify = Callback::new(move |msg: String| {
        let seq = toast_seq.get_untracked() + 1;
        toast_seq.set(seq);
        toast.set(msg);
        spawn_local(async move {
            crate::sleep(4500).await;
            if toast_seq.try_get_untracked() == Some(seq) {
                let _ = toast.try_set(String::new());
            }
        });
    });

    let navigate_to = Callback::new(move |next: AudioLocation| {
        Frame::close_mobile_nav();
        let href = next.href();
        if location.get_untracked() != next {
            location.set(next);
            if let Ok(history) = window().history() {
                let _ = history.push_state_with_url(&JsValue::NULL, "", Some(&href));
            }
        }
    });

    // Keep in step with browser Back/Forward.
    listen(&window(), "popstate", false, move |_| {
        if window().location().pathname().as_deref() == Ok("/audio") {
            let (next, _) = read_location();
            if location.try_get_untracked().as_ref() != Some(&next) {
                let _ = location.try_set(next);
            }
        }
    });

    // Handle `/audio?track=<file>`: open its album/section and start playback if playable.
    if let Some(track_id) = start_track {
        spawn_local(async move {
            if let Ok(item) = api::get::<AudioItemDetail>(&format!("{API}/items/{track_id}")).await
            {
                let next_loc = if !item.item.title_id.is_empty() {
                    AudioLocation {
                        view: AudioView::Title(item.item.title_id.clone()),
                        library: String::new(),
                    }
                } else {
                    AudioLocation {
                        view: AudioView::Recordings,
                        library: String::new(),
                    }
                };
                let href = next_loc.href();
                let _ = location.try_set(next_loc);
                if let Ok(history) = window().history() {
                    let _ = history.replace_state_with_url(&JsValue::NULL, "", Some(&href));
                }
                if !item.item.unreadable() {
                    if !item.item.title_id.is_empty() {
                        player.play_source(
                            &format!("title:{}", item.item.title_id),
                            "",
                            Some(item.item.id),
                            false,
                        );
                    } else {
                        let id = item.item.id;
                        player.play_files(vec![id.clone()], Some(id));
                    }
                }
            }
        });
    }

    // Watch folder preferences so saving a folder in Audio settings reloads the library.
    let folder_prefs = Memo::new(move |_| {
        shared.preferences.value.with(|p| {
            let Some(p) = p.as_ref() else {
                return String::new();
            };
            [
                "audioMusicFolder",
                "audioBooksFolder",
                "audioRecordingsFolder",
                "audioPodcastsFolder",
            ]
            .iter()
            .map(|k| p.rest.get(*k).and_then(|v| v.as_str()).unwrap_or_default())
            .collect::<Vec<_>>()
            .join("|")
        })
    });

    let ov_seq = RwSignal::new(0u32);
    Effect::new(move |_| {
        let _ = reload_tick.get();
        let _ = folder_prefs.get();
        let seq = ov_seq.get_untracked() + 1;
        ov_seq.set(seq);
        spawn_local(async move {
            match api::get::<AudioOverview>(&format!("{API}/overview")).await {
                Ok(val) => {
                    if ov_seq.try_get_untracked() == Some(seq) {
                        let _ = overview.try_set(Some(val));
                        let _ = overview_error.try_set(String::new());
                    }
                }
                Err(e) => {
                    if ov_seq.try_get_untracked() == Some(seq) {
                        let _ = overview_error.try_set(e.message);
                    }
                }
            }
        });
    });

    // Poll every 3s while background indexing is running.
    let poll_seq = RwSignal::new(0u32);
    Effect::new(move |_| {
        let indexing = overview.with(|ov| ov.as_ref().is_some_and(|o| o.indexing));
        if !indexing {
            return;
        }
        let seq = poll_seq.get_untracked() + 1;
        poll_seq.set(seq);
        spawn_local(async move {
            crate::sleep(3000).await;
            if poll_seq.try_get_untracked() == Some(seq) {
                let _ = reload_tick.try_update(|n| *n += 1);
            }
        });
    });

    // Refresh when a playlist is saved from the PlaybackBar queue panel.
    listen(&window(), "dar:audio-lists", false, move |_| {
        let _ = reload_tick.try_update(|n| *n += 1);
    });

    // Spacebar toggles playback when not typing or activating a button.
    listen(&window(), "keydown", false, move |ev| {
        let ke: web_sys::KeyboardEvent = ev.unchecked_into();
        if ke.key() != " "
            || ke.ctrl_key()
            || ke.meta_key()
            || ke.alt_key()
            || ke.default_prevented()
        {
            return;
        }
        let interactive = ke
            .target()
            .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
            .and_then(|el| {
                el.closest("input,textarea,select,button,a,[contenteditable],[role=button],[role=menuitem],[role=tab],dialog")
                    .ok()
                    .flatten()
            })
            .is_some();
        if !interactive && player.current.try_with_untracked(Option::is_some) == Some(true) {
            ke.prevent_default();
            player.toggle();
        }
    });

    let open_settings = Callback::new(move |()| {
        edit_tags_ids.set(None);
        settings_open.update(|v| *v = !*v);
    });

    let open_edit_tags = Callback::new(move |ids: Vec<String>| {
        settings_open.set(false);
        edit_tags_ids.set(Some(ids));
    });

    let open_new_playlist = Callback::new(move |()| {
        new_pl_name.set(String::new());
        new_pl_err.set(String::new());
        new_playlist_open.set(true);
    });

    let open_add_to_playlist = Callback::new(move |ids: Vec<String>| {
        add_pl_new_name.set(String::new());
        add_pl_err.set(String::new());
        add_to_playlist_ids.set(Some(ids));
    });

    let submit_new_playlist = move |ev: web_sys::SubmitEvent| {
        ev.prevent_default();
        let name = new_pl_name.get_untracked().trim().to_owned();
        if name.is_empty() {
            new_pl_err.set("Enter a playlist name.".into());
            return;
        }
        new_pl_busy.set(true);
        new_pl_err.set(String::new());
        let csrf = session_sv.with_value(|s| s.csrf_token.clone());
        spawn_local(async move {
            match api::send::<PlaylistDetail>(
                &format!("{API}/lists"),
                "POST",
                Some(json!({ "name": name })),
                &csrf,
            )
            .await
            {
                Ok(pl) => {
                    let _ = new_playlist_open.try_set(false);
                    let _ = reload_tick.try_update(|n| *n += 1);
                    notify.try_run(format!("Created playlist \"{}\".", pl.name));
                    navigate_to.run(AudioLocation {
                        view: AudioView::Playlist(pl.id),
                        library: String::new(),
                    });
                }
                Err(e) => {
                    let _ = new_pl_err.try_set(e.message);
                }
            }
            let _ = new_pl_busy.try_set(false);
        });
    };

    let add_to_existing = move |list_id: String, list_name: String| {
        let Some(ids) = add_to_playlist_ids.get_untracked() else {
            return;
        };
        add_pl_busy.set(true);
        add_pl_err.set(String::new());
        let csrf = session_sv.with_value(|s| s.csrf_token.clone());
        spawn_local(async move {
            match api::send::<serde_json::Value>(
                &format!("{API}/lists/{list_id}/add"),
                "POST",
                Some(json!({ "ids": ids })),
                &csrf,
            )
            .await
            {
                Ok(_) => {
                    let _ = add_to_playlist_ids.try_set(None);
                    let _ = reload_tick.try_update(|n| *n += 1);
                    notify.try_run(format!("Added to \"{list_name}\"."));
                }
                Err(e) => {
                    let _ = add_pl_err.try_set(e.message);
                }
            }
            let _ = add_pl_busy.try_set(false);
        });
    };

    let create_and_add = move |ev: web_sys::SubmitEvent| {
        ev.prevent_default();
        let name = add_pl_new_name.get_untracked().trim().to_owned();
        if name.is_empty() {
            add_pl_err.set("Enter a playlist name.".into());
            return;
        }
        let Some(ids) = add_to_playlist_ids.get_untracked() else {
            return;
        };
        add_pl_busy.set(true);
        add_pl_err.set(String::new());
        let csrf = session_sv.with_value(|s| s.csrf_token.clone());
        spawn_local(async move {
            match api::send::<PlaylistDetail>(
                &format!("{API}/lists"),
                "POST",
                Some(json!({ "name": name, "ids": ids })),
                &csrf,
            )
            .await
            {
                Ok(pl) => {
                    let _ = add_to_playlist_ids.try_set(None);
                    let _ = reload_tick.try_update(|n| *n += 1);
                    notify.try_run(format!("Created \"{}\" and added tracks.", pl.name));
                }
                Err(e) => {
                    let _ = add_pl_err.try_set(e.message);
                }
            }
            let _ = add_pl_busy.try_set(false);
        });
    };

    let retry_overview = Callback::new(move |()| {
        reload_tick.update(|n| *n += 1);
    });

    let lists_changed = Callback::new(move |()| {
        reload_tick.update(|n| *n += 1);
    });

    let session_header = session_sv.get_value();

    view! {
        <div class="app-shell audio-shell">
            <WorkspaceHeader
                app="audio"
                session=session_header
                on_signed_out=on_signed_out
                on_settings=open_settings
            />
            <div class="workspace audio-workspace">
                <AudioSidebar
                    location=location
                    overview=overview
                    on_navigate=navigate_to
                    on_new_playlist=open_new_playlist
                />
                <main class="audio-main" tabindex="-1">
                    {move || {
                        let loc = location.get();
                        let session = session_sv.get_value();
                        match loc.view {
                            AudioView::Home => view! {
                                <AudioHome
                                    overview=overview
                                    overview_error=overview_error
                                    on_retry_overview=retry_overview
                                    on_navigate=navigate_to
                                    on_open_settings=open_settings
                                />
                            }.into_any(),
                            AudioView::Albums => view! {
                                <TitlesCatalog
                                    kind="album"
                                    library=loc.library
                                    overview=overview
                                    reload_tick=reload_tick
                                    on_navigate=navigate_to
                                    on_open_settings=open_settings
                                />
                            }.into_any(),
                            AudioView::Audiobooks => view! {
                                <TitlesCatalog
                                    kind="audiobook"
                                    library=loc.library
                                    overview=overview
                                    reload_tick=reload_tick
                                    on_navigate=navigate_to
                                    on_open_settings=open_settings
                                />
                            }.into_any(),
                            AudioView::Podcasts => view! {
                                <TitlesCatalog
                                    kind="podcast"
                                    library=loc.library
                                    overview=overview
                                    reload_tick=reload_tick
                                    on_navigate=navigate_to
                                    on_open_settings=open_settings
                                />
                            }.into_any(),
                            AudioView::Artists => view! {
                                <ArtistsCatalog
                                    library=loc.library
                                    reload_tick=reload_tick
                                    on_navigate=navigate_to
                                />
                            }.into_any(),
                            AudioView::Songs { genre } => view! {
                                <SongsCatalog
                                    initial_genre=genre
                                    library=loc.library
                                    reload_tick=reload_tick
                                    on_navigate=navigate_to
                                    on_edit_tags=open_edit_tags
                                    on_add_to_playlist=open_add_to_playlist
                                />
                            }.into_any(),
                            AudioView::Genres => view! {
                                <GenresCatalog
                                    library=loc.library
                                    reload_tick=reload_tick
                                    on_navigate=navigate_to
                                />
                            }.into_any(),
                            AudioView::Recordings => view! {
                                <RecordingsCatalog
                                    library=loc.library
                                    overview=overview
                                    reload_tick=reload_tick
                                    on_edit_tags=open_edit_tags
                                    on_add_to_playlist=open_add_to_playlist
                                    on_open_settings=open_settings
                                />
                            }.into_any(),
                            AudioView::Playlists => view! {
                                <PlaylistsCatalog
                                    overview=overview
                                    on_navigate=navigate_to
                                    on_new_playlist=open_new_playlist
                                />
                            }.into_any(),
                            AudioView::Title(id) => view! {
                                <TitleDetailPage
                                    id=id
                                    library=loc.library
                                    session=session
                                    reload_tick=reload_tick
                                    on_navigate=navigate_to
                                    on_edit_tags=open_edit_tags
                                    on_add_to_playlist=open_add_to_playlist
                                    on_notify=notify
                                />
                            }.into_any(),
                            AudioView::Artist(name) => view! {
                                <ArtistDetailPage
                                    name=name
                                    library=loc.library
                                    reload_tick=reload_tick
                                    on_navigate=navigate_to
                                    on_edit_tags=open_edit_tags
                                    on_add_to_playlist=open_add_to_playlist
                                />
                            }.into_any(),
                            AudioView::Playlist(id) => view! {
                                <PlaylistDetailPage
                                    id=id
                                    session=session
                                    reload_tick=reload_tick
                                    on_navigate=navigate_to
                                    on_lists_changed=lists_changed
                                    on_notify=notify
                                />
                            }.into_any(),
                        }
                    }}
                </main>
            </div>

            {move || (!toast.get().is_empty()).then(|| view! {
                <div class="audio-toast-region" role="status" aria-live="polite">
                    <div class="audio-toast">{toast.get()}</div>
                </div>
            })}

            <Show when=move || settings_open.get()>
                <AudioSettings
                    session=session_sv.get_value()
                    overview=overview
                    on_close=Callback::new(move |_| settings_open.set(false))
                />
            </Show>

            {move || edit_tags_ids.get().map(|ids| view! {
                <TagEditorPane
                    session=session_sv.get_value()
                    ids=ids
                    on_saved=Callback::new(move |msg: String| {
                        reload_tick.update(|n| *n += 1);
                        notify.try_run(msg);
                    })
                    on_close=Callback::new(move |_| edit_tags_ids.set(None))
                />
            })}

            <Show when=move || new_playlist_open.get()>
                <Dialog
                    title="New playlist"
                    on_close=Callback::new(move |_| new_playlist_open.set(false))
                >
                    <form class="audio-dialog-form" on:submit=submit_new_playlist>
                        <label>
                            "Playlist name"
                            <input
                                type="text"
                                maxlength="200"
                                required
                                autofocus
                                placeholder="Rainy desk sessions"
                                prop:value=move || new_pl_name.get()
                                on:input=move |ev| new_pl_name.set(event_target_value(&ev))
                            />
                        </label>
                        {move || (!new_pl_err.get().is_empty()).then(|| view! {
                            <p class="error" role="alert">{new_pl_err.get()}</p>
                        })}
                        <div class="dialog-actions">
                            <button
                                type="button"
                                class="secondary-button"
                                on:click=move |_| new_playlist_open.set(false)
                            >"Cancel"</button>
                            <button
                                type="submit"
                                class="primary-button"
                                disabled=move || new_pl_busy.get()
                            >{move || if new_pl_busy.get() { "Creating\u{2026}" } else { "Create" }}</button>
                        </div>
                    </form>
                </Dialog>
            </Show>

            <Show when=move || add_to_playlist_ids.with(Option::is_some)>
                <Dialog
                    title="Add to playlist"
                    on_close=Callback::new(move |_| add_to_playlist_ids.set(None))
                >
                    <div class="audio-add-pl-body">
                        {move || {
                            let lists = overview.with(|ov| ov.as_ref().map(|o| o.lists.clone()).unwrap_or_default());
                            (!lists.is_empty()).then(|| view! {
                                <div class="audio-add-pl-list">
                                    {lists.into_iter().map(|pl| {
                                        let id = pl.id.clone();
                                        let name = pl.name.clone();
                                        view! {
                                            <button
                                                type="button"
                                                class="audio-add-pl-row"
                                                disabled=move || add_pl_busy.get()
                                                on:click=move |_| add_to_existing(id.clone(), name.clone())
                                            >
                                                <strong>{pl.name}</strong>
                                                <span class="num audio-muted">{format!("{} tracks", pl.count)}</span>
                                            </button>
                                        }
                                    }).collect_view()}
                                </div>
                            })
                        }}
                        <form class="audio-dialog-form" on:submit=create_and_add>
                            <label>
                                "Or create a new playlist"
                                <input
                                    type="text"
                                    maxlength="200"
                                    placeholder="New playlist name"
                                    prop:value=move || add_pl_new_name.get()
                                    on:input=move |ev| add_pl_new_name.set(event_target_value(&ev))
                                />
                            </label>
                            {move || (!add_pl_err.get().is_empty()).then(|| view! {
                                <p class="error" role="alert">{add_pl_err.get()}</p>
                            })}
                            <div class="dialog-actions">
                                <button
                                    type="button"
                                    class="secondary-button"
                                    on:click=move |_| add_to_playlist_ids.set(None)
                                >"Cancel"</button>
                                <button
                                    type="submit"
                                    class="primary-button"
                                    disabled=move || add_pl_busy.get() || add_pl_new_name.with(|s| s.trim().is_empty())
                                >{move || if add_pl_busy.get() { "Adding\u{2026}" } else { "Create and add" }}</button>
                            </div>
                        </form>
                    </div>
                </Dialog>
            </Show>
        </div>
    }
}
