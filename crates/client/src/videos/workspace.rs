//! Videos workspace coordinator: Variant B Cinema Stage routing, overview polling,
//! section tabs, dialogs (New collection, Add to collection), right panes (Edit details,
//! Fix match, Settings), and full-screen VideoPlayerOverlay.

use leptos::prelude::*;
use leptos::task::spawn_local;
use serde_json::json;
use wasm_bindgen::JsValue;

use super::catalog::{
    CollectionsHub, HomeVideosCatalog, ListDetailPage, TitlesCatalog, UnmatchedCatalog,
};
use super::detail::TitleDetailPage;
use super::editor::{FixMatchPane, FixTarget, TitleEditorPane};
use super::home::VideosHome;
use super::model::{
    API, ListDetail, PlayRequest, VideoOverview, VideoTitle, VideoTitleDetail, VideosLocation,
    VideosView, read_location,
};
use super::player_view::VideoPlayerOverlay;
use super::settings::VideosSettings;
use super::sidebar::VideosSidebar;
use super::tabs::VideosSectionTabs;
use crate::api::{self, BrowserSession};
use crate::shared::context;
use crate::shell::{Frame, WorkspaceHeader};
use crate::ui::{Dialog, listen, window};

#[component]
pub fn VideosWorkspace(session: BrowserSession, on_signed_out: Callback<()>) -> impl IntoView {
    let (start_loc, start_play) = read_location();
    let location = RwSignal::new(start_loc);
    let active_play: RwSignal<Option<PlayRequest>> =
        RwSignal::new(start_play.map(|id| PlayRequest {
            item_id: id,
            start_over: false,
        }));

    let overview: RwSignal<Option<VideoOverview>> = RwSignal::new(None);
    let overview_error = RwSignal::new(String::new());
    let reload_tick = RwSignal::new(0u32);

    let settings_open = RwSignal::new(false);
    let edit_title: RwSignal<Option<VideoTitleDetail>> = RwSignal::new(None);
    let fix_target: RwSignal<Option<FixTarget>> = RwSignal::new(None);

    let new_col_open = RwSignal::new(false);
    let new_col_name = RwSignal::new(String::new());
    let new_col_desc = RwSignal::new(String::new());
    let new_col_err = RwSignal::new(String::new());
    let new_col_busy = RwSignal::new(false);

    let add_to_col_title: RwSignal<Option<String>> = RwSignal::new(None);
    let add_col_new_name = RwSignal::new(String::new());
    let add_col_err = RwSignal::new(String::new());
    let add_col_busy = RwSignal::new(false);

    let toast = RwSignal::new(String::new());
    let toast_seq = RwSignal::new(0u32);

    let session_sv = StoredValue::new(session);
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

    let push_url = move |loc: &VideosLocation, play_id: Option<&str>| {
        let href = loc.href(play_id);
        if let Ok(history) = window().history() {
            let _ = history.push_state_with_url(&JsValue::NULL, "", Some(&href));
        }
    };

    let replace_url = move |loc: &VideosLocation, play_id: Option<&str>| {
        let href = loc.href(play_id);
        if let Ok(history) = window().history() {
            let _ = history.replace_state_with_url(&JsValue::NULL, "", Some(&href));
        }
    };

    let navigate_to = Callback::new(move |next: VideosLocation| {
        Frame::close_mobile_nav();
        if location.get_untracked() != next {
            location.set(next.clone());
            push_url(&next, None);
        }
    });

    let open_player = Callback::new(move |req: PlayRequest| {
        Frame::close_mobile_nav();
        let play_id = req.item_id.clone();
        active_play.set(Some(req));
        let loc = location.get_untracked();
        push_url(&loc, Some(&play_id));
    });

    let close_player = Callback::new(move |()| {
        active_play.set(None);
        let loc = location.get_untracked();
        replace_url(&loc, None);
        reload_tick.update(|n| *n += 1);
    });

    let player_item_changed = Callback::new(move |next_id: String| {
        let loc = location.get_untracked();
        replace_url(&loc, Some(&next_id));
    });

    // Keep in step with browser Back/Forward.
    listen(&window(), "popstate", false, move |_| {
        if window().location().pathname().as_deref() == Ok("/videos") {
            let (next_loc, next_play) = read_location();
            if location.try_get_untracked().as_ref() != Some(&next_loc) {
                let _ = location.try_set(next_loc);
            }
            let cur_play = active_play
                .try_with_untracked(|p| p.as_ref().map(|r| r.item_id.clone()))
                .flatten();
            if cur_play != next_play {
                let _ = active_play.try_set(next_play.map(|id| PlayRequest {
                    item_id: id,
                    start_over: false,
                }));
            }
        }
    });

    // Watch folder preferences so saving a folder in Videos settings reloads the library.
    let folder_prefs = Memo::new(move |_| {
        shared.preferences.value.with(|p| {
            let Some(p) = p.as_ref() else {
                return String::new();
            };
            [
                "videosMoviesFolder",
                "videosSeriesFolder",
                "videosHomeFolder",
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
            match api::get::<VideoOverview>(&format!("{API}/overview")).await {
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

    let open_settings = Callback::new(move |()| {
        Frame::close_mobile_nav();
        edit_title.set(None);
        fix_target.set(None);
        settings_open.update(|v| *v = !*v);
    });

    let open_edit_details = Callback::new(move |d: VideoTitleDetail| {
        Frame::close_mobile_nav();
        settings_open.set(false);
        fix_target.set(None);
        edit_title.set(Some(d));
    });

    let open_fix_match = Callback::new(move |t: FixTarget| {
        Frame::close_mobile_nav();
        settings_open.set(false);
        edit_title.set(None);
        fix_target.set(Some(t));
    });

    let open_fix_match_title = Callback::new(move |t: VideoTitle| {
        open_fix_match.run(FixTarget::Title {
            id: t.id,
            kind: t.kind,
            name: t.name,
            year: t.year,
        });
    });

    let open_fix_match_files = Callback::new(move |(ids, name): (Vec<String>, String)| {
        open_fix_match.run(FixTarget::Files {
            ids,
            kind: "movie".into(),
            name,
            year: 0,
            season: 0,
            number: 0,
            title: String::new(),
        });
    });

    let open_new_collection = Callback::new(move |()| {
        Frame::close_mobile_nav();
        new_col_name.set(String::new());
        new_col_desc.set(String::new());
        new_col_err.set(String::new());
        new_col_open.set(true);
    });

    let open_add_to_collection = Callback::new(move |title_id: String| {
        add_col_new_name.set(String::new());
        add_col_err.set(String::new());
        add_to_col_title.set(Some(title_id));
    });

    let submit_new_collection = move |ev: web_sys::SubmitEvent| {
        ev.prevent_default();
        let name = new_col_name.get_untracked().trim().to_owned();
        if name.is_empty() {
            new_col_err.set("Enter a collection name.".into());
            return;
        }
        let desc = new_col_desc.get_untracked().trim().to_owned();
        new_col_busy.set(true);
        new_col_err.set(String::new());
        let csrf = session_sv.with_value(|s| s.csrf_token.clone());
        spawn_local(async move {
            match api::send::<ListDetail>(
                &format!("{API}/lists"),
                "POST",
                Some(json!({ "name": name, "description": desc })),
                &csrf,
            )
            .await
            {
                Ok(col) => {
                    let _ = new_col_open.try_set(false);
                    let _ = reload_tick.try_update(|n| *n += 1);
                    notify.try_run(format!("Created collection \"{}\".", col.name));
                    navigate_to.run(VideosLocation {
                        view: VideosView::List(col.id),
                        library: String::new(),
                    });
                }
                Err(e) => {
                    let _ = new_col_err.try_set(e.message);
                }
            }
            let _ = new_col_busy.try_set(false);
        });
    };

    let add_to_existing_col = move |list_id: String, list_name: String| {
        let Some(title_id) = add_to_col_title.get_untracked() else {
            return;
        };
        add_col_busy.set(true);
        add_col_err.set(String::new());
        let csrf = session_sv.with_value(|s| s.csrf_token.clone());
        spawn_local(async move {
            match api::send::<serde_json::Value>(
                &format!("{API}/lists/{list_id}/add"),
                "POST",
                Some(json!({ "ids": [title_id] })),
                &csrf,
            )
            .await
            {
                Ok(_) => {
                    let _ = add_to_col_title.try_set(None);
                    let _ = reload_tick.try_update(|n| *n += 1);
                    notify.try_run(format!("Added to \"{list_name}\"."));
                }
                Err(e) => {
                    let _ = add_col_err.try_set(e.message);
                }
            }
            let _ = add_col_busy.try_set(false);
        });
    };

    let create_and_add_col = move |ev: web_sys::SubmitEvent| {
        ev.prevent_default();
        let name = add_col_new_name.get_untracked().trim().to_owned();
        if name.is_empty() {
            add_col_err.set("Enter a collection name.".into());
            return;
        }
        let Some(title_id) = add_to_col_title.get_untracked() else {
            return;
        };
        add_col_busy.set(true);
        add_col_err.set(String::new());
        let csrf = session_sv.with_value(|s| s.csrf_token.clone());
        spawn_local(async move {
            match api::send::<ListDetail>(
                &format!("{API}/lists"),
                "POST",
                Some(json!({ "name": name, "ids": [title_id] })),
                &csrf,
            )
            .await
            {
                Ok(col) => {
                    let _ = add_to_col_title.try_set(None);
                    let _ = reload_tick.try_update(|n| *n += 1);
                    notify.try_run(format!("Created \"{}\" and added title.", col.name));
                }
                Err(e) => {
                    let _ = add_col_err.try_set(e.message);
                }
            }
            let _ = add_col_busy.try_set(false);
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
        <div class="app-shell videos-shell">
            <WorkspaceHeader
                app="videos"
                session=session_header
                on_signed_out=on_signed_out
                on_settings=open_settings
            />
            <div class="workspace videos-workspace">
                <VideosSidebar
                    location=location
                    overview=overview
                    on_navigate=navigate_to
                    on_new_collection=open_new_collection
                    on_open_settings=open_settings
                />
                <main class="videos-main" tabindex="-1">
                    <VideosSectionTabs
                        location=location
                        overview=overview
                        on_navigate=navigate_to
                    />
                    {move || {
                        let loc = location.get();
                        let session = session_sv.get_value();
                        match loc.view {
                            VideosView::Home => view! {
                                <VideosHome
                                    overview=overview
                                    overview_error=overview_error
                                    on_retry_overview=retry_overview
                                    on_navigate=navigate_to
                                    on_play=open_player
                                    on_open_settings=open_settings
                                />
                            }.into_any(),
                            VideosView::Movies => view! {
                                <TitlesCatalog
                                    kind="movie"
                                    library=loc.library
                                    overview=overview
                                    reload_tick=reload_tick
                                    on_navigate=navigate_to
                                    on_play=open_player
                                    on_open_settings=open_settings
                                />
                            }.into_any(),
                            VideosView::Series => view! {
                                <TitlesCatalog
                                    kind="series"
                                    library=loc.library
                                    overview=overview
                                    reload_tick=reload_tick
                                    on_navigate=navigate_to
                                    on_play=open_player
                                    on_open_settings=open_settings
                                />
                            }.into_any(),
                            VideosView::HomeVideos => view! {
                                <HomeVideosCatalog
                                    library=loc.library
                                    overview=overview
                                    reload_tick=reload_tick
                                    session=session
                                    on_play=open_player
                                    on_fix_match_files=open_fix_match_files
                                    on_open_settings=open_settings
                                    on_notify=notify
                                />
                            }.into_any(),
                            VideosView::Unmatched => view! {
                                <UnmatchedCatalog
                                    reload_tick=reload_tick
                                    on_navigate=navigate_to
                                    on_fix_match_title=open_fix_match_title
                                />
                            }.into_any(),
                            VideosView::Collections => view! {
                                <CollectionsHub
                                    overview=overview
                                    on_navigate=navigate_to
                                    on_new_collection=open_new_collection
                                />
                            }.into_any(),
                            VideosView::Watchlist => view! {
                                <ListDetailPage
                                    is_watchlist=true
                                    overview=overview
                                    session=session
                                    reload_tick=reload_tick
                                    on_navigate=navigate_to
                                    on_play=open_player
                                    on_lists_changed=lists_changed
                                    on_notify=notify
                                />
                            }.into_any(),
                            VideosView::List(id) => view! {
                                <ListDetailPage
                                    id=id
                                    overview=overview
                                    session=session
                                    reload_tick=reload_tick
                                    on_navigate=navigate_to
                                    on_play=open_player
                                    on_lists_changed=lists_changed
                                    on_notify=notify
                                />
                            }.into_any(),
                            VideosView::Title(id) => view! {
                                <TitleDetailPage
                                    id=id
                                    library=loc.library
                                    overview=overview
                                    session=session
                                    reload_tick=reload_tick
                                    on_navigate=navigate_to
                                    on_play=open_player
                                    on_edit_details=open_edit_details
                                    on_fix_match=open_fix_match
                                    on_add_to_collection=open_add_to_collection
                                    on_lists_changed=lists_changed
                                    on_notify=notify
                                />
                            }.into_any(),
                        }
                    }}
                </main>
            </div>

            {move || (!toast.get().is_empty()).then(|| view! {
                <div class="vid-toast-region" role="status" aria-live="polite">
                    <div class="vid-toast">{toast.get()}</div>
                </div>
            })}

            <Show when=move || settings_open.get()>
                <VideosSettings
                    session=session_sv.get_value()
                    overview=overview
                    on_close=Callback::new(move |_| settings_open.set(false))
                />
            </Show>

            {move || edit_title.get().map(|d| view! {
                <TitleEditorPane
                    session=session_sv.get_value()
                    initial=d
                    on_saved=Callback::new(move |msg: String| {
                        reload_tick.update(|n| *n += 1);
                        notify.try_run(msg);
                    })
                    on_close=Callback::new(move |_| edit_title.set(None))
                />
            })}

            {move || fix_target.get().map(|t| {
                let online = overview.with(|ov| ov.as_ref().is_some_and(|o| o.online.video));
                view! {
                    <FixMatchPane
                        session=session_sv.get_value()
                        target=t
                        online_video=online
                        on_saved=Callback::new(move |(next_id, msg): (Option<String>, String)| {
                            reload_tick.update(|n| *n += 1);
                            notify.try_run(msg);
                            if let Some(id) = next_id {
                                let cur = location.get_untracked();
                                if matches!(cur.view, VideosView::Title(_)) && cur.view != VideosView::Title(id.clone()) {
                                    navigate_to.run(VideosLocation {
                                        view: VideosView::Title(id),
                                        library: String::new(),
                                    });
                                }
                            }
                        })
                        on_close=Callback::new(move |_| fix_target.set(None))
                    />
                }
            })}

            {move || active_play.get().map(|req| view! {
                <VideoPlayerOverlay
                    initial_item_id=req.item_id
                    initial_start_over=req.start_over
                    session=session_sv.get_value()
                    on_item_changed=player_item_changed
                    on_close=close_player
                />
            })}

            <Show when=move || new_col_open.get()>
                <Dialog
                    title="New collection"
                    on_close=Callback::new(move |_| new_col_open.set(false))
                >
                    <form class="vid-dialog-form" on:submit=submit_new_collection>
                        <label>
                            "Collection name"
                            <input
                                type="text"
                                maxlength="200"
                                required
                                autofocus
                                placeholder="Autumn classics"
                                prop:value=move || new_col_name.get()
                                on:input=move |ev| new_col_name.set(event_target_value(&ev))
                            />
                        </label>
                        <label>
                            "Description"
                            <textarea
                                rows="2"
                                maxlength="2000"
                                placeholder="Optional"
                                prop:value=move || new_col_desc.get()
                                on:input=move |ev| new_col_desc.set(event_target_value(&ev))
                            ></textarea>
                        </label>
                        {move || (!new_col_err.get().is_empty()).then(|| view! {
                            <p class="error" role="alert">{new_col_err.get()}</p>
                        })}
                        <div class="dialog-actions">
                            <button
                                type="button"
                                class="secondary-button"
                                on:click=move |_| new_col_open.set(false)
                            >"Cancel"</button>
                            <button
                                type="submit"
                                class="primary-button"
                                disabled=move || new_col_busy.get()
                            >{move || if new_col_busy.get() { "Creating\u{2026}" } else { "Create" }}</button>
                        </div>
                    </form>
                </Dialog>
            </Show>

            <Show when=move || add_to_col_title.with(Option::is_some)>
                <Dialog
                    title="Add to collection"
                    on_close=Callback::new(move |_| add_to_col_title.set(None))
                >
                    <div class="vid-add-col-body">
                        {move || {
                            let cols = overview.with(|ov| ov.as_ref().map(|o| o.collections()).unwrap_or_default());
                            (!cols.is_empty()).then(|| view! {
                                <div class="vid-add-col-list">
                                    {cols.into_iter().map(|col| {
                                        let id = col.id.clone();
                                        let name = col.name.clone();
                                        let count_str = if col.count == 1 {
                                            "1 title".to_owned()
                                        } else {
                                            format!("{} titles", col.count)
                                        };
                                        view! {
                                            <button
                                                type="button"
                                                class="vid-add-col-row"
                                                disabled=move || add_col_busy.get()
                                                on:click=move |_| add_to_existing_col(id.clone(), name.clone())
                                            >
                                                <strong>{col.name}</strong>
                                                <span class="num vid-muted">{count_str}</span>
                                            </button>
                                        }
                                    }).collect_view()}
                                </div>
                            })
                        }}
                        <form class="vid-dialog-form" on:submit=create_and_add_col>
                            <label>
                                "Or create a new collection"
                                <input
                                    type="text"
                                    maxlength="200"
                                    placeholder="New collection name"
                                    prop:value=move || add_col_new_name.get()
                                    on:input=move |ev| add_col_new_name.set(event_target_value(&ev))
                                />
                            </label>
                            {move || (!add_col_err.get().is_empty()).then(|| view! {
                                <p class="error" role="alert">{add_col_err.get()}</p>
                            })}
                            <div class="dialog-actions">
                                <button
                                    type="button"
                                    class="secondary-button"
                                    on:click=move |_| add_to_col_title.set(None)
                                >"Cancel"</button>
                                <button
                                    type="submit"
                                    class="primary-button"
                                    disabled=move || add_col_busy.get() || add_col_new_name.with(|s| s.trim().is_empty())
                                >{move || if add_col_busy.get() { "Adding\u{2026}" } else { "Create and add" }}</button>
                            </div>
                        </form>
                    </div>
                </Dialog>
            </Show>
        </div>
    }
}
