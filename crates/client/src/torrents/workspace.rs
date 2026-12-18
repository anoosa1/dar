//! Dar Torrents workspace coordinator: manages live WebSocket state, REST mutations,
//! Full-Stage File Explorer, split Add Torrent view, right-hand Inspector, Remove modal,
//! drag-and-drop `.torrent` handling, single-key shortcuts, and phone layout.

use std::collections::HashSet;
use std::sync::Arc;

use leptos::prelude::*;
use leptos::task::spawn_local;
use send_wrapper::SendWrapper;
use wasm_bindgen::JsCast;

use crate::api::BrowserSession;
use crate::icons::Icon;
use crate::navigation::navigate;
use crate::settings::Notice;
use crate::shell::WorkspaceHeader;
use crate::torrents::add::AddTorrentStage;
use crate::torrents::api::{self, LiveWsHandle};
use crate::torrents::file_tree::{FileTreeMode, TorrentFileTree};
use crate::torrents::inspector::{InspectorTab, TorrentInspector};
use crate::torrents::list::{
    QuickFilter, TorrentSort, TorrentsList, files_destination_href, is_paused_state,
    visible_torrents,
};
use crate::torrents::model::{
    BulkTorrentRequest, GlobalStats, LiveWsFrame, PatchTorrentRequest, QuotaInfo,
    SpeedHistoryPoint, TorrentSummary, decode_selection_spec,
};
use crate::torrents::settings::TorrentsSettings;
use crate::torrents::sidebar::{TorrentFilter, TorrentsSidebar};
use crate::torrents::tree_index::TorrentTreeIndex;
use crate::ui::{ConnectionState, ConnectionStatus, Dialog, document, listen, window};

#[derive(Clone, Debug, PartialEq, Eq)]
enum WorkspaceStage {
    Queue,
    FileExplorer(String),
    Add,
}

#[derive(Clone, Debug)]
enum RemoveTarget {
    Single(TorrentSummary),
    Bulk(Vec<String>),
}

fn read_url_torrent_id() -> Option<String> {
    let search = window().location().search().unwrap_or_default();
    let params = web_sys::UrlSearchParams::new_with_str(&search).ok()?;
    params.get("id").filter(|s| !s.trim().is_empty())
}

fn is_phone_viewport() -> bool {
    window()
        .inner_width()
        .ok()
        .and_then(|v| v.as_f64())
        .is_some_and(|w| w <= 800.0)
}

#[component]
pub fn TorrentsWorkspace(session: BrowserSession, on_signed_out: Callback<()>) -> impl IntoView {
    let initial_id = read_url_torrent_id();
    let session_sv = StoredValue::new(session.clone());
    let csrf_sv = StoredValue::new(session.csrf_token.clone());

    let torrents: RwSignal<Vec<TorrentSummary>> = RwSignal::new(Vec::new());
    let global: RwSignal<GlobalStats> = RwSignal::new(GlobalStats::default());
    let quota: RwSignal<QuotaInfo> = RwSignal::new(QuotaInfo::default());
    let history: RwSignal<Vec<SpeedHistoryPoint>> = RwSignal::new(Vec::new());

    let loaded = RwSignal::new(false);
    let load_error = RwSignal::new(String::new());
    let ws_state = RwSignal::new(ConnectionState::Connecting);
    let alt_speed_busy = RwSignal::new(false);

    let filter = RwSignal::new(TorrentFilter::All);
    let quick_filter = RwSignal::new(QuickFilter::All);
    let sort = RwSignal::new(TorrentSort::AddedDesc);
    let selected_id: RwSignal<Option<String>> = RwSignal::new(initial_id.clone());
    let checked_ids: RwSignal<HashSet<String>> = RwSignal::new(HashSet::new());

    let stage = RwSignal::new(WorkspaceStage::Queue);
    let inspector_tab = RwSignal::new(InspectorTab::Overview);
    let is_phone = RwSignal::new(is_phone_viewport());
    let mobile_details_open = RwSignal::new(initial_id.is_some());
    let settings_open = RwSignal::new(false);
    let remove_modal: RwSignal<Option<RemoveTarget>> = RwSignal::new(None);
    let remove_delete_files = RwSignal::new(false);
    let remove_busy = RwSignal::new(false);

    let drag_active = RwSignal::new(false);
    let dropped_file: RwSignal<Option<SendWrapper<web_sys::File>>> = RwSignal::new(None);
    let toast: RwSignal<Option<Notice>> = RwSignal::new(None);

    // Active file tree state shared between Inspector Files tab and Full-Stage File Explorer.
    let tree_torrent_id: RwSignal<Option<String>> = RwSignal::new(None);
    let tree_revision = RwSignal::new(0u32);
    let tree_index: RwSignal<Option<Arc<TorrentTreeIndex>>> = RwSignal::new(None);
    let tree_selected: RwSignal<Vec<bool>> = RwSignal::new(Vec::new());
    let tree_committed_selected: RwSignal<Vec<bool>> = RwSignal::new(Vec::new());
    let tree_high_priority: RwSignal<Vec<bool>> = RwSignal::new(Vec::new());
    let tree_committed_high_priority: RwSignal<Vec<bool>> = RwSignal::new(Vec::new());
    let tree_downloaded: RwSignal<Vec<u64>> = RwSignal::new(Vec::new());
    let tree_committed_entries: RwSignal<Vec<Option<String>>> = RwSignal::new(Vec::new());
    let tree_loading = RwSignal::new(false);
    let tree_error = RwSignal::new(String::new());
    let tree_saving = RwSignal::new(false);
    let tree_reload_seq = RwSignal::new(0u32);
    let show_folder_rail = RwSignal::new(true);
    let focus_search_trigger = RwSignal::new(0u32);

    let show_toast = Callback::new(move |msg: String| {
        let _ = toast.try_set(Some(Notice {
            message: msg,
            undo: None,
        }));
    });

    // Clear toast cleanly after 4s.
    let toast_gen = RwSignal::new(0u32);
    Effect::new(move |_| {
        if toast.with(Option::is_none) {
            return;
        }
        let g = toast_gen.get_untracked() + 1;
        toast_gen.set(g);
        spawn_local(async move {
            crate::sleep(4000).await;
            if toast_gen.try_get_untracked() == Some(g) {
                let _ = toast.try_set(None);
            }
        });
    });

    // Track phone viewport width.
    listen(&window(), "resize", false, move |_| {
        let phone = is_phone_viewport();
        if is_phone.try_get_untracked() != Some(phone) {
            let _ = is_phone.try_set(phone);
        }
    });

    // List fetch helper with AbortController cleanup.
    let list_abort: StoredValue<Option<SendWrapper<web_sys::AbortController>>> =
        StoredValue::new(None);
    let tree_abort: StoredValue<Option<SendWrapper<web_sys::AbortController>>> =
        StoredValue::new(None);
    on_cleanup(move || {
        if let Some(ctrl) = list_abort.try_get_value().flatten() {
            ctrl.abort();
        }
        if let Some(ctrl) = tree_abort.try_get_value().flatten() {
            ctrl.abort();
        }
    });

    let refresh_list = Callback::new(move |()| {
        if let Some(prev) = list_abort.try_get_value().flatten() {
            prev.abort();
        }
        let ctrl = web_sys::AbortController::new().ok();
        let sig = ctrl.as_ref().map(web_sys::AbortController::signal);
        let sig_check = sig.clone().map(SendWrapper::new);
        let _ = list_abort.try_set_value(ctrl.map(SendWrapper::new));
        spawn_local(async move {
            match api::list_torrents(sig).await {
                Ok(resp) => {
                    let _ = torrents.try_set(resp.items);
                    let _ = global.try_set(resp.global);
                    let _ = quota.try_set(resp.quota);
                    let _ = load_error.try_set(String::new());
                    let _ = loaded.try_set(true);
                }
                Err(e) => {
                    if !sig_check.as_ref().is_some_and(|s| s.aborted()) {
                        let _ = load_error.try_set(e.message);
                        let _ = loaded.try_set(true);
                    }
                }
            }
        });
    });

    refresh_list.run(());

    // Live WebSocket stream with deterministic cleanup on unmount.
    let ws_connected_once = StoredValue::new(false);
    let ws_handle: StoredValue<Option<LiveWsHandle>> = StoredValue::new(None);
    {
        let handle = api::connect_live_ws(
            move |frame| match frame {
                LiveWsFrame::Snapshot {
                    global: next_global,
                    torrents: ticks,
                    history: next_history,
                } => {
                    let _ = global.try_set(next_global);
                    if !next_history.is_empty() {
                        let _ = history.try_set(next_history);
                    }
                    let mut saw_unknown = false;
                    let mut should_reload_tree = false;
                    let active_tree_id = tree_torrent_id.try_get_untracked().flatten();
                    let _ = torrents.try_update(|list| {
                        for tick in &ticks {
                            if let Some(item) = list.iter_mut().find(|t| t.id == tick.id) {
                                let had_zero_files = item.file_count == 0 && item.selected_count == 0;
                                item.apply_live_tick(tick);
                                if had_zero_files
                                    && tick.selected_count > 0
                                    && active_tree_id.as_deref() == Some(tick.id.as_str())
                                {
                                    should_reload_tree = true;
                                }
                            } else {
                                saw_unknown = true;
                            }
                        }
                    });
                    if saw_unknown {
                        refresh_list.try_run(());
                    }
                    if should_reload_tree {
                        let _ = tree_reload_seq.try_update(|n| *n += 1);
                    }
                }
                LiveWsFrame::FileDeltas { torrent_id, deltas } => {
                    if tree_torrent_id.try_get_untracked().flatten().as_deref()
                        != Some(torrent_id.as_str())
                    {
                        return;
                    }
                    let _ = tree_downloaded.try_update(|dl| {
                        for &(fi, bytes, _) in &deltas {
                            let idx = fi as usize;
                            if idx < dl.len() {
                                dl[idx] = bytes;
                            }
                        }
                    });
                    let _ = tree_committed_entries.try_update(|cm| {
                        for (fi, _, entry_opt) in &deltas {
                            let idx = *fi as usize;
                            if idx < cm.len() && entry_opt.is_some() {
                                cm[idx] = entry_opt.clone();
                            }
                        }
                    });
                }
            },
            move |connected| {
                if connected {
                    let _ = ws_connected_once.try_set_value(true);
                    let _ = ws_state.try_set(ConnectionState::Ready);
                } else if ws_connected_once.try_get_value() == Some(true) {
                    let _ = ws_state.try_set(ConnectionState::Reconnecting);
                } else {
                    let _ = ws_state.try_set(ConnectionState::Connecting);
                }
            },
        );
        ws_handle.set_value(Some(handle));
    }
    on_cleanup(move || {
        if let Some(handle) = ws_handle.try_update_value(Option::take).flatten() {
            handle.close();
        }
    });

    // Which torrent currently needs live file-tree data & WebSocket `FileDeltas` subscription.
    let wanted_file_torrent_id = Memo::new(move |_| match stage.get() {
        WorkspaceStage::FileExplorer(id) => Some(id),
        WorkspaceStage::Queue if inspector_tab.get() == InspectorTab::Files => selected_id.get(),
        _ => None,
    });

    // Manage WebSocket `subscribeFiles` + `GET /api/v1/torrents/:id/files` fetch.
    Effect::new(move |_| {
        tree_reload_seq.track();
        let wanted = wanted_file_torrent_id.get();
        if let Some(handle) = ws_handle.try_with_value(|opt| opt.as_ref().map(|h| h.subscribe_files(wanted.clone()))) {
            let _ = handle;
        }
        let Some(tid) = wanted else {
            return;
        };
        let already_loaded = tree_torrent_id.get_untracked().as_deref() == Some(tid.as_str())
            && tree_index.with_untracked(|i| i.as_ref().is_some_and(|x| x.file_count() > 0))
            && tree_error.with_untracked(String::is_empty);
        if already_loaded && tree_reload_seq.get_untracked() == 0 {
            return;
        }
        if let Some(prev) = tree_abort.try_get_value().flatten() {
            prev.abort();
        }
        let ctrl = web_sys::AbortController::new().ok();
        let sig = ctrl.as_ref().map(web_sys::AbortController::signal);
        let sig_check = sig.clone().map(SendWrapper::new);
        let _ = tree_abort.try_set_value(ctrl.map(SendWrapper::new));

        if tree_torrent_id.get_untracked().as_deref() != Some(tid.as_str()) {
            let _ = tree_torrent_id.try_set(Some(tid.clone()));
            let _ = tree_index.try_set(None);
        }
        let _ = tree_loading.try_set(true);
        let _ = tree_error.try_set(String::new());

        spawn_local(async move {
            match api::get_torrent_files(&tid, sig).await {
                Ok(resp) => {
                    if tree_torrent_id.try_get_untracked().flatten().as_deref()
                        != Some(tid.as_str())
                    {
                        return;
                    }
                    let idx = Arc::new(TorrentTreeIndex::from_torrent_files(&resp.dirs, &resp.files));
                    let n = idx.file_count();
                    let sel = decode_selection_spec(&resp.selected_spec, n);
                    let hp = decode_selection_spec(&resp.high_priority_spec, n);
                    let dl: Vec<u64> = resp.files.iter().map(|(_, _, _, d, _)| *d).collect();
                    let cm: Vec<Option<String>> =
                        resp.files.iter().map(|(_, _, _, _, c)| c.clone()).collect();
                    let _ = tree_revision.try_set(resp.revision);
                    let _ = tree_selected.try_set(sel.clone());
                    let _ = tree_committed_selected.try_set(sel);
                    let _ = tree_high_priority.try_set(hp.clone());
                    let _ = tree_committed_high_priority.try_set(hp);
                    let _ = tree_downloaded.try_set(dl);
                    let _ = tree_committed_entries.try_set(cm);
                    let _ = tree_index.try_set(Some(idx));
                    let _ = tree_error.try_set(String::new());
                }
                Err(e) => {
                    if !sig_check.as_ref().is_some_and(|s| s.aborted()) {
                        let _ = tree_error.try_set(e.message);
                    }
                }
            }
            let _ = tree_loading.try_set(false);
        });
    });

    let visible = Memo::new(move |_| {
        torrents.with(|all| visible_torrents(all, &filter.get(), quick_filter.get(), sort.get()))
    });

    let active_torrent = Signal::derive(move || {
        let target_id = match stage.get() {
            WorkspaceStage::FileExplorer(id) => Some(id),
            _ => selected_id.get(),
        };
        let id = target_id?;
        torrents.with(|list| list.iter().find(|t| t.id == id).cloned())
    });

    let upsert_torrent = Callback::new(move |next: TorrentSummary| {
        let _ = torrents.try_update(|list| {
            if let Some(slot) = list.iter_mut().find(|t| t.id == next.id) {
                *slot = next;
            } else {
                list.insert(0, next);
            }
        });
    });

    // Document title tracks active torrent in File Explorer.
    Effect::new(move |_| {
        let title = match stage.get() {
            WorkspaceStage::FileExplorer(_) => active_torrent
                .get()
                .map(|t| format!("{} \u{2014} Torrents \u{2014} Dar", t.name))
                .unwrap_or_else(|| "Torrents \u{2014} Dar".to_owned()),
            WorkspaceStage::Add => "Add torrent \u{2014} Torrents \u{2014} Dar".to_owned(),
            WorkspaceStage::Queue => "Torrents \u{2014} Dar".to_owned(),
        };
        document().set_title(&title);
    });

    // Actions.
    let on_select = Callback::new(move |id: String| {
        selected_id.set(Some(id));
        mobile_details_open.set(true);
    });

    let on_expand_files = Callback::new(move |id: String| {
        selected_id.set(Some(id.clone()));
        stage.set(WorkspaceStage::FileExplorer(id));
    });

    let on_toggle_pause = Callback::new(move |t: TorrentSummary| {
        let csrf = csrf_sv.get_value();
        let pause = !is_paused_state(&t.state);
        spawn_local(async move {
            let res = if pause {
                api::pause_torrent(&csrf, &t.id, t.revision).await
            } else {
                api::resume_torrent(&csrf, &t.id, t.revision).await
            };
            match res {
                Ok(resp) => {
                    upsert_torrent.try_run(resp.torrent);
                }
                Err(e) if e.status == 409 => {
                    refresh_list.try_run(());
                    show_toast.try_run("Transfer updated elsewhere; refreshed.".to_owned());
                }
                Err(e) => {
                    show_toast.try_run(e.message);
                }
            }
        });
    });

    let on_recheck = Callback::new(move |t: TorrentSummary| {
        let csrf = csrf_sv.get_value();
        spawn_local(async move {
            match api::recheck_torrent(&csrf, &t.id, t.revision).await {
                Ok(resp) => {
                    upsert_torrent.try_run(resp.torrent);
                    show_toast.try_run("Piece verification started".to_owned());
                }
                Err(e) => {
                    show_toast.try_run(e.message);
                }
            }
        });
    });

    let on_patch_options =
        Callback::new(move |(t, patch): (TorrentSummary, PatchTorrentRequest)| {
            let csrf = csrf_sv.get_value();
            spawn_local(async move {
                match api::patch_torrent(&csrf, &t.id, t.revision, &patch).await {
                    Ok(resp) => {
                        upsert_torrent.try_run(resp.torrent);
                        show_toast.try_run("Torrent options updated".to_owned());
                    }
                    Err(e) if e.status == 409 => {
                        refresh_list.try_run(());
                        show_toast.try_run("Transfer updated elsewhere; refreshed.".to_owned());
                    }
                    Err(e) => {
                        show_toast.try_run(e.message);
                    }
                }
            });
        });

    let on_apply_files = Callback::new(move |(sel_spec, hp_spec): (String, String)| {
        let Some(tid) = tree_torrent_id.get_untracked() else {
            return;
        };
        let rev = torrents
            .with_untracked(|list| list.iter().find(|t| t.id == tid).map(|t| t.revision))
            .unwrap_or_else(|| tree_revision.get_untracked());
        let csrf = csrf_sv.get_value();
        tree_saving.set(true);
        spawn_local(async move {
            let mut res = api::patch_torrent_files(&csrf, &tid, rev, &sel_spec, &hp_spec).await;
            if let Err(ref e) = res
                && e.status == 409
                && let Ok(fresh) = api::get_torrent(&tid, None).await
            {
                let fresh_rev = fresh.torrent.revision;
                upsert_torrent.try_run(fresh.torrent);
                res = api::patch_torrent_files(&csrf, &tid, fresh_rev, &sel_spec, &hp_spec).await;
            }
            match res {
                Ok(resp) => {
                    let n = tree_index
                        .try_with_untracked(|i| i.as_ref().map_or(0, |x| x.file_count()))
                        .unwrap_or(0);
                    let committed_sel = decode_selection_spec(&sel_spec, n);
                    let committed_hp = decode_selection_spec(&hp_spec, n);
                    let _ = tree_revision.try_set(resp.torrent.revision);
                    let _ = tree_committed_selected.try_set(committed_sel);
                    let _ = tree_committed_high_priority.try_set(committed_hp);
                    upsert_torrent.try_run(resp.torrent);
                    show_toast.try_run("File selection updated".to_owned());
                }
                Err(e) => {
                    show_toast.try_run(e.message);
                }
            }
            let _ = tree_saving.try_set(false);
        });
    });

    let on_discard_files = Callback::new(move |()| {
        tree_selected.set(tree_committed_selected.get_untracked());
        tree_high_priority.set(tree_committed_high_priority.get_untracked());
    });

    let on_bulk_action = Callback::new(move |(action, ids, delete_files): (&'static str, Vec<String>, bool)| {
        if ids.is_empty() {
            return;
        }
        let csrf = csrf_sv.get_value();
        spawn_local(async move {
            let req = BulkTorrentRequest {
                action: action.to_owned(),
                ids: ids.clone(),
                delete_files,
            };
            match api::bulk_action(&csrf, &req).await {
                Ok(_) => {
                    if action == "remove" {
                        let _ = torrents.try_update(|list| list.retain(|t| !ids.contains(&t.id)));
                        let _ = checked_ids.try_set(HashSet::new());
                        if let Some(cur) = selected_id.try_get_untracked().flatten()
                            && ids.contains(&cur)
                        {
                            let _ = selected_id.try_set(None);
                            let _ = mobile_details_open.try_set(false);
                        }
                        if let Some(WorkspaceStage::FileExplorer(fid)) = stage.try_get_untracked()
                            && ids.contains(&fid)
                        {
                            let _ = stage.try_set(WorkspaceStage::Queue);
                        }
                        show_toast.try_run(format!("Removed {} transfers", ids.len()));
                    } else {
                        refresh_list.try_run(());
                        show_toast.try_run(if action == "pause" {
                            "Transfers paused".to_owned()
                        } else {
                            "Transfers resumed".to_owned()
                        });
                    }
                }
                Err(e) => {
                    show_toast.try_run(e.message);
                }
            }
        });
    });

    let on_toggle_alt_speed = Callback::new(move |()| {
        if alt_speed_busy.get_untracked() {
            return;
        }
        let next = !global.with_untracked(|g| g.alt_speed);
        let csrf = csrf_sv.get_value();
        alt_speed_busy.set(true);
        spawn_local(async move {
            match api::set_alt_speed(&csrf, next).await {
                Ok(resp) => {
                    let _ = global.try_update(|g| g.alt_speed = resp.alt_speed);
                    show_toast.try_run(if resp.alt_speed {
                        "Turtle alt-speed enabled".to_owned()
                    } else {
                        "Turtle alt-speed disabled".to_owned()
                    });
                }
                Err(e) => {
                    show_toast.try_run(e.message);
                }
            }
            let _ = alt_speed_busy.try_set(false);
        });
    });

    let confirm_remove = Callback::new(move |()| {
        let Some(target) = remove_modal.get_untracked() else {
            return;
        };
        let delete_files = remove_delete_files.get_untracked();
        remove_busy.set(true);
        let csrf = csrf_sv.get_value();
        match target {
            RemoveTarget::Single(t) => {
                spawn_local(async move {
                    let mut res = api::delete_torrent(&csrf, &t.id, t.revision, delete_files).await;
                    if let Err(ref e) = res
                        && e.status == 409
                        && let Ok(fresh) = api::get_torrent(&t.id, None).await
                    {
                        res = api::delete_torrent(
                            &csrf,
                            &t.id,
                            fresh.torrent.revision,
                            delete_files,
                        )
                        .await;
                    }
                    match res {
                        Ok(resp) => {
                            let _ = torrents.try_update(|list| list.retain(|x| x.id != t.id));
                            let _ = checked_ids.try_update(|set| {
                                set.remove(&t.id);
                            });
                            if selected_id.try_get_untracked().flatten().as_deref()
                                == Some(t.id.as_str())
                            {
                                let _ = selected_id.try_set(None);
                                let _ = mobile_details_open.try_set(false);
                            }
                            if stage.try_get_untracked()
                                == Some(WorkspaceStage::FileExplorer(t.id.clone()))
                            {
                                let _ = stage.try_set(WorkspaceStage::Queue);
                            }
                            let msg = if delete_files && resp.trashed_files > 0 {
                                format!(
                                    "Removed {} and moved {} files to Deleted files",
                                    t.name, resp.trashed_files
                                )
                            } else {
                                format!("Removed {}", t.name)
                            };
                            show_toast.try_run(msg);
                            let _ = remove_modal.try_set(None);
                        }
                        Err(e) => {
                            show_toast.try_run(e.message);
                        }
                    }
                    let _ = remove_busy.try_set(false);
                });
            }
            RemoveTarget::Bulk(ids) => {
                remove_modal.set(None);
                remove_busy.set(false);
                on_bulk_action.run(("remove", ids, delete_files));
            }
        }
    });

    // Single-key keyboard shortcuts outside inputs/dialogs.
    listen(&document(), "keydown", false, move |event| {
        let ke: web_sys::KeyboardEvent = event.unchecked_into();
        if ke.meta_key() || ke.ctrl_key() || ke.alt_key() || ke.default_prevented() {
            return;
        }
        if settings_open.try_get_untracked() == Some(true)
            || remove_modal.try_with_untracked(Option::is_some) == Some(true)
        {
            return;
        }
        if let Some(el) = ke
            .target()
            .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
            && el
                .closest("input,textarea,select,[contenteditable=\"true\"],[role=\"dialog\"],dialog[open]")
                .ok()
                .flatten()
                .is_some()
        {
            return;
        }

        match ke.key().as_str() {
            "n" | "N" => {
                ke.prevent_default();
                let _ = dropped_file.try_set(None);
                let _ = stage.try_set(WorkspaceStage::Add);
            }
            "j" | "J" | "k" | "K" => {
                if stage.try_get_untracked() != Some(WorkspaceStage::Queue) {
                    return;
                }
                let list = visible.try_get_untracked().unwrap_or_default();
                if list.is_empty() {
                    return;
                }
                ke.prevent_default();
                let cur = selected_id.try_get_untracked().flatten();
                let pos = cur
                    .as_deref()
                    .and_then(|id| list.iter().position(|t| t.id == id));
                let next_idx = if ke.key().eq_ignore_ascii_case("j") {
                    match pos {
                        Some(i) => (i + 1).min(list.len() - 1),
                        None => 0,
                    }
                } else {
                    match pos {
                        Some(i) => i.saturating_sub(1),
                        None => list.len() - 1,
                    }
                };
                let _ = selected_id.try_set(Some(list[next_idx].id.clone()));
            }
            " " => {
                if let Some(t) = active_torrent.try_get_untracked().flatten() {
                    ke.prevent_default();
                    on_toggle_pause.try_run(t);
                }
            }
            "f" | "F" => {
                match stage.try_get_untracked() {
                    Some(WorkspaceStage::FileExplorer(_)) => {
                        ke.prevent_default();
                        let _ = stage.try_set(WorkspaceStage::Queue);
                    }
                    Some(WorkspaceStage::Queue) => {
                        if let Some(id) = selected_id.try_get_untracked().flatten() {
                            ke.prevent_default();
                            let _ = stage.try_set(WorkspaceStage::FileExplorer(id));
                        }
                    }
                    _ => {}
                }
            }
            "/" => {
                let in_tree = matches!(
                    stage.try_get_untracked(),
                    Some(WorkspaceStage::FileExplorer(_))
                ) || (stage.try_get_untracked() == Some(WorkspaceStage::Queue)
                    && inspector_tab.try_get_untracked() == Some(InspectorTab::Files)
                    && selected_id.try_with_untracked(Option::is_some) == Some(true));
                if in_tree {
                    ke.prevent_default();
                    let _ = focus_search_trigger.try_update(|n| *n += 1);
                }
            }
            "o" | "O" => {
                if let Some(t) = active_torrent.try_get_untracked().flatten() {
                    ke.prevent_default();
                    navigate(&files_destination_href(&t));
                }
            }
            "x" | "X" => {
                if stage.try_get_untracked() == Some(WorkspaceStage::Queue)
                    && let Some(id) = selected_id.try_get_untracked().flatten()
                {
                    ke.prevent_default();
                    let _ = checked_ids.try_update(|set| {
                        if !set.remove(&id) {
                            set.insert(id);
                        }
                    });
                }
            }
            "a" | "A" => {
                ke.prevent_default();
                on_toggle_alt_speed.try_run(());
            }
            "Escape" => {
                match stage.try_get_untracked() {
                    Some(WorkspaceStage::FileExplorer(_)) | Some(WorkspaceStage::Add) => {
                        ke.prevent_default();
                        let _ = stage.try_set(WorkspaceStage::Queue);
                    }
                    Some(WorkspaceStage::Queue) => {
                        if checked_ids.try_with_untracked(|s| !s.is_empty()) == Some(true) {
                            ke.prevent_default();
                            let _ = checked_ids.try_set(HashSet::new());
                        } else if mobile_details_open.try_get_untracked() == Some(true)
                            && is_phone.try_get_untracked() == Some(true)
                        {
                            ke.prevent_default();
                            let _ = mobile_details_open.try_set(false);
                        }
                    }
                    None => {}
                }
            }
            _ => {}
        }
    });

    let shell_class = move || {
        let mut cls = String::from("app-shell pim-shell torrents-shell");
        match stage.get() {
            WorkspaceStage::FileExplorer(_) => cls.push_str(" is-file-explorer"),
            WorkspaceStage::Add => cls.push_str(" is-add-stage"),
            WorkspaceStage::Queue => {
                let show_details = selected_id.with(Option::is_some)
                    && (!is_phone.get() || mobile_details_open.get());
                if show_details {
                    cls.push_str(" has-pim-details");
                }
            }
        }
        cls
    };

    view! {
        <div
            class=shell_class
            on:dragover=move |ev: web_sys::DragEvent| {
                if stage.get_untracked() != WorkspaceStage::Add {
                    ev.prevent_default();
                    drag_active.set(true);
                }
            }
            on:dragleave=move |ev: web_sys::DragEvent| {
                if ev.related_target().is_none() {
                    drag_active.set(false);
                }
            }
            on:drop=move |ev: web_sys::DragEvent| {
                drag_active.set(false);
                if stage.get_untracked() == WorkspaceStage::Add {
                    return;
                }
                if let Some(dt) = ev.data_transfer()
                    && let Some(files) = dt.files()
                    && let Some(f) = files.get(0)
                    && f.name().to_ascii_lowercase().ends_with(".torrent")
                {
                    ev.prevent_default();
                    dropped_file.set(Some(SendWrapper::new(f)));
                    stage.set(WorkspaceStage::Add);
                }
            }
        >
            <WorkspaceHeader
                app="torrents"
                session=session_sv.get_value()
                on_signed_out=on_signed_out
                on_settings=Callback::new(move |_| settings_open.set(true))
            />

            <div class="pim-workspace">
                <TorrentsSidebar
                    torrents=torrents
                    global=global
                    quota=quota
                    history=history
                    filter=filter
                    alt_speed_busy=alt_speed_busy
                    on_add=Callback::new(move |_| {
                        dropped_file.set(None);
                        stage.set(WorkspaceStage::Add);
                    })
                    on_toggle_alt_speed=on_toggle_alt_speed
                    on_settings=Callback::new(move |_| settings_open.set(true))
                />

                {move || match stage.get() {
                    WorkspaceStage::Add => view! {
                        <AddTorrentStage
                            session=session_sv.get_value()
                            quota=quota
                            initial_file=dropped_file.get_untracked()
                            on_created=Callback::new(move |created: TorrentSummary| {
                                let new_id = created.id.clone();
                                upsert_torrent.run(created);
                                selected_id.set(Some(new_id));
                                dropped_file.set(None);
                                stage.set(WorkspaceStage::Queue);
                                mobile_details_open.set(false);
                                show_toast.run("Torrent added".to_owned());
                            })
                            on_cancel=Callback::new(move |_| {
                                dropped_file.set(None);
                                stage.set(WorkspaceStage::Queue);
                            })
                        />
                    }.into_any(),

                    WorkspaceStage::FileExplorer(_) => {
                        let dest_sig = Signal::derive(move || {
                            active_torrent
                                .get()
                                .map(|t| {
                                    if !t.root_entry_id.is_empty() {
                                        t.root_entry_id
                                    } else {
                                        t.destination_folder_id
                                    }
                                })
                                .unwrap_or_default()
                        });
                        view! {
                            <main class="pim-main torrents-main" tabindex="-1">
                                <header class="torrents-sheet-head">
                                    <button
                                        type="button"
                                        class="torrents-pill-btn"
                                        on:click=move |_| stage.set(WorkspaceStage::Queue)
                                    >
                                        <Icon name="back"/>"Torrents"
                                    </button>
                                    <div class="torrents-head-title">
                                        <h1>
                                            {move || active_torrent.get().map_or_else(|| "File Explorer".to_owned(), |t| t.name)}
                                        </h1>
                                        <div class="torrents-head-sub torrents-num">
                                            {move || {
                                                let t_opt = active_torrent.get();
                                                let sub_cnt = tree_index.with(|i| i.as_ref().map_or(0, |x| x.subfolder_count()));
                                                let file_cnt = tree_index.with(|i| i.as_ref().map_or(0, |x| x.file_count()));
                                                match t_opt {
                                                    Some(t) => format!(
                                                        "{file_cnt} files \u{00b7} {sub_cnt} folders \u{00b7} Destination: {}",
                                                        if t.destination_path.is_empty() { "All files" } else { t.destination_path.as_str() }
                                                    ),
                                                    None => format!("{file_cnt} files \u{00b7} {sub_cnt} folders"),
                                                }
                                            }}
                                        </div>
                                    </div>
                                    {move || active_torrent.get().map(|t| {
                                        let paused = is_paused_state(&t.state);
                                        let t_pause = t.clone();
                                        let href = files_destination_href(&t);
                                        view! {
                                            {t.private.then(|| view! {
                                                <span class="torrents-badge is-private">"Private"</span>
                                            })}
                                            <div class="torrents-head-actions">
                                                <button
                                                    type="button"
                                                    class="torrents-pill-btn"
                                                    on:click=move |_| on_toggle_pause.run(t_pause.clone())
                                                >
                                                    <Icon name=if paused { "play" } else { "pause" }/>
                                                    <span>{if paused { "Resume" } else { "Pause" }}</span>
                                                </button>
                                                <a href=href class="torrents-pill-btn is-tonal">
                                                    "Open in Files \u{2197}"
                                                </a>
                                            </div>
                                        }
                                    })}
                                </header>

                                {move || {
                                    if tree_loading.get() && tree_index.with(Option::is_none) {
                                        return view! {
                                            <div class="torrents-empty">
                                                <p role="status">"Loading torrent file tree\u{2026}"</p>
                                            </div>
                                        }.into_any();
                                    }
                                    if !tree_error.with(String::is_empty) {
                                        return view! {
                                            <div class="torrents-empty">
                                                <p role="alert">{tree_error.get()}</p>
                                                <button
                                                    type="button"
                                                    class="torrents-pill-btn is-tonal"
                                                    on:click=move |_| tree_reload_seq.update(|n| *n += 1)
                                                >
                                                    "Try again"
                                                </button>
                                            </div>
                                        }.into_any();
                                    }
                                    if tree_index.with(Option::is_some) {
                                        let idx_sig = Signal::derive(move || {
                                            tree_index
                                                .get()
                                                .unwrap_or_else(|| Arc::new(TorrentTreeIndex::default()))
                                        });
                                        return view! {
                                            <TorrentFileTree
                                                index=idx_sig
                                                selected=tree_selected
                                                high_priority=tree_high_priority
                                                committed_selected=Signal::derive(move || tree_committed_selected.get())
                                                committed_high_priority=Signal::derive(move || tree_committed_high_priority.get())
                                                downloaded_map=tree_downloaded
                                                committed_map=tree_committed_entries
                                                destination_folder_id=dest_sig
                                                quota=Signal::derive(move || quota.get())
                                                mode=FileTreeMode::FullStage
                                                busy=Signal::derive(move || tree_saving.get())
                                                show_folder_rail=show_folder_rail
                                                on_apply=on_apply_files
                                                on_discard=on_discard_files
                                                focus_search_trigger=focus_search_trigger
                                            />
                                        }.into_any();
                                    }
                                    view! {
                                        <div class="torrents-empty">
                                            <h2>"Waiting for torrent metadata"</h2>
                                            <p>"Files will appear automatically once peers deliver the torrent metadata."</p>
                                        </div>
                                    }.into_any()
                                }}
                            </main>
                        }.into_any()
                    }

                    WorkspaceStage::Queue => view! {
                        <main class="pim-main torrents-main" tabindex="-1">
                            <ConnectionStatus state=Signal::derive(move || ws_state.get())/>

                            {move || (!load_error.with(String::is_empty)).then(|| view! {
                                <div class="torrents-banner" role="alert">
                                    <span>{load_error.get()}</span>
                                    <button
                                        type="button"
                                        class="torrents-pill-btn"
                                        on:click=move |_| refresh_list.run(())
                                    >
                                        "Try again"
                                    </button>
                                </div>
                            })}

                            <TorrentsList
                                torrents=torrents
                                visible=visible
                                filter=filter
                                quick_filter=quick_filter
                                sort=sort
                                selected_id=selected_id
                                checked_ids=checked_ids
                                loaded=loaded
                                drag_active=drag_active
                                on_select=on_select
                                on_expand_files=on_expand_files
                                on_toggle_pause=on_toggle_pause
                                on_request_remove=Callback::new(move |t: TorrentSummary| {
                                    remove_delete_files.set(false);
                                    remove_modal.set(Some(RemoveTarget::Single(t)));
                                })
                                on_bulk_pause=Callback::new(move |ids: Vec<String>| {
                                    on_bulk_action.run(("pause", ids, false));
                                })
                                on_bulk_resume=Callback::new(move |ids: Vec<String>| {
                                    on_bulk_action.run(("resume", ids, false));
                                })
                                on_bulk_remove=Callback::new(move |ids: Vec<String>| {
                                    remove_delete_files.set(false);
                                    remove_modal.set(Some(RemoveTarget::Bulk(ids)));
                                })
                                on_add=Callback::new(move |_| {
                                    dropped_file.set(None);
                                    stage.set(WorkspaceStage::Add);
                                })
                            />
                        </main>

                        <Show when=move || selected_id.with(Option::is_some)>
                            <aside
                                class="pim-details torrents-details"
                                role="complementary"
                                aria-label="Torrent details"
                            >
                                <TorrentInspector
                                    torrent=active_torrent
                                    tab=inspector_tab
                                    quota=quota
                                    tree_index=tree_index
                                    tree_selected=tree_selected
                                    tree_committed_selected=tree_committed_selected
                                    tree_high_priority=tree_high_priority
                                    tree_committed_high_priority=tree_committed_high_priority
                                    tree_downloaded=tree_downloaded
                                    tree_committed_entries=tree_committed_entries
                                    tree_loading=tree_loading
                                    tree_error=tree_error
                                    tree_saving=tree_saving
                                    show_folder_rail=show_folder_rail
                                    focus_search_trigger=focus_search_trigger
                                    on_close=Callback::new(move |_| {
                                        mobile_details_open.set(false);
                                        if !is_phone.get_untracked() {
                                            selected_id.set(None);
                                        }
                                    })
                                    on_expand_files=on_expand_files
                                    on_toggle_pause=on_toggle_pause
                                    on_recheck=on_recheck
                                    on_patch_options=on_patch_options
                                    on_request_remove=Callback::new(move |t: TorrentSummary| {
                                        remove_delete_files.set(false);
                                        remove_modal.set(Some(RemoveTarget::Single(t)));
                                    })
                                    on_apply_files=on_apply_files
                                    on_discard_files=on_discard_files
                                    on_retry_files=Callback::new(move |_| {
                                        tree_reload_seq.update(|n| *n += 1);
                                    })
                                />
                            </aside>
                        </Show>
                    }.into_any(),
                }}
            </div>

            {move || settings_open.get().then(|| view! {
                <TorrentsSettings
                    session=session_sv.get_value()
                    on_close=Callback::new(move |_| settings_open.set(false))
                />
            })}

            {move || remove_modal.get().map(|target| {
                let (title, summary) = match &target {
                    RemoveTarget::Single(t) => (
                        format!("Remove {}?", t.name),
                        format!(
                            "Removing \"{}\" clears the transfer and temporary staging data. Files already saved to Dar Files stay intact unless you opt in below.",
                            t.name
                        ),
                    ),
                    RemoveTarget::Bulk(ids) => (
                        format!("Remove {} transfers?", ids.len()),
                        format!(
                            "Removing {} selected transfers clears their queue entries and temporary staging data. Saved files in Dar Files stay intact unless you opt in below.",
                            ids.len()
                        ),
                    ),
                };
                view! {
                    <Dialog
                        title=title
                        on_close=Callback::new(move |_| {
                            if !remove_busy.get_untracked() {
                                remove_modal.set(None);
                            }
                        })
                    >
                        <p>{summary.clone()}</p>
                        <label class="ui-switch">
                            <span>"Also move saved files in Dar Files to Deleted files"</span>
                            <input
                                type="checkbox"
                                prop:checked=move || remove_delete_files.get()
                                disabled=move || remove_busy.get()
                                on:change=move |ev| remove_delete_files.set(event_target_checked(&ev))
                            />
                        </label>
                        <div class="dialog-actions">
                            <button
                                type="button"
                                class="secondary-button"
                                disabled=move || remove_busy.get()
                                on:click=move |_| remove_modal.set(None)
                            >
                                "Cancel"
                            </button>
                            <button
                                type="button"
                                class="danger-button"
                                disabled=move || remove_busy.get()
                                on:click=move |_| confirm_remove.run(())
                            >
                                {move || if remove_busy.get() { "Removing\u{2026}" } else { "Remove" }}
                            </button>
                        </div>
                    </Dialog>
                }
            })}

            <div class="settings-toast-region" role="status" aria-live="polite">
                {move || toast.get().map(|n| view! {
                    <div class="settings-toast"><span>{n.message}</span></div>
                })}
            </div>
        </div>
    }
}
