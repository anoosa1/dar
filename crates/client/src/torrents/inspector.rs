//! Right-hand Torrent Inspector pane with Overview (piece map, Swarm -> Staging -> Dar Files
//! pipeline, destination link, stats, quick options), Files (compact `TorrentFileTree`),
//! and Peers (live tracker & peer tables from `GET /api/v1/torrents/:id`).

use std::sync::Arc;

use leptos::prelude::*;
use leptos::task::spawn_local;
use send_wrapper::SendWrapper;

use crate::icons::Icon;
use crate::torrents::api;
use crate::torrents::file_tree::{FileTreeMode, TorrentFileTree};
use crate::torrents::list::{
    files_destination_href, is_paused_state, progress_class, progress_pct, state_badge_class,
    state_label,
};
use crate::torrents::model::{
    PatchTorrentRequest, PeerInfo, QuotaInfo, TorrentSummary, TrackerInfo, format_bytes,
    format_eta, format_speed,
};
use crate::torrents::tree_index::TorrentTreeIndex;
use crate::ui::window;

/// Active tab inside the right-hand Torrent Inspector.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum InspectorTab {
    #[default]
    Overview,
    Files,
    Peers,
}

/// Resamples a torrent's variable-length `piece_map` (e.g. 32 or 48 buckets, values 0..=4)
/// into the 32 grid cells rendered by `.torrents-piece-map`.
fn resample_piece_map(raw: &[u8]) -> [u8; 32] {
    let mut cells = [0u8; 32];
    if raw.is_empty() {
        return cells;
    }
    let len = raw.len();
    for (i, cell) in cells.iter_mut().enumerate() {
        let start = (i * len) / 32;
        let end = (((i + 1) * len) / 32).max(start + 1).min(len);
        let sum: u32 = raw[start..end].iter().map(|&v| v.min(4) as u32).sum();
        let count = (end - start).max(1) as u32;
        *cell = ((sum + count / 2) / count).min(4) as u8;
    }
    cells
}

fn piece_cell_class(level: u8) -> &'static str {
    match level {
        1 => "torrents-piece-cell is-lvl-1",
        2 => "torrents-piece-cell is-lvl-2",
        3 => "torrents-piece-cell is-lvl-3",
        4.. => "torrents-piece-cell is-lvl-4",
        _ => "torrents-piece-cell",
    }
}

fn short_hash(hash: &str) -> String {
    if hash.len() > 16 {
        format!("{}\u{2026}{}", &hash[..8], &hash[hash.len() - 6..])
    } else {
        hash.to_owned()
    }
}

#[component]
pub fn TorrentInspector(
    torrent: Signal<Option<TorrentSummary>>,
    tab: RwSignal<InspectorTab>,
    quota: RwSignal<QuotaInfo>,
    tree_index: RwSignal<Option<Arc<TorrentTreeIndex>>>,
    tree_selected: RwSignal<Vec<bool>>,
    tree_committed_selected: RwSignal<Vec<bool>>,
    tree_high_priority: RwSignal<Vec<bool>>,
    tree_committed_high_priority: RwSignal<Vec<bool>>,
    tree_downloaded: RwSignal<Vec<u64>>,
    tree_committed_entries: RwSignal<Vec<Option<String>>>,
    tree_loading: RwSignal<bool>,
    tree_error: RwSignal<String>,
    tree_saving: RwSignal<bool>,
    show_folder_rail: RwSignal<bool>,
    focus_search_trigger: RwSignal<u32>,
    on_close: Callback<()>,
    on_expand_files: Callback<String>,
    on_toggle_pause: Callback<TorrentSummary>,
    on_recheck: Callback<TorrentSummary>,
    on_patch_options: Callback<(TorrentSummary, PatchTorrentRequest)>,
    on_request_remove: Callback<TorrentSummary>,
    on_apply_files: Callback<(String, String)>,
    on_discard_files: Callback<()>,
    on_retry_files: Callback<()>,
) -> impl IntoView {
    let trackers: RwSignal<Vec<TrackerInfo>> = RwSignal::new(Vec::new());
    let peers: RwSignal<Vec<PeerInfo>> = RwSignal::new(Vec::new());
    let peers_loading = RwSignal::new(false);
    let peers_error = RwSignal::new(String::new());
    let peers_refresh = RwSignal::new(0u32);
    let copied_hash = RwSignal::new(false);
    let ratio_draft = RwSignal::new(String::new());
    let ratio_torrent_id = StoredValue::new(String::new());

    // Keep ratio draft synced when selected torrent changes.
    Effect::new(move |_| {
        if let Some(t) = torrent.get()
            && ratio_torrent_id.get_value() != t.id
        {
            ratio_torrent_id.set_value(t.id.clone());
            let _ = ratio_draft.try_set(if t.ratio_limit > 0.0 {
                format!("{:.2}", t.ratio_limit)
            } else {
                "0".to_owned()
            });
        }
    });

    // Fetch live trackers & peers whenever Peers tab is active for a torrent.
    let peers_abort: StoredValue<Option<SendWrapper<web_sys::AbortController>>> =
        StoredValue::new(None);
    on_cleanup(move || {
        if let Some(ctrl) = peers_abort.try_get_value().flatten() {
            ctrl.abort();
        }
    });

    Effect::new(move |_| {
        peers_refresh.track();
        let active_tab = tab.get();
        let tid = torrent.with(|t| t.as_ref().map(|x| x.id.clone()));
        if active_tab != InspectorTab::Peers {
            return;
        }
        let Some(id) = tid else {
            return;
        };
        if let Some(prev) = peers_abort.get_value() {
            prev.abort();
        }
        let ctrl = web_sys::AbortController::new().ok();
        let sig = ctrl.as_ref().map(web_sys::AbortController::signal);
        let sig_check = sig.clone().map(SendWrapper::new);
        peers_abort.set_value(ctrl.map(SendWrapper::new));
        peers_loading.set(true);
        peers_error.set(String::new());

        spawn_local(async move {
            match api::get_torrent(&id, sig).await {
                Ok(detail) => {
                    let _ = trackers.try_set(detail.trackers);
                    let _ = peers.try_set(detail.peers);
                    let _ = peers_error.try_set(String::new());
                }
                Err(e) => {
                    if !sig_check.as_ref().is_some_and(|s| s.aborted()) {
                        let _ = peers_error.try_set(e.message);
                    }
                }
            }
            let _ = peers_loading.try_set(false);
        });
    });

    view! {
        {move || {
            let Some(t) = torrent.get() else {
                return view! {
                    <div class="torrents-empty">
                        <h2>"Select a torrent"</h2>
                        <p>"Choose a transfer from the queue to inspect progress, files, and peers."</p>
                    </div>
                }.into_any();
            };

            let tid_expand = t.id.clone();
            let tid_expand2 = t.id.clone();
            let t_pause = t.clone();
            let t_remove = t.clone();
            let t_recheck = t.clone();
            let t_recheck_err = t.clone();
            let t_resume_err = t.clone();
            let t_seq = t.clone();
            let t_ratio = t.clone();
            let paused = is_paused_state(&t.state);
            let files_href = files_destination_href(&t);
            let files_href_card = files_href.clone();
            let pct = progress_pct(&t);
            let badge_cls = state_badge_class(&t.state);
            let badge_txt = state_label(&t.state);
            let prog_cls = progress_class(&t.state, pct);
            let dest_label = if t.destination_path.is_empty() {
                "All files".to_owned()
            } else {
                t.destination_path.clone()
            };
            let dest_label_card = dest_label.clone();
            let file_count = t.file_count;
            let peer_count = t.peers;
            let seed_count = t.seeds;
            let ratio_val = t.ratio();
            let ratio_limit = t.ratio_limit;
            let sequential = t.sequential;
            let hash_full = t.info_hash.clone();
            let hash_copy = hash_full.clone();
            let is_private = t.private;
            let piece_cells = resample_piece_map(&t.piece_map);
            let err_msg = t.error.clone();
            let is_err = t.state == "error" || !err_msg.is_empty();
            let committed_cnt = t.committed_count;
            let selected_cnt = t.selected_count.max(if t.file_count > 0 { t.file_count } else { 0 });
            let downloaded_bytes = t.downloaded_bytes;
            let uploaded_bytes = t.uploaded_bytes;
            let selected_bytes = if t.selected_bytes > 0.0 { t.selected_bytes } else { t.total_bytes };
            let down_bps = t.down_bps;
            let up_bps = t.up_bps;
            let eta_secs = t.eta_seconds;

            view! {
                <header class="torrents-sheet-head">
                    <button
                        type="button"
                        class="icon-button"
                        aria-label="Back to queue"
                        title="Close details"
                        on:click=move |_| { on_close.try_run(()); }
                    >
                        <Icon name="back"/>
                    </button>
                    <div class="torrents-head-title">
                        <h2 title=t.name.clone()>{t.name.clone()}</h2>
                        <div class="torrents-head-sub">{dest_label}</div>
                    </div>
                    <div class="torrents-head-actions">
                        <button
                            type="button"
                            class="torrents-pill-btn is-tonal"
                            title="Expand full-stage File Explorer (F)"
                            aria-label="Expand full-stage File Explorer"
                            on:click=move |_| { on_expand_files.try_run(tid_expand.clone()); }
                        >
                            <Icon name="expand"/>
                            <span>"\u{2922}"</span>
                        </button>
                        <button
                            type="button"
                            class="icon-button"
                            aria-label=if paused { "Resume torrent" } else { "Pause torrent" }
                            title=if paused { "Resume" } else { "Pause" }
                            on:click=move |_| { on_toggle_pause.try_run(t_pause.clone()); }
                        >
                            <Icon name=if paused { "play" } else { "pause" }/>
                        </button>
                        <a
                            href=files_href
                            class="icon-button"
                            aria-label="Open destination in Dar Files"
                            title="Open in Files"
                        >
                            <Icon name="external"/>
                        </a>
                        <button
                            type="button"
                            class="icon-button"
                            aria-label="Remove torrent"
                            title="Remove"
                            on:click=move |_| { on_request_remove.try_run(t_remove.clone()); }
                        >
                            <Icon name="trash"/>
                        </button>
                        <button
                            type="button"
                            class="icon-button"
                            aria-label="Close inspector"
                            title="Close"
                            on:click=move |_| { on_close.try_run(()); }
                        >
                            <Icon name="close"/>
                        </button>
                    </div>
                </header>

                <div class="torrents-tabs" role="tablist" aria-label="Torrent details">
                    <button
                        type="button"
                        role="tab"
                        class=move || if tab.get() == InspectorTab::Overview { "torrents-tab is-active" } else { "torrents-tab" }
                        aria-selected=move || (tab.get() == InspectorTab::Overview).to_string()
                        on:click=move |_| tab.set(InspectorTab::Overview)
                    >
                        "Overview"
                    </button>
                    <button
                        type="button"
                        role="tab"
                        class=move || if tab.get() == InspectorTab::Files { "torrents-tab is-active" } else { "torrents-tab" }
                        aria-selected=move || (tab.get() == InspectorTab::Files).to_string()
                        on:click=move |_| tab.set(InspectorTab::Files)
                    >
                        {format!("Files ({file_count})")}
                    </button>
                    <button
                        type="button"
                        role="tab"
                        class=move || if tab.get() == InspectorTab::Peers { "torrents-tab is-active" } else { "torrents-tab" }
                        aria-selected=move || (tab.get() == InspectorTab::Peers).to_string()
                        on:click=move |_| tab.set(InspectorTab::Peers)
                    >
                        {format!("Peers ({peer_count})")}
                    </button>
                </div>

                {move || match tab.get() {
                    InspectorTab::Overview => {
                        let t_recheck_o = t_recheck.clone();
                        let t_recheck_e = t_recheck_err.clone();
                        let t_resume_e = t_resume_err.clone();
                        let t_seq_o = t_seq.clone();
                        let t_ratio_o = t_ratio.clone();
                        let hash_full_o = hash_full.clone();
                        let hash_copy_o = hash_copy.clone();
                        let files_href_o = files_href_card.clone();
                        let dest_label_o = dest_label_card.clone();
                        let err_msg_o = err_msg.clone();

                        view! {
                            <div class="torrents-inspector-body" role="tabpanel" aria-label="Overview">
                                {is_err.then(|| view! {
                                    <div class="torrents-banner" role="alert">
                                        <span>{if err_msg_o.is_empty() { "Transfer encountered an error.".to_owned() } else { err_msg_o }}</span>
                                        <div class="torrents-head-actions">
                                            <button
                                                type="button"
                                                class="torrents-pill-btn"
                                                on:click=move |_| { on_toggle_pause.try_run(t_resume_e.clone()); }
                                            >
                                                "Retry"
                                            </button>
                                            <button
                                                type="button"
                                                class="torrents-pill-btn"
                                                on:click=move |_| { on_recheck.try_run(t_recheck_e.clone()); }
                                            >
                                                "Recheck"
                                            </button>
                                        </div>
                                    </div>
                                })}

                                <section class="property-card" aria-label="Piece progress">
                                    <h3>{format!("Pieces \u{00b7} {pct}%")}</h3>
                                    <div class="property">
                                        <div>
                                            <div class="torrents-piece-map" role="img" aria-label=format!("Piece completion {pct}%")>
                                                {piece_cells.into_iter().map(|lvl| view! {
                                                    <span class=piece_cell_class(lvl)></span>
                                                }).collect_view()}
                                            </div>
                                            <progress class=prog_cls max="100" value=pct.to_string()/>
                                        </div>
                                    </div>
                                </section>

                                <section class="property-card" aria-label="Pipeline">
                                    <h3>"Pipeline"</h3>
                                    <div class="property">
                                        <Icon name="activity"/>
                                        <div>
                                            <span>"Swarm \u{2192} Staging \u{2192} Dar Files"</span>
                                            <small class="torrents-num">
                                                {format!(
                                                    "{peer_count} peers ({seed_count} seeds) \u{00b7} {} / {} staged \u{00b7} {committed_cnt}/{selected_cnt} in Files",
                                                    format_bytes(downloaded_bytes),
                                                    format_bytes(selected_bytes),
                                                )}
                                            </small>
                                        </div>
                                        <span class=badge_cls>{badge_txt}</span>
                                    </div>
                                    <div class="property">
                                        <Icon name="folder"/>
                                        <div>
                                            <span>{dest_label_o}</span>
                                            <small>"Destination in Dar Files"</small>
                                        </div>
                                        <a href=files_href_o class="torrents-pill-btn is-tonal">
                                            "Open in Files \u{2197}"
                                        </a>
                                    </div>
                                </section>

                                <section class="property-card" aria-label="Transfer statistics">
                                    <h3>"Transfer"</h3>
                                    <div class="property">
                                        <span class="property-key">"Download"</span>
                                        <span class="property-value torrents-num">
                                            <strong class="torrents-speed-down">{format!("\u{2193} {}", format_speed(down_bps))}</strong>
                                            <small>{format_bytes(downloaded_bytes)}</small>
                                        </span>
                                    </div>
                                    <div class="property">
                                        <span class="property-key">"Upload"</span>
                                        <span class="property-value torrents-num">
                                            <strong class="torrents-speed-up">{format!("\u{2191} {}", format_speed(up_bps))}</strong>
                                            <small>{format_bytes(uploaded_bytes)}</small>
                                        </span>
                                    </div>
                                    <div class="property">
                                        <span class="property-key">"Ratio"</span>
                                        <span class="property-value torrents-num">
                                            <span>{format!("{ratio_val:.2}")}</span>
                                            <small>{if ratio_limit > 0.0 { format!("Limit {ratio_limit:.2}") } else { "No limit".to_owned() }}</small>
                                        </span>
                                    </div>
                                    <div class="property">
                                        <span class="property-key">"ETA"</span>
                                        <span class="property-value torrents-num">{format_eta(eta_secs)}</span>
                                    </div>
                                    <div class="property">
                                        <span class="property-key">"Info hash"</span>
                                        <span class="property-value">
                                            <code class="torrents-mono" title=hash_full_o>{short_hash(&hash_copy_o)}</code>
                                            <button
                                                type="button"
                                                class="text-button"
                                                on:click=move |_| {
                                                    let h = hash_copy_o.clone();
                                                    let cb = window().navigator().clipboard();
                                                    if !cb.is_undefined() && !cb.is_null() {
                                                        let p = cb.write_text(&h);
                                                        spawn_local(async move {
                                                            let _ = wasm_bindgen_futures::JsFuture::from(p).await;
                                                            let _ = copied_hash.try_set(true);
                                                            crate::sleep(1600).await;
                                                            let _ = copied_hash.try_set(false);
                                                        });
                                                    }
                                                }
                                            >
                                                {move || if copied_hash.get() { "Copied" } else { "Copy" }}
                                            </button>
                                        </span>
                                    </div>
                                    <div class="property">
                                        <span class="property-key">"Privacy"</span>
                                        <span class="property-value">
                                            {if is_private {
                                                view! { <span class="torrents-badge is-private">"Private \u{00b7} No DHT"</span> }.into_any()
                                            } else {
                                                view! { <span class="torrents-badge">"DHT + PEX"</span> }.into_any()
                                            }}
                                        </span>
                                    </div>
                                </section>

                                <section class="property-card" aria-label="Quick options">
                                    <h3>"Options"</h3>
                                    <div class="property">
                                        <span class="property-key">"Order"</span>
                                        <span class="property-value">
                                            <button
                                                type="button"
                                                class=if sequential { "torrents-pill-btn is-tonal" } else { "torrents-pill-btn" }
                                                aria-pressed=sequential.to_string()
                                                on:click=move |_| {
                                                    on_patch_options.try_run((
                                                        t_seq_o.clone(),
                                                        PatchTorrentRequest {
                                                            sequential: Some(!sequential),
                                                            ..Default::default()
                                                        },
                                                    ));
                                                }
                                            >
                                                {if sequential { "Sequential: On" } else { "Sequential: Off" }}
                                            </button>
                                        </span>
                                    </div>
                                    <div class="property">
                                        <span class="property-key">"Ratio cap"</span>
                                        <span class="property-value">
                                            <input
                                                type="text"
                                                inputmode="decimal"
                                                aria-label="Seed ratio limit"
                                                placeholder="0 = unlimited"
                                                prop:value=move || ratio_draft.get()
                                                on:input=move |ev| ratio_draft.set(event_target_value(&ev))
                                            />
                                            <button
                                                type="button"
                                                class="torrents-pill-btn"
                                                on:click=move |_| {
                                                    if let Ok(val) = ratio_draft.get_untracked().trim().parse::<f64>()
                                                        && val.is_finite()
                                                        && val >= 0.0
                                                    {
                                                        on_patch_options.try_run((
                                                            t_ratio_o.clone(),
                                                            PatchTorrentRequest {
                                                                ratio_limit: Some(val),
                                                                ..Default::default()
                                                            },
                                                        ));
                                                    }
                                                }
                                            >
                                                "Save"
                                            </button>
                                        </span>
                                    </div>
                                    <div class="property">
                                        <span class="property-key">"Integrity"</span>
                                        <span class="property-value">
                                            <button
                                                type="button"
                                                class="torrents-pill-btn"
                                                on:click=move |_| { on_recheck.try_run(t_recheck_o.clone()); }
                                            >
                                                <Icon name="refresh"/>"Verify pieces"
                                            </button>
                                        </span>
                                    </div>
                                </section>
                            </div>
                        }.into_any()
                    }

                    InspectorTab::Files => {
                        let expand_id = tid_expand2.clone();
                        let dest_sig = Signal::derive(move || {
                            torrent.with(|t| {
                                t.as_ref()
                                    .map(|x| {
                                        if !x.root_entry_id.is_empty() {
                                            x.root_entry_id.clone()
                                        } else {
                                            x.destination_folder_id.clone()
                                        }
                                    })
                                    .unwrap_or_default()
                            })
                        });
                        if tree_loading.get() && tree_index.with(Option::is_none) {
                            return view! {
                                <div class="torrents-empty">
                                    <p role="status">"Loading torrent files\u{2026}"</p>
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
                                        on:click=move |_| { on_retry_files.try_run(()); }
                                    >
                                        "Try again"
                                    </button>
                                </div>
                            }.into_any();
                        }
                        if file_count == 0 && tree_index.with(|i| i.as_ref().is_none_or(|x| x.file_count() == 0)) {
                            return view! {
                                <div class="torrents-empty">
                                    <h2>"Waiting for metadata"</h2>
                                    <p>"The file list will appear automatically once peers deliver the torrent info dictionary."</p>
                                </div>
                            }.into_any();
                        }
                        if tree_index.with(Option::is_some) {
                            let idx_sig = Signal::derive(move || {
                                tree_index.get().unwrap_or_else(|| Arc::new(TorrentTreeIndex::default()))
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
                                    mode=FileTreeMode::CompactInspector
                                    busy=Signal::derive(move || tree_saving.get())
                                    show_folder_rail=show_folder_rail
                                    on_apply=on_apply_files
                                    on_discard=on_discard_files
                                    on_expand_full_stage=Callback::new(move |_| {
                                        on_expand_files.try_run(expand_id.clone());
                                    })
                                    focus_search_trigger=focus_search_trigger
                                />
                            }.into_any();
                        }
                        view! {
                            <div class="torrents-empty">
                                <p role="status">"Preparing file tree\u{2026}"</p>
                            </div>
                        }.into_any()
                    }

                    InspectorTab::Peers => {
                        view! {
                            <div class="torrents-inspector-body" role="tabpanel" aria-label="Trackers and peers">
                                <div class="torrents-card-row">
                                    <span class="torrents-speed-meta">
                                        {move || format!("{} trackers \u{00b7} {} connected peers", trackers.with(Vec::len), peers.with(Vec::len))}
                                    </span>
                                    <button
                                        type="button"
                                        class="torrents-pill-btn"
                                        disabled=move || peers_loading.get()
                                        on:click=move |_| peers_refresh.update(|n| *n += 1)
                                    >
                                        <Icon name="refresh"/>
                                        <span>{move || if peers_loading.get() { "Refreshing\u{2026}" } else { "Refresh" }}</span>
                                    </button>
                                </div>

                                {move || (!peers_error.with(String::is_empty)).then(|| view! {
                                    <div class="torrents-banner" role="alert">
                                        <span>{peers_error.get()}</span>
                                    </div>
                                })}

                                <section class="property-card" aria-label="Trackers">
                                    <h3>"Trackers"</h3>
                                    {move || {
                                        let list = trackers.get();
                                        if list.is_empty() {
                                            return view! {
                                                <div class="property">
                                                    <small>"No trackers reported yet."</small>
                                                </div>
                                            }.into_any();
                                        }
                                        list.into_iter().map(|tr| {
                                            let status_cls = match tr.status.to_lowercase().as_str() {
                                                "working" | "ok" | "active" => "torrents-badge is-committed",
                                                "error" | "failed" => "torrents-badge is-error",
                                                _ => "torrents-badge",
                                            };
                                            view! {
                                                <div class="property">
                                                    <div>
                                                        <span class="torrents-mono">{tr.url}</span>
                                                        <small class="torrents-num">
                                                            {format!("Tier {} \u{00b7} {} seeds \u{00b7} {} peers{}", tr.tier, tr.seeds, tr.peers, if tr.message.is_empty() { String::new() } else { format!(" \u{00b7} {}", tr.message) })}
                                                        </small>
                                                    </div>
                                                    <span class=status_cls>{if tr.status.is_empty() { "Idle".to_owned() } else { tr.status }}</span>
                                                </div>
                                            }
                                        }).collect_view().into_any()
                                    }}
                                </section>

                                <section class="property-card" aria-label="Connected peers">
                                    <h3>"Connected peers"</h3>
                                    {move || {
                                        let list = peers.get();
                                        if list.is_empty() {
                                            return view! {
                                                <div class="property">
                                                    <small>{if peers_loading.get() { "Loading peers\u{2026}" } else { "No connected peers right now." }}</small>
                                                </div>
                                            }.into_any();
                                        }
                                        list.into_iter().map(|peer| {
                                            let pct = if peer.progress > 1.0 {
                                                peer.progress.clamp(0.0, 100.0).round() as u8
                                            } else {
                                                (peer.progress * 100.0).clamp(0.0, 100.0).round() as u8
                                            };
                                            view! {
                                                <div class="property">
                                                    <div>
                                                        <span class="torrents-mono">{peer.addr}</span>
                                                        <small class="torrents-num">
                                                            {format!(
                                                                "{} \u{00b7} {pct}% \u{00b7} \u{2193} {} \u{00b7} \u{2191} {}",
                                                                if peer.client.is_empty() { "Peer" } else { peer.client.as_str() },
                                                                format_speed(peer.down_bps),
                                                                format_speed(peer.up_bps),
                                                            )}
                                                        </small>
                                                    </div>
                                                    {(!peer.flags.is_empty()).then(|| view! {
                                                        <span class="torrents-badge torrents-mono">{peer.flags}</span>
                                                    })}
                                                </div>
                                            }
                                        }).collect_view().into_any()
                                    }}
                                </section>
                            </div>
                        }.into_any()
                    }
                }}
            }.into_any()
        }}
    }
}
