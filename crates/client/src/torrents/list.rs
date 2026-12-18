//! Dar Torrents transfer queue sheet: header, Pause/Resume all, sort menu, quick filter chips,
//! tonal bulk selection bar, drag-and-drop cue, and interactive transfer rows.

use std::collections::HashSet;

use leptos::prelude::*;

use crate::icons::Icon;
use crate::torrents::model::{TorrentSummary, format_bytes, format_eta, format_speed};
use crate::torrents::sidebar::TorrentFilter;
use crate::ui::{ActionMenu, MenuAction};

/// Sort order for the transfer queue.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TorrentSort {
    #[default]
    AddedDesc,
    NameAsc,
    ProgressDesc,
    SizeDesc,
    SpeedDesc,
}

impl TorrentSort {
    pub const fn label(self) -> &'static str {
        match self {
            Self::AddedDesc => "Newest",
            Self::NameAsc => "Name",
            Self::ProgressDesc => "Progress",
            Self::SizeDesc => "Size",
            Self::SpeedDesc => "Speed",
        }
    }
}

/// Lightweight secondary filter chips inside the transfer queue toolbar.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum QuickFilter {
    #[default]
    All,
    Active,
    Private,
    Public,
}

impl QuickFilter {
    pub const ALL: [Self; 4] = [Self::All, Self::Active, Self::Private, Self::Public];

    pub const fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Active => "Active",
            Self::Private => "Private",
            Self::Public => "Public",
        }
    }

    pub fn matches(self, t: &TorrentSummary) -> bool {
        match self {
            Self::All => true,
            Self::Active => t.down_bps > 0 || t.up_bps > 0,
            Self::Private => t.private,
            Self::Public => !t.private,
        }
    }
}

pub(crate) fn state_badge_class(state: &str) -> &'static str {
    match state {
        "downloading" => "torrents-badge is-downloading",
        "seeding" => "torrents-badge is-seeding",
        "completed" => "torrents-badge is-completed",
        "paused" => "torrents-badge is-paused",
        "metadata" | "checking" | "queued" => "torrents-badge is-metadata",
        "committing" => "torrents-badge is-committing",
        "error" => "torrents-badge is-error",
        _ => "torrents-badge",
    }
}

pub(crate) fn state_label(state: &str) -> &'static str {
    match state {
        "downloading" => "Downloading",
        "seeding" => "Seeding",
        "completed" => "Completed",
        "paused" => "Paused",
        "metadata" => "Metadata",
        "checking" => "Checking",
        "committing" => "Saving to Files",
        "queued" => "Queued",
        "error" => "Error",
        _ => "Unknown",
    }
}

pub(crate) fn progress_class(state: &str, pct: u8) -> &'static str {
    if state == "error" {
        "torrents-progress is-error"
    } else if state == "paused" {
        "torrents-progress is-paused"
    } else if pct >= 100 || matches!(state, "completed" | "seeding") {
        "torrents-progress is-done"
    } else {
        "torrents-progress"
    }
}

pub(crate) fn progress_pct(t: &TorrentSummary) -> u8 {
    let raw = if t.progress > 1.0 {
        t.progress
    } else {
        t.progress * 100.0
    };
    raw.clamp(0.0, 100.0).round() as u8
}

pub(crate) fn is_paused_state(state: &str) -> bool {
    matches!(state, "paused" | "completed" | "error")
}

pub(crate) fn files_destination_href(t: &TorrentSummary) -> String {
    let target = if !t.root_entry_id.is_empty() {
        t.root_entry_id.as_str()
    } else {
        t.destination_folder_id.as_str()
    };
    if target.is_empty() {
        "/".to_owned()
    } else {
        format!("/?folder={}", js_sys::encode_uri_component(target))
    }
}

/// Applies sidebar filter, quick filter, and sort to produce the visible queue order.
pub fn visible_torrents(
    all: &[TorrentSummary],
    filter: &TorrentFilter,
    quick: QuickFilter,
    sort: TorrentSort,
) -> Vec<TorrentSummary> {
    let mut list: Vec<TorrentSummary> = all
        .iter()
        .filter(|t| filter.matches(t) && quick.matches(t))
        .cloned()
        .collect();
    match sort {
        TorrentSort::AddedDesc => {
            list.sort_by(|a, b| {
                b.created_at
                    .total_cmp(&a.created_at)
                    .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            });
        }
        TorrentSort::NameAsc => {
            list.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        }
        TorrentSort::ProgressDesc => {
            list.sort_by(|a, b| {
                b.progress
                    .total_cmp(&a.progress)
                    .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            });
        }
        TorrentSort::SizeDesc => {
            list.sort_by(|a, b| {
                b.selected_bytes
                    .max(b.total_bytes)
                    .total_cmp(&a.selected_bytes.max(a.total_bytes))
                    .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            });
        }
        TorrentSort::SpeedDesc => {
            list.sort_by(|a, b| {
                (b.down_bps + b.up_bps)
                    .cmp(&(a.down_bps + a.up_bps))
                    .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            });
        }
    }
    list
}

#[component]
pub fn TorrentsList(
    torrents: RwSignal<Vec<TorrentSummary>>,
    visible: Memo<Vec<TorrentSummary>>,
    filter: RwSignal<TorrentFilter>,
    quick_filter: RwSignal<QuickFilter>,
    sort: RwSignal<TorrentSort>,
    selected_id: RwSignal<Option<String>>,
    checked_ids: RwSignal<HashSet<String>>,
    loaded: RwSignal<bool>,
    drag_active: RwSignal<bool>,
    on_select: Callback<String>,
    on_expand_files: Callback<String>,
    on_toggle_pause: Callback<TorrentSummary>,
    on_request_remove: Callback<TorrentSummary>,
    on_bulk_pause: Callback<Vec<String>>,
    on_bulk_resume: Callback<Vec<String>>,
    on_bulk_remove: Callback<Vec<String>>,
    on_add: Callback<()>,
) -> impl IntoView {
    let any_active = Memo::new(move |_| {
        visible.with(|list| list.iter().any(|t| !is_paused_state(&t.state)))
    });

    let sort_actions = Callback::new(move |()| {
        let cur = sort.get_untracked();
        [
            TorrentSort::AddedDesc,
            TorrentSort::NameAsc,
            TorrentSort::ProgressDesc,
            TorrentSort::SizeDesc,
            TorrentSort::SpeedDesc,
        ]
        .into_iter()
        .map(|s| {
            MenuAction::plain(s.label())
                .current(cur == s)
                .run(move || sort.set(s))
        })
        .collect::<Vec<_>>()
    });

    view! {
        <header class="torrents-sheet-head">
            <div class="torrents-head-title">
                <h1>
                    {move || torrents.with(|all| filter.get().title(all))}
                </h1>
                <div class="torrents-head-sub">
                    {move || {
                        let count = visible.with(Vec::len);
                        if count == 0 {
                            "Staging commits zero-copy into Dar Files".to_owned()
                        } else if count == 1 {
                            "1 transfer \u{00b7} zero-copy staging into Dar Files".to_owned()
                        } else {
                            format!("{count} transfers \u{00b7} zero-copy staging into Dar Files")
                        }
                    }}
                </div>
            </div>

            <span class="torrents-badge torrents-num">{move || visible.with(Vec::len)}</span>

            <div class="torrents-head-actions">
                <Show when=move || !visible.with(Vec::is_empty)>
                    <button
                        type="button"
                        class="torrents-pill-btn"
                        on:click=move |_| {
                            let ids: Vec<String> = visible.with_untracked(|list| {
                                list.iter().map(|t| t.id.clone()).collect()
                            });
                            if ids.is_empty() {
                                return;
                            }
                            if any_active.get_untracked() {
                                on_bulk_pause.try_run(ids);
                            } else {
                                on_bulk_resume.try_run(ids);
                            }
                        }
                    >
                        <Icon name=Signal::derive(move || if any_active.get() { "pause" } else { "play" })/>
                        <span>{move || if any_active.get() { "Pause all" } else { "Resume all" }}</span>
                    </button>
                </Show>

                <ActionMenu label="Sort transfers" actions=sort_actions>
                    <span class="torrents-pill-btn">
                        <Icon name="sort"/>
                        <span>{move || sort.get().label()}</span>
                    </span>
                </ActionMenu>
            </div>
        </header>

        {move || {
            let checked_count = checked_ids.with(HashSet::len);
            if checked_count > 0 {
                view! {
                    <div class="torrents-toolbar is-selecting" role="toolbar" aria-label="Bulk transfer actions">
                        <strong class="torrents-num">{format!("{checked_count} selected")}</strong>
                        <div class="torrents-head-actions">
                            <button
                                type="button"
                                class="torrents-pill-btn"
                                on:click=move |_| {
                                    let ids: Vec<String> = checked_ids.with_untracked(|s| s.iter().cloned().collect());
                                    on_bulk_pause.try_run(ids);
                                }
                            >
                                <Icon name="pause"/>"Pause"
                            </button>
                            <button
                                type="button"
                                class="torrents-pill-btn"
                                on:click=move |_| {
                                    let ids: Vec<String> = checked_ids.with_untracked(|s| s.iter().cloned().collect());
                                    on_bulk_resume.try_run(ids);
                                }
                            >
                                <Icon name="play"/>"Resume"
                            </button>
                            <button
                                type="button"
                                class="torrents-pill-btn is-danger"
                                on:click=move |_| {
                                    let ids: Vec<String> = checked_ids.with_untracked(|s| s.iter().cloned().collect());
                                    on_bulk_remove.try_run(ids);
                                }
                            >
                                <Icon name="trash"/>"Remove"
                            </button>
                            <button
                                type="button"
                                class="torrents-pill-btn"
                                on:click=move |_| checked_ids.set(HashSet::new())
                            >
                                "Clear"
                            </button>
                        </div>
                    </div>
                }.into_any()
            } else {
                view! {
                    <div class="torrents-toolbar" role="toolbar" aria-label="Quick filters">
                        {QuickFilter::ALL.into_iter().map(|qf| {
                            let is_active = move || quick_filter.get() == qf;
                            view! {
                                <button
                                    type="button"
                                    class=move || if is_active() { "torrents-tree-chip is-active" } else { "torrents-tree-chip" }
                                    aria-pressed=move || is_active().to_string()
                                    on:click=move |_| quick_filter.set(qf)
                                >
                                    {qf.label()}
                                </button>
                            }
                        }).collect_view()}
                    </div>
                }.into_any()
            }
        }}

        {move || drag_active.get().then(|| view! {
            <div class="torrents-banner" role="status">
                <span>"Drop your .torrent file anywhere to open the pre-download file picker."</span>
            </div>
        })}

        <div class="torrents-list" role="list" aria-label="Torrents">
            {move || {
                if !loaded.get() {
                    return view! {
                        <div class="torrents-empty">
                            <p role="status">"Loading transfers\u{2026}"</p>
                        </div>
                    }.into_any();
                }
                let list = visible.get();
                if list.is_empty() {
                    let has_any = torrents.with(|a| !a.is_empty());
                    return view! {
                        <div class="torrents-empty">
                            <h2>{if has_any { "No transfers in this view" } else { "No torrents yet" }}</h2>
                            <p>{if has_any {
                                "Switch sidebar views or clear quick filters to see other transfers."
                            } else {
                                "Drop a .torrent file anywhere on this window or click Add torrent to pick files before downloading straight into Dar Files."
                            }}</p>
                            <button
                                type="button"
                                class="torrents-pill-btn is-primary"
                                on:click=move |_| { on_add.try_run(()); }
                            >
                                <Icon name="plus"/>"Add torrent"
                            </button>
                        </div>
                    }.into_any();
                }

                list.into_iter().map(|t| {
                    let id = t.id.clone();
                    let id_sel = id.clone();
                    let id_chk = id.clone();
                    let id_chk_state = id.clone();
                    let id_chk_click = id.clone();
                    let id_click = id.clone();
                    let id_dbl = id.clone();
                    let id_expand = id.clone();
                    let file_count = t.file_count;
                    let paused = is_paused_state(&t.state);
                    let pct = progress_pct(&t);
                    let badge_cls = state_badge_class(&t.state);
                    let badge_txt = state_label(&t.state);
                    let prog_cls = progress_class(&t.state, pct);
                    let files_href = files_destination_href(&t);
                    let t_pause = t.clone();
                    let t_remove = t.clone();

                    let size_total = if t.selected_bytes > 0.0 {
                        t.selected_bytes
                    } else {
                        t.total_bytes
                    };
                    let file_txt = if t.file_count == 0 {
                        "Fetching metadata".to_owned()
                    } else if t.file_count == 1 {
                        "1 file".to_owned()
                    } else if t.selected_count > 0 && t.selected_count < t.file_count {
                        format!("{}/{} files", t.selected_count, t.file_count)
                    } else {
                        format!("{} files", t.file_count)
                    };
                    let dest_tag = if t.destination_path.is_empty() {
                        "All files".to_owned()
                    } else {
                        t.destination_path.clone()
                    };
                    let committed_txt = if t.committed_count > 0 {
                        if t.selected_count > 0 && t.committed_count >= t.selected_count {
                            Some("In Files".to_owned())
                        } else {
                            Some(format!("{} in Files", t.committed_count))
                        }
                    } else {
                        None
                    };
                    let down_bps = t.down_bps;
                    let up_bps = t.up_bps;
                    let eta = t.eta_seconds;
                    let state_str = t.state.clone();
                    let err_msg = t.error.clone();
                    let err_title = err_msg.clone();
                    let is_private = t.private;
                    let name = t.name.clone();
                    let name_title = name.clone();
                    let name_chk = name.clone();

                    view! {
                        <div
                            role="listitem"
                            class=move || if selected_id.with(|s| s.as_deref() == Some(id_sel.as_str())) {
                                "torrents-row is-selected"
                            } else {
                                "torrents-row"
                            }
                            on:click=move |_| { on_select.try_run(id_click.clone()); }
                            on:dblclick=move |_| {
                                if file_count > 1 {
                                    on_expand_files.try_run(id_dbl.clone());
                                }
                            }
                        >
                            <button
                                type="button"
                                class="torrents-tchk"
                                role="checkbox"
                                aria-label=format!("Select {name_chk}")
                                aria-checked=move || checked_ids.with(|s| s.contains(&id_chk)).to_string()
                                data-state=move || if checked_ids.with(|s| s.contains(&id_chk_state)) { "all" } else { "none" }
                                on:click=move |ev| {
                                    ev.stop_propagation();
                                    let target_id = id_chk_click.clone();
                                    checked_ids.update(|set| {
                                        if !set.remove(&target_id) {
                                            set.insert(target_id);
                                        }
                                    });
                                }
                            />

                            <div class="torrents-row-body">
                                <div class="torrents-row-head">
                                    <span class="torrents-row-name" title=name_title>{name}</span>
                                    {is_private.then(|| view! {
                                        <span class="torrents-badge is-private" title="Private torrent (BEP-27: DHT & PEX disabled)">"Private"</span>
                                    })}
                                    <span class=badge_cls>{badge_txt}</span>
                                </div>

                                <progress class=prog_cls max="100" value=pct.to_string()/>

                                <div class="torrents-row-meta torrents-num">
                                    <span>{format!("{pct}% \u{00b7} {}", format_bytes(size_total))}</span>
                                    <span>{file_txt}</span>
                                    {(down_bps > 0).then(|| view! {
                                        <span class="torrents-speed-down">{format!("\u{2193} {}", format_speed(down_bps))}</span>
                                    })}
                                    {(up_bps > 0).then(|| view! {
                                        <span class="torrents-speed-up">{format!("\u{2191} {}", format_speed(up_bps))}</span>
                                    })}
                                    {(state_str == "downloading").then(|| view! {
                                        <span>{format!("ETA {}", format_eta(eta))}</span>
                                    })}
                                    {committed_txt.map(|txt| view! {
                                        <span class="torrents-badge is-committed">{txt}</span>
                                    })}
                                    <span>{dest_tag}</span>
                                    {(!err_msg.is_empty()).then(|| view! {
                                        <span class="torrents-badge is-error" title=err_title>{err_msg}</span>
                                    })}
                                </div>
                            </div>

                            <div class="torrents-row-actions" on:click=move |ev| ev.stop_propagation()>
                                <button
                                    type="button"
                                    class="icon-button"
                                    aria-label=if paused { "Resume torrent" } else { "Pause torrent" }
                                    title=if paused { "Resume (Space)" } else { "Pause (Space)" }
                                    on:click=move |_| { on_toggle_pause.try_run(t_pause.clone()); }
                                >
                                    <Icon name=if paused { "play" } else { "pause" }/>
                                </button>
                                <button
                                    type="button"
                                    class="icon-button"
                                    aria-label="Open full-stage file explorer"
                                    title="Expand files (F)"
                                    on:click=move |_| { on_expand_files.try_run(id_expand.clone()); }
                                >
                                    <Icon name="expand"/>
                                </button>
                                <a
                                    href=files_href
                                    class="icon-button"
                                    aria-label="Open destination in Dar Files"
                                    title="Open in Files (O)"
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
                            </div>
                        </div>
                    }
                }).collect_view().into_any()
            }}
        </div>
    }
}
