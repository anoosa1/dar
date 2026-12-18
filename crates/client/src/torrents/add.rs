//! Full-stage split Add Torrent view: `.torrent` file (parsed via `POST /api/v1/torrents/parse`
//! into a zero-lag pre-download `TorrentFileTree`) or Magnet URI, with Dar Files `FolderPicker`,
//! live quota impact meter, and transfer options.

use std::sync::Arc;

use leptos::html;
use leptos::prelude::*;
use leptos::task::spawn_local;
use send_wrapper::SendWrapper;
use wasm_bindgen::JsCast;

use crate::api::BrowserSession;
use crate::files::picker::{FolderPicker, Selection as FolderSelection};
use crate::icons::Icon;
use crate::shared::context;
use crate::torrents::api;
use crate::torrents::file_tree::{FileTreeMode, TorrentFileTree};
use crate::torrents::model::{
    AddTorrentOptions, ParseTorrentResponse, QuotaInfo, TorrentSummary, encode_selection_spec,
    format_bytes,
};
use crate::torrents::tree_index::TorrentTreeIndex;
use crate::ui::{listen, window};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AddSourceKind {
    TorrentFile,
    Magnet,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PhoneAddTab {
    Options,
    Files,
}

fn is_phone_viewport() -> bool {
    window()
        .inner_width()
        .ok()
        .and_then(|v| v.as_f64())
        .is_some_and(|w| w <= 800.0)
}

#[component]
pub fn AddTorrentStage(
    session: BrowserSession,
    quota: RwSignal<QuotaInfo>,
    initial_file: Option<SendWrapper<web_sys::File>>,
    on_created: Callback<TorrentSummary>,
    on_cancel: Callback<()>,
) -> impl IntoView {
    let prefs = context().preferences.value.get_untracked();
    let default_folder_id = String::new();
    let default_folder_name = prefs
        .as_ref()
        .and_then(|p| p.torrents_folder.clone())
        .filter(|s| !s.trim().is_empty())
        .map(|s| format!("/{s}"))
        .unwrap_or_else(|| "/downloads".to_owned());
    let default_create_subfolder = prefs
        .as_ref()
        .and_then(|p| p.torrents_create_subfolder)
        .unwrap_or(true);
    let default_ratio = prefs
        .as_ref()
        .and_then(|p| p.torrents_ratio_limit)
        .unwrap_or(2.0);
    let default_seed_minutes = prefs
        .as_ref()
        .and_then(|p| p.torrents_seed_minutes)
        .unwrap_or(0);

    let csrf_sv = StoredValue::new(session.csrf_token);
    let source_kind = RwSignal::new(AddSourceKind::TorrentFile);
    let phone_tab = RwSignal::new(PhoneAddTab::Options);
    let is_phone = RwSignal::new(is_phone_viewport());

    let magnet_uri = RwSignal::new(String::new());
    let picked_file: RwSignal<Option<SendWrapper<web_sys::File>>> = RwSignal::new(None);
    let parsed: RwSignal<Option<ParseTorrentResponse>> = RwSignal::new(None);
    let tree_index: RwSignal<Option<Arc<TorrentTreeIndex>>> = RwSignal::new(None);
    let selected: RwSignal<Vec<bool>> = RwSignal::new(Vec::new());
    let high_priority: RwSignal<Vec<bool>> = RwSignal::new(Vec::new());
    let empty_downloaded: RwSignal<Vec<u64>> = RwSignal::new(Vec::new());
    let empty_committed: RwSignal<Vec<Option<String>>> = RwSignal::new(Vec::new());
    let show_folder_rail = RwSignal::new(false);

    let parse_loading = RwSignal::new(false);
    let parse_error = RwSignal::new(String::new());
    let submit_busy = RwSignal::new(false);
    let submit_error = RwSignal::new(String::new());
    let drop_over = RwSignal::new(false);

    let dest_folder_id = RwSignal::new(default_folder_id);
    let dest_folder_name = RwSignal::new(default_folder_name);
    let picker_open = RwSignal::new(false);
    let create_subfolder = RwSignal::new(default_create_subfolder);
    let start_immediately = RwSignal::new(true);
    let sequential = RwSignal::new(false);
    let ratio_text = RwSignal::new(if default_ratio > 0.0 {
        format!("{default_ratio:.2}")
    } else {
        "0".to_owned()
    });
    let seed_minutes_sv = StoredValue::new(default_seed_minutes);

    let file_input_ref = NodeRef::<html::Input>::new();
    let parse_abort: StoredValue<Option<SendWrapper<web_sys::AbortController>>> =
        StoredValue::new(None);

    on_cleanup(move || {
        if let Some(ctrl) = parse_abort.try_get_value().flatten() {
            ctrl.abort();
        }
    });

    listen(&window(), "resize", false, move |_| {
        let phone = is_phone_viewport();
        if is_phone.try_get_untracked() != Some(phone) {
            let _ = is_phone.try_set(phone);
        }
    });

    let parse_file = Callback::new(move |file: SendWrapper<web_sys::File>| {
        if let Some(prev) = parse_abort.get_value() {
            prev.abort();
        }
        source_kind.set(AddSourceKind::TorrentFile);
        picked_file.set(Some(file.clone()));
        parsed.set(None);
        tree_index.set(None);
        selected.set(Vec::new());
        high_priority.set(Vec::new());
        parse_error.set(String::new());
        submit_error.set(String::new());
        parse_loading.set(true);

        let ctrl = web_sys::AbortController::new().ok();
        let sig = ctrl.as_ref().map(web_sys::AbortController::signal);
        let sig_check = sig.clone().map(SendWrapper::new);
        parse_abort.set_value(ctrl.map(SendWrapper::new));
        let csrf = csrf_sv.get_value();

        spawn_local(async move {
            match api::parse_torrent_file(&csrf, &file, sig).await {
                Ok(resp) => {
                    let idx = Arc::new(TorrentTreeIndex::build(&resp.dirs, &resp.files));
                    let n = idx.file_count();
                    let _ = quota.try_set(resp.quota.clone());
                    let _ = selected.try_set(vec![true; n]);
                    let _ = high_priority.try_set(vec![false; n]);
                    let _ = empty_downloaded.try_set(vec![0u64; n]);
                    let _ = empty_committed.try_set(vec![None; n]);
                    let _ = tree_index.try_set(Some(idx));
                    let _ = parsed.try_set(Some(resp));
                    let _ = parse_error.try_set(String::new());
                }
                Err(e) => {
                    if !sig_check.as_ref().is_some_and(|s| s.aborted()) {
                        let _ = parse_error.try_set(e.message);
                    }
                }
            }
            let _ = parse_loading.try_set(false);
        });
    });

    // If opened by dropping a `.torrent` file on the workspace, parse it immediately.
    if let Some(file) = initial_file {
        parse_file.run(file);
    }

    let selected_stats = Memo::new(move |_| {
        tree_index.with(|opt_idx| {
            let Some(idx) = opt_idx else {
                return (0usize, 0u64);
            };
            selected.with(|sel| {
                let mut cnt = 0usize;
                let mut bytes = 0u64;
                for (i, f) in idx.files.iter().enumerate() {
                    if sel.get(i).copied().unwrap_or(false) {
                        cnt += 1;
                        bytes = bytes.saturating_add(f.size);
                    }
                }
                (cnt, bytes)
            })
        })
    });

    let effective_quota = Signal::derive(move || {
        parsed
            .with(|p| p.as_ref().map(|x| x.quota.clone()))
            .unwrap_or_else(|| quota.get())
    });

    let parse_ratio = move || -> Result<Option<f64>, &'static str> {
        let raw = ratio_text.get_untracked();
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed == "0" || trimmed == "0.0" || trimmed == "0.00" {
            return Ok(None);
        }
        match trimmed.parse::<f64>() {
            Ok(v) if v.is_finite() && v >= 0.0 => Ok(if v == 0.0 { None } else { Some(v) }),
            _ => Err("Ratio limit must be a non-negative number."),
        }
    };

    let do_submit = Callback::new(move |specs: Option<(String, String)>| {
        if submit_busy.get_untracked() {
            return;
        }
        submit_error.set(String::new());
        let ratio_limit = match parse_ratio() {
            Ok(r) => r,
            Err(msg) => {
                submit_error.set(msg.to_owned());
                return;
            }
        };
        let seed_mins = seed_minutes_sv.get_value();
        let seed_minutes_limit = (seed_mins > 0).then_some(seed_mins);
        let dest_id = dest_folder_id.get_untracked();
        let create_sub = create_subfolder.get_untracked();
        let seq = sequential.get_untracked();
        let paused = !start_immediately.get_untracked();
        let csrf = csrf_sv.get_value();

        match source_kind.get_untracked() {
            AddSourceKind::TorrentFile => {
                let Some(file) = picked_file.get_untracked() else {
                    submit_error.set("Choose a .torrent file first.".to_owned());
                    return;
                };
                let (sel_spec, hp_spec) = specs.unwrap_or_else(|| {
                    let sel = selected.get_untracked();
                    let hp = high_priority.get_untracked();
                    let eff_hp: Vec<bool> = sel
                        .iter()
                        .enumerate()
                        .map(|(i, &s)| s && hp.get(i).copied().unwrap_or(false))
                        .collect();
                    (encode_selection_spec(&sel), encode_selection_spec(&eff_hp))
                });
                let options = AddTorrentOptions {
                    magnet: None,
                    destination_folder_id: dest_id,
                    create_subfolder: create_sub,
                    selected_spec: Some(sel_spec),
                    high_priority_spec: Some(hp_spec),
                    sequential: seq,
                    ratio_limit,
                    seed_minutes_limit,
                    paused,
                };
                submit_busy.set(true);
                spawn_local(async move {
                    match api::add_torrent_file(&csrf, &file, &options).await {
                        Ok(resp) => {
                            let _ = submit_busy.try_set(false);
                            on_created.try_run(resp.torrent);
                        }
                        Err(e) => {
                            let _ = submit_error.try_set(e.message);
                            let _ = submit_busy.try_set(false);
                        }
                    }
                });
            }
            AddSourceKind::Magnet => {
                let raw = magnet_uri.get_untracked().trim().to_owned();
                if !raw.starts_with("magnet:?") {
                    submit_error
                        .set("Enter a valid magnet link starting with magnet:?.".to_owned());
                    return;
                }
                let options = AddTorrentOptions {
                    magnet: Some(raw),
                    destination_folder_id: dest_id,
                    create_subfolder: create_sub,
                    selected_spec: None,
                    high_priority_spec: None,
                    sequential: seq,
                    ratio_limit,
                    seed_minutes_limit,
                    paused,
                };
                submit_busy.set(true);
                spawn_local(async move {
                    match api::add_magnet(&csrf, &options).await {
                        Ok(resp) => {
                            let _ = submit_busy.try_set(false);
                            on_created.try_run(resp.torrent);
                        }
                        Err(e) => {
                            let _ = submit_error.try_set(e.message);
                            let _ = submit_busy.try_set(false);
                        }
                    }
                });
            }
        }
    });

    let can_submit = Memo::new(move |_| {
        if submit_busy.get() || parse_loading.get() {
            return false;
        }
        match source_kind.get() {
            AddSourceKind::TorrentFile => {
                let (cnt, bytes) = selected_stats.get();
                parsed.with(Option::is_some)
                    && cnt > 0
                    && !effective_quota.get().would_exceed(bytes as f64)
            }
            AddSourceKind::Magnet => magnet_uri.with(|m| m.trim().starts_with("magnet:?")),
        }
    });

    view! {
        <main
            class="pim-main torrents-main"
            tabindex="-1"
            hidden=move || is_phone.get() && phone_tab.get() == PhoneAddTab::Files
        >
            <header class="torrents-sheet-head">
                <button
                    type="button"
                    class="torrents-pill-btn"
                    on:click=move |_| { on_cancel.try_run(()); }
                >
                    <Icon name="back"/>"Torrents"
                </button>
                <div class="torrents-head-title">
                    <h1>"Add torrent"</h1>
                    <div class="torrents-head-sub">"Pick files before downloading into Dar Files"</div>
                </div>
                <Show when=move || is_phone.get() && parsed.with(Option::is_some)>
                    <button
                        type="button"
                        class="torrents-pill-btn is-tonal"
                        on:click=move |_| phone_tab.set(PhoneAddTab::Files)
                    >
                        {move || format!("Files ({})", selected_stats.get().0)}
                    </button>
                </Show>
            </header>

            <div class="torrents-add-pane">
                <div class="torrents-seg" role="group" aria-label="Torrent source">
                    <button
                        type="button"
                        class=move || if source_kind.get() == AddSourceKind::TorrentFile { "is-active" } else { "" }
                        aria-pressed=move || (source_kind.get() == AddSourceKind::TorrentFile).to_string()
                        on:click=move |_| {
                            source_kind.set(AddSourceKind::TorrentFile);
                            submit_error.set(String::new());
                        }
                    >
                        ".torrent file"
                    </button>
                    <button
                        type="button"
                        class=move || if source_kind.get() == AddSourceKind::Magnet { "is-active" } else { "" }
                        aria-pressed=move || (source_kind.get() == AddSourceKind::Magnet).to_string()
                        on:click=move |_| {
                            source_kind.set(AddSourceKind::Magnet);
                            submit_error.set(String::new());
                        }
                    >
                        "Magnet link"
                    </button>
                </div>

                {move || match source_kind.get() {
                    AddSourceKind::TorrentFile => view! {
                        <div
                            class=move || if drop_over.get() { "torrents-dropzone is-dragover" } else { "torrents-dropzone" }
                            on:click=move |_| {
                                if let Some(el) = file_input_ref.get_untracked() {
                                    el.click();
                                }
                            }
                            on:dragover=move |ev: web_sys::DragEvent| {
                                ev.prevent_default();
                                drop_over.set(true);
                            }
                            on:dragleave=move |_| drop_over.set(false)
                            on:drop=move |ev: web_sys::DragEvent| {
                                ev.prevent_default();
                                ev.stop_propagation();
                                drop_over.set(false);
                                if let Some(dt) = ev.data_transfer()
                                    && let Some(files) = dt.files()
                                    && let Some(f) = files.get(0)
                                {
                                    parse_file.run(SendWrapper::new(f));
                                }
                            }
                        >
                            <input
                                node_ref=file_input_ref
                                type="file"
                                accept=".torrent,application/x-bittorrent"
                                hidden
                                on:change=move |ev| {
                                    if let Some(input) = ev
                                        .target()
                                        .and_then(|t| t.dyn_into::<web_sys::HtmlInputElement>().ok())
                                        && let Some(files) = input.files()
                                        && let Some(f) = files.get(0)
                                    {
                                        parse_file.run(SendWrapper::new(f));
                                    }
                                }
                            />
                            <Icon name="upload"/>
                            {move || if parse_loading.get() {
                                view! { <strong role="status">"Parsing .torrent metadata\u{2026}"</strong> }.into_any()
                            } else if let Some(p) = parsed.get() {
                                let sub_cnt = tree_index.with(|i| i.as_ref().map_or(0, |x| x.subfolder_count()));
                                view! {
                                    <strong>{p.name}</strong>
                                    <span class="torrents-head-sub torrents-num">
                                        {format!("{} files \u{00b7} {sub_cnt} folders \u{00b7} {}", p.file_count, format_bytes(p.total_bytes))}
                                    </span>
                                    {p.private.then(|| view! {
                                        <span class="torrents-badge is-private">"Private BEP-27 \u{00b7} DHT off"</span>
                                    })}
                                }.into_any()
                            } else {
                                view! {
                                    <strong>"Drop a .torrent file or click to browse"</strong>
                                    <span class="torrents-head-sub">"Up to 32 MiB \u{00b7} inspect and select files before starting"</span>
                                }.into_any()
                            }}
                        </div>
                        {move || (!parse_error.with(String::is_empty)).then(|| view! {
                            <div class="torrents-banner" role="alert">
                                <span>{parse_error.get()}</span>
                            </div>
                        })}
                    }.into_any(),

                    AddSourceKind::Magnet => view! {
                        <label class="torrents-add-fields">
                            <span>"Magnet URI"</span>
                            <textarea
                                rows="3"
                                placeholder="magnet:?xt=urn:btih:\u{2026}"
                                prop:value=move || magnet_uri.get()
                                on:input=move |ev| {
                                    magnet_uri.set(event_target_value(&ev));
                                    submit_error.set(String::new());
                                }
                            ></textarea>
                            <small class="torrents-head-sub">
                                "Files can be filtered and selected as soon as swarm metadata arrives."
                            </small>
                        </label>
                    }.into_any(),
                }}

                <section class="property-card" aria-label="Destination in Dar Files">
                    <h3>"Destination in Dar Files"</h3>
                    <div class="property">
                        <Icon name="folder"/>
                        <div>
                            <strong>{move || dest_folder_name.get()}</strong>
                            <small>"Completed files commit zero-copy here"</small>
                        </div>
                        <button
                            type="button"
                            class="torrents-pill-btn"
                            aria-expanded=move || picker_open.get().to_string()
                            on:click=move |_| picker_open.update(|v| *v = !*v)
                        >
                            {move || if picker_open.get() { "Done" } else { "Choose folder" }}
                        </button>
                    </div>
                    <Show when=move || picker_open.get()>
                        <div class="property">
                            <FolderPicker
                                initial_folder_id=dest_folder_id.get_untracked()
                                exclude_ids=vec![]
                                disabled=Signal::derive(move || submit_busy.get())
                                on_change=Callback::new(move |sel: Option<FolderSelection>| {
                                    if let Some(s) = sel {
                                        dest_folder_id.set(s.id);
                                        dest_folder_name.set(s.name);
                                    }
                                })
                            />
                        </div>
                    </Show>
                </section>

                <section class="property-card" aria-label="Quota impact">
                    <h3>"Dar Files quota"</h3>
                    <div class="property">
                        <div class="torrents-add-fields">
                            {move || {
                                let q = effective_quota.get();
                                let (cnt, bytes) = selected_stats.get();
                                let exceeds = q.would_exceed(bytes as f64);
                                let projected_pct = if q.quota > 0.0 {
                                    (((q.used + q.reserved + bytes as f64) / q.quota) * 100.0)
                                        .clamp(0.0, 100.0)
                                        .round() as u8
                                } else {
                                    0
                                };
                                let prog_cls = if exceeds {
                                    "torrents-progress is-error"
                                } else {
                                    "torrents-progress"
                                };
                                view! {
                                    <div class="torrents-card-row torrents-num">
                                        <span>{format!("Selected ({cnt} files)")}</span>
                                        <strong>{format_bytes(bytes as f64)}</strong>
                                    </div>
                                    {(q.quota > 0.0).then(|| view! {
                                        <progress class=prog_cls max="100" value=projected_pct.to_string()/>
                                        <div class="torrents-card-row torrents-num">
                                            <small>{format!("Remaining: {}", format_bytes(q.remaining().unwrap_or(0.0)))}</small>
                                            {if exceeds {
                                                view! { <span class="torrents-badge is-error">"Exceeds quota"</span> }.into_any()
                                            } else {
                                                view! { <span class="torrents-badge is-committed">"\u{2713} Fits quota"</span> }.into_any()
                                            }}
                                        </div>
                                    })}
                                }
                            }}
                        </div>
                    </div>
                </section>

                <section class="property-card" aria-label="Download options">
                    <h3>"Options"</h3>
                    <label class="property">
                        <div>
                            <span>"Create root folder"</span>
                            <small>"Place multi-file torrents inside a named subfolder"</small>
                        </div>
                        <span class="ui-switch">
                            <input
                                type="checkbox"
                                role="switch"
                                prop:checked=move || create_subfolder.get()
                                on:change=move |ev| create_subfolder.set(event_target_checked(&ev))
                            />
                        </span>
                    </label>
                    <label class="property">
                        <div>
                            <span>"Start immediately"</span>
                            <small>"Begin downloading right away instead of adding paused"</small>
                        </div>
                        <span class="ui-switch">
                            <input
                                type="checkbox"
                                role="switch"
                                prop:checked=move || start_immediately.get()
                                on:change=move |ev| start_immediately.set(event_target_checked(&ev))
                            />
                        </span>
                    </label>
                    <label class="property">
                        <div>
                            <span>"Sequential order"</span>
                            <small>"Download pieces in order from first to last"</small>
                        </div>
                        <span class="ui-switch">
                            <input
                                type="checkbox"
                                role="switch"
                                prop:checked=move || sequential.get()
                                on:change=move |ev| sequential.set(event_target_checked(&ev))
                            />
                        </span>
                    </label>
                    <div class="property">
                        <span class="property-key">"Ratio cap"</span>
                        <span class="property-value">
                            <input
                                type="text"
                                inputmode="decimal"
                                aria-label="Seed ratio limit"
                                placeholder="0 = unlimited"
                                prop:value=move || ratio_text.get()
                                on:input=move |ev| ratio_text.set(event_target_value(&ev))
                            />
                        </span>
                    </div>
                </section>

                {move || (!submit_error.with(String::is_empty)).then(|| view! {
                    <div class="torrents-banner" role="alert">
                        <span>{submit_error.get()}</span>
                    </div>
                })}
            </div>

            <footer class="torrents-add-foot">
                <button
                    type="button"
                    class="torrents-pill-btn"
                    disabled=move || submit_busy.get()
                    on:click=move |_| { on_cancel.try_run(()); }
                >
                    "Cancel"
                </button>
                <button
                    type="button"
                    class="torrents-pill-btn is-primary"
                    disabled=move || !can_submit.get()
                    on:click=move |_| do_submit.run(None)
                >
                    {move || if submit_busy.get() {
                        "Adding\u{2026}".to_owned()
                    } else if source_kind.get() == AddSourceKind::Magnet {
                        "Add magnet".to_owned()
                    } else {
                        format!("Add & download ({})", selected_stats.get().0)
                    }}
                </button>
            </footer>
        </main>

        <aside
            class="pim-details torrents-details"
            aria-label="Select files to download"
            hidden=move || is_phone.get() && phone_tab.get() != PhoneAddTab::Files
        >
            <header class="torrents-sheet-head">
                <Show when=move || is_phone.get()>
                    <button
                        type="button"
                        class="torrents-pill-btn"
                        on:click=move |_| phone_tab.set(PhoneAddTab::Options)
                    >
                        <Icon name="back"/>"Options"
                    </button>
                </Show>
                <div class="torrents-head-title">
                    <h2>"Select files to download"</h2>
                    <div class="torrents-head-sub">
                        {move || match parsed.get() {
                            Some(p) => format!("{} \u{00b7} Shift+Click ranges, !exclude search", p.name),
                            None => "Drop or choose a .torrent file to inspect its file tree".to_owned(),
                        }}
                    </div>
                </div>
            </header>

            {move || {
                if source_kind.get() == AddSourceKind::Magnet {
                    return view! {
                        <div class="torrents-empty">
                            <Icon name="magnet"/>
                            <h2>"Magnet link"</h2>
                            <p>"Magnet links fetch the torrent file tree from peers after adding. Once metadata arrives, open the Full-Stage File Explorer to pick specific files."</p>
                        </div>
                    }.into_any();
                }
                if parse_loading.get() {
                    return view! {
                        <div class="torrents-empty">
                            <p role="status">"Building file tree index\u{2026}"</p>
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
                            selected=selected
                            high_priority=high_priority
                            committed_selected=Signal::derive(move || selected.get())
                            committed_high_priority=Signal::derive(move || high_priority.get())
                            downloaded_map=empty_downloaded
                            committed_map=empty_committed
                            destination_folder_id=Signal::derive(move || dest_folder_id.get())
                            quota=effective_quota
                            mode=FileTreeMode::AddPicker
                            busy=Signal::derive(move || submit_busy.get())
                            show_folder_rail=show_folder_rail
                            on_add_submit=Callback::new(move |specs| do_submit.run(Some(specs)))
                        />
                    }.into_any();
                }
                view! {
                    <div class="torrents-empty">
                        <Icon name="folder"/>
                        <h2>"Pre-download file picker"</h2>
                        <p>"Choose or drop a .torrent file on the left to search, filter by media type, and pick exact folders or files before starting the transfer."</p>
                    </div>
                }.into_any()
            }}
        </aside>
    }
}
