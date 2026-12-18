//! Zero-Lag Virtualized File Tree Explorer (`TorrentFileTree`) for Dar Torrents.
//!
//! Renders O(1) DOM rows inside a fixed-row-height virtual viewport (`34px` desktop, `44px` phone)
//! backed by `TorrentTreeIndex`, with zero inline HTML style attributes (strict CSP:
//! `--vt-height` and `--vt-offset` are written via CSSOM).

use std::collections::HashSet;
use std::sync::Arc;

use leptos::html;
use leptos::prelude::*;
use send_wrapper::SendWrapper;
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;

use crate::icons::Icon;
use crate::torrents::model::{
    QuotaInfo, encode_selection_spec, format_bytes,
};
use crate::torrents::tree_index::{
    CheckState, FileCategoryFilter, TorrentTreeIndex, TreeSort, TreeViewMode, VisibleRow,
    VisibleRowKind, highlight_segments, parse_query,
};
use crate::ui::{listen, window};

/// Display density and footer actions for `TorrentFileTree`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileTreeMode {
    /// Full-width dedicated explorer stage with collapsible folder rail and Apply/Discard bar.
    FullStage,
    /// Pre-download picker inside the Add `.torrent` split stage.
    AddPicker,
    /// Compact inspector Files tab with quick "Expand explorer" action.
    CompactInspector,
}

fn is_phone_viewport() -> bool {
    window()
        .inner_width()
        .ok()
        .and_then(|v| v.as_f64())
        .is_some_and(|w| w <= 800.0)
}

fn sort_label(sort: TreeSort) -> &'static str {
    match sort {
        TreeSort::NameAsc => "Name A\u{2013}Z",
        TreeSort::SizeDesc => "Size \u{2193}",
        TreeSort::NameDesc => "Name Z\u{2013}A",
        TreeSort::SizeAsc => "Size \u{2191}",
    }
}

fn next_sort(sort: TreeSort) -> TreeSort {
    match sort {
        TreeSort::NameAsc => TreeSort::SizeDesc,
        TreeSort::SizeDesc => TreeSort::NameDesc,
        TreeSort::NameDesc => TreeSort::SizeAsc,
        TreeSort::SizeAsc => TreeSort::NameAsc,
    }
}

fn files_entry_href(folder_id: &str, entry_id: &str) -> String {
    let enc_file = js_sys::encode_uri_component(entry_id);
    if folder_id.is_empty() {
        format!("/?file={enc_file}")
    } else {
        let enc_folder = js_sys::encode_uri_component(folder_id);
        format!("/?folder={enc_folder}&file={enc_file}")
    }
}

fn initial_expanded(index: &TorrentTreeIndex) -> HashSet<usize> {
    let mut set = HashSet::new();
    set.insert(0);
    if let Some(root) = index.folders.first()
        && root.children_dirs.len() <= 24
    {
        for &cid in &root.children_dirs {
            set.insert(cid);
        }
    }
    set
}

fn render_highlighted(text: &str, pos_tokens: &[String]) -> AnyView {
    if pos_tokens.is_empty() {
        return view! { {text.to_owned()} }.into_any();
    }
    let segs = highlight_segments(text, pos_tokens);
    segs.into_iter()
        .map(|(seg, marked)| {
            if marked {
                view! { <mark>{seg}</mark> }.into_any()
            } else {
                view! { {seg} }.into_any()
            }
        })
        .collect_view()
        .into_any()
}

/// Zero-lag virtualized file tree with tri-state folder selection, collapsible folder rail,
/// multi-token `!exclude` search, Shift+Click range selection, priority cycler, and sparse
/// WebSocket progress updates.
#[component]
pub fn TorrentFileTree(
    #[prop(into)] index: Signal<Arc<TorrentTreeIndex>>,
    selected: RwSignal<Vec<bool>>,
    high_priority: RwSignal<Vec<bool>>,
    #[prop(into)] committed_selected: Signal<Vec<bool>>,
    #[prop(into)] committed_high_priority: Signal<Vec<bool>>,
    downloaded_map: RwSignal<Vec<u64>>,
    committed_map: RwSignal<Vec<Option<String>>>,
    #[prop(into)] destination_folder_id: Signal<String>,
    #[prop(into)] quota: Signal<QuotaInfo>,
    mode: FileTreeMode,
    #[prop(optional, into)] busy: Signal<bool>,
    show_folder_rail: RwSignal<bool>,
    #[prop(optional)] on_apply: Option<Callback<(String, String)>>,
    #[prop(optional)] on_discard: Option<Callback<()>>,
    #[prop(optional)] on_add_submit: Option<Callback<(String, String)>>,
    #[prop(optional)] on_expand_full_stage: Option<Callback<()>>,
    #[prop(optional)] focus_search_trigger: Option<RwSignal<u32>>,
) -> impl IntoView {
    let query_text = RwSignal::new(String::new());
    let cat_filter = RwSignal::new(FileCategoryFilter::All);
    let view_mode = RwSignal::new(TreeViewMode::Tree);
    let sort = RwSignal::new(TreeSort::NameAsc);
    let scope_folder: RwSignal<Option<usize>> = RwSignal::new(None);
    let expanded: RwSignal<HashSet<usize>> =
        RwSignal::new(initial_expanded(&index.get_untracked()));
    let rail_expanded: RwSignal<HashSet<usize>> = RwSignal::new(HashSet::from([0usize]));
    let last_clicked_row: RwSignal<Option<usize>> = RwSignal::new(None);

    let scroll_top = RwSignal::new(0.0f64);
    let viewport_height = RwSignal::new(420.0f64);
    let is_phone = RwSignal::new(is_phone_viewport());

    let scroll_ref = NodeRef::<html::Div>::new();
    let spacer_ref = NodeRef::<html::Div>::new();
    let window_ref = NodeRef::<html::Div>::new();
    let search_input_ref = NodeRef::<html::Input>::new();

    // Reset tree navigation state ONLY when the underlying TorrentTreeIndex Arc changes.
    let last_index_ptr = StoredValue::new(Arc::as_ptr(&index.get_untracked()) as usize);
    Effect::new(move |_| {
        let idx = index.get();
        let ptr = Arc::as_ptr(&idx) as usize;
        if last_index_ptr.get_value() != ptr {
            last_index_ptr.set_value(ptr);
            let _ = expanded.try_set(initial_expanded(&idx));
            let _ = rail_expanded.try_set(HashSet::from([0usize]));
            let _ = scope_folder.try_set(None);
            let _ = last_clicked_row.try_set(None);
            let _ = scroll_top.try_set(0.0);
            if let Some(el) = scroll_ref.get_untracked() {
                el.set_scroll_top(0);
            }
        }
    });

    // Focus search input when workspace `/` shortcut triggers it.
    if let Some(trigger) = focus_search_trigger {
        let initial_gen = trigger.get_untracked();
        Effect::new(move |_| {
            let cur = trigger.get();
            if cur != initial_gen
                && let Some(input) = search_input_ref.get_untracked()
            {
                let _ = input.focus();
                input.select();
            }
        });
    }

    // Track phone breakpoint for fixed virtual row height (44px phone, 34px desktop).
    listen(&window(), "resize", false, move |_| {
        let phone = is_phone_viewport();
        if is_phone.try_get_untracked() != Some(phone) {
            let _ = is_phone.try_set(phone);
        }
    });

    // Observe scroll container viewport height via ResizeObserver (cleaned up on unmount).
    Effect::new(move |_| {
        let Some(el) = scroll_ref.get() else {
            return;
        };
        let initial_h = el.client_height() as f64;
        if initial_h > 0.0 {
            let _ = viewport_height.try_set(initial_h);
        }
        let el_clone = el.clone();
        let cb = Closure::<dyn FnMut()>::new(move || {
            let h = el_clone.client_height() as f64;
            if h > 0.0 && viewport_height.try_get_untracked() != Some(h) {
                let _ = viewport_height.try_set(h);
            }
        });
        if let Ok(observer) = web_sys::ResizeObserver::new(cb.as_ref().unchecked_ref()) {
            observer.observe(&el);
            let kept = SendWrapper::new((observer, cb));
            on_cleanup(move || {
                let (observer, _cb) = kept.take();
                observer.disconnect();
            });
        }
    });

    let row_height = Memo::new(move |_| if is_phone.get() { 44.0 } else { 34.0 });

    let parsed_query = Memo::new(move |_| parse_query(&query_text.get()));

    // Project visible rows without depending on `downloaded_map` or `committed_map`,
    // so live WS `FileDeltas` never rebuild the projection or reset scroll/search/edits.
    let projected = Memo::new(move |_| {
        let idx = index.get();
        let q = parsed_query.get();
        let cat = cat_filter.get();
        let vm = view_mode.get();
        let srt = sort.get();
        let scope = scope_folder.get();
        let exp = expanded.get();
        if vm == TreeViewMode::SelectedOnly {
            selected.with(|sel| idx.project_rows(&q, cat, sel, vm, srt, scope, &exp))
        } else {
            // Untracked read when selection doesn't filter visibility.
            selected.with_untracked(|sel| idx.project_rows(&q, cat, sel, vm, srt, scope, &exp))
        }
    });

    // Clamp scroll position when filtering shrinks total height.
    Effect::new(move |_| {
        let count = projected.with(|p| p.visible_rows.len());
        let rh = row_height.get();
        let vh = viewport_height.get_untracked();
        let max_scroll = ((count as f64) * rh - vh).max(0.0);
        let cur = scroll_top.get_untracked();
        if cur > max_scroll {
            let _ = scroll_top.try_set(max_scroll);
            if let Some(el) = scroll_ref.get_untracked() {
                el.set_scroll_top(max_scroll as i32);
            }
        }
    });

    let stats = Memo::new(move |_| {
        let idx = index.get();
        selected.with(|sel| {
            committed_selected.with(|csel| {
                downloaded_map.with(|dl| {
                    committed_map.with(|cm| idx.compute_stats(sel, csel, dl, cm))
                })
            })
        })
    });

    let priority_dirty_count = Memo::new(move |_| {
        if mode == FileTreeMode::AddPicker {
            return 0usize;
        }
        selected.with(|sel| {
            high_priority.with(|hp| {
                committed_high_priority.with(|chp| {
                    let n = sel.len();
                    let mut diff = 0usize;
                    for i in 0..n {
                        let cur = sel[i] && hp.get(i).copied().unwrap_or(false);
                        let comm = chp.get(i).copied().unwrap_or(false);
                        if cur != comm {
                            diff += 1;
                        }
                    }
                    diff
                })
            })
        })
    });

    let dirty_total = Memo::new(move |_| {
        if mode == FileTreeMode::AddPicker {
            0usize
        } else {
            stats.with(|s| s.dirty_count) + priority_dirty_count.get()
        }
    });

    // Compute visible window range `[start, end)` with overscan = 5.
    let window_range = Memo::new(move |_| {
        let total = projected.with(|p| p.visible_rows.len());
        if total == 0 {
            return (0usize, 0usize, 0usize);
        }
        let rh = row_height.get();
        let top = scroll_top.get().max(0.0);
        let vh = viewport_height.get().max(120.0);
        let overscan = 5usize;
        let first = (top / rh).floor() as usize;
        let start = first.saturating_sub(overscan);
        let count = (vh / rh).ceil() as usize + overscan * 2 + 2;
        let end = (start + count).min(total);
        (start, end, total)
    });

    // Write `--vt-height` and `--vt-offset` through CSSOM (strict CSP: zero inline style attributes).
    Effect::new(move |_| {
        let (start, _end, total) = window_range.get();
        let rh = row_height.get();
        let total_px = (total as f64) * rh;
        let offset_px = (start as f64) * rh;
        if let Some(spacer) = spacer_ref.get() {
            let _ = web_sys::HtmlElement::style(&spacer)
                .set_property("--vt-height", &format!("{total_px:.0}px"));
        }
        if let Some(win) = window_ref.get() {
            let _ = web_sys::HtmlElement::style(&win)
                .set_property("--vt-offset", &format!("{offset_px:.0}px"));
        }
    });

    let all_expanded = Memo::new(move |_| {
        let sub_count = index.with(|idx| idx.subfolder_count());
        sub_count > 0 && expanded.with(|e| e.len() > sub_count)
    });

    let toggle_expand_all = move |_| {
        let idx = index.get_untracked();
        if all_expanded.get_untracked() {
            expanded.set(HashSet::from([0usize]));
        } else {
            let all: HashSet<usize> = idx.folders.iter().map(|f| f.idx).collect();
            expanded.set(all);
        }
    };

    let rail_visible = Memo::new(move |_| {
        mode != FileTreeMode::CompactInspector
            && show_folder_rail.get()
            && !is_phone.get()
            && index.with(|idx| idx.subfolder_count() > 0)
    });

    // Flattened visible folder rail items honoring `rail_expanded`.
    let rail_folders = Memo::new(move |_| {
        let idx = index.get();
        let rexp = rail_expanded.get();
        let mut out: Vec<(usize, usize)> = Vec::new();
        out.push((0, 0));
        let mut stack: Vec<(usize, usize)> = Vec::new();
        if let Some(root) = idx.folders.first() {
            for &cid in root.children_dirs.iter().rev() {
                stack.push((cid, 1));
            }
        }
        while let Some((fid, depth)) = stack.pop() {
            out.push((fid, depth));
            if rexp.contains(&fid)
                && let Some(folder) = idx.folders.get(fid)
            {
                for &cid in folder.children_dirs.iter().rev() {
                    stack.push((cid, depth + 1));
                }
            }
        }
        out
    });

    let build_specs = move || -> (String, String) {
        let sel = selected.get_untracked();
        let hp = high_priority.get_untracked();
        let effective_hp: Vec<bool> = sel
            .iter()
            .enumerate()
            .map(|(i, &s)| s && hp.get(i).copied().unwrap_or(false))
            .collect();
        (
            encode_selection_spec(&sel),
            encode_selection_spec(&effective_hp),
        )
    };

    let has_active_filter = Memo::new(move |_| {
        !parsed_query.with(|q| q.is_empty())
            || cat_filter.get() != FileCategoryFilter::All
            || view_mode.get() == TreeViewMode::SelectedOnly
            || scope_folder.get().is_some()
    });

    view! {
        <div class=move || if rail_visible.get() { "torrents-explorer-body" } else { "torrents-explorer-body is-rail-hidden" }>
            <Show when=move || rail_visible.get()>
                <aside class="torrents-folder-rail" aria-label="Torrent folders">
                    <div class="torrents-rail-head">
                        <span>{move || format!("Folders ({})", index.with(|i| i.subfolder_count()))}</span>
                        <span>"Sel/All"</span>
                    </div>
                    <div class="torrents-rail-list" role="tree" aria-label="Folder filter">
                        {move || {
                            let idx = index.get();
                            let st = stats.get();
                            let active_scope = scope_folder.get();
                            let rexp = rail_expanded.get();
                            rail_folders.get().into_iter().map(|(fid, depth)| {
                                let Some(folder) = idx.folders.get(fid) else {
                                    return ().into_any();
                                };
                                let fs = st.folders.get(fid).copied().unwrap_or_default();
                                let is_active = (fid == 0 && active_scope.is_none()) || active_scope == Some(fid);
                                let has_children = fid != 0 && !folder.children_dirs.is_empty();
                                let is_open = rexp.contains(&fid);
                                let display_name = if fid == 0 {
                                    "All folders".to_owned()
                                } else {
                                    folder.name.clone()
                                };
                                let count_txt = format!("{}/{}", fs.selected_count, fs.total_count);
                                let chk_attr = fs.check_state.as_attr();
                                let aria_checked = match fs.check_state {
                                    CheckState::All => "true",
                                    CheckState::Partial => "mixed",
                                    CheckState::None => "false",
                                };
                                let guides = depth.saturating_sub(1).min(4);
                                let title_path = if fid == 0 {
                                    "All folders".to_owned()
                                } else {
                                    folder.path.clone()
                                };
                                view! {
                                    <div
                                        class=if is_active { "torrents-rail-btn is-active" } else { "torrents-rail-btn" }
                                        role="treeitem"
                                        aria-selected=is_active.to_string()
                                        title=title_path
                                        on:click=move |_| {
                                            scope_folder.set(if fid == 0 { None } else { Some(fid) });
                                            scroll_top.set(0.0);
                                            if let Some(el) = scroll_ref.get_untracked() {
                                                el.set_scroll_top(0);
                                            }
                                        }
                                    >
                                        {(guides > 0).then(|| view! {
                                            <span class="torrents-vrow-indent" aria-hidden="true">
                                                {(0..guides).map(|_| view! { <span class="torrents-vrow-guide"></span> }).collect_view()}
                                            </span>
                                        })}
                                        {if has_children {
                                            view! {
                                                <button
                                                    type="button"
                                                    class=if is_open { "torrents-vrow-twist is-open" } else { "torrents-vrow-twist" }
                                                    aria-label=if is_open { "Collapse subfolder" } else { "Expand subfolder" }
                                                    on:click=move |ev| {
                                                        ev.stop_propagation();
                                                        rail_expanded.update(|set| {
                                                            if !set.remove(&fid) {
                                                                set.insert(fid);
                                                            }
                                                        });
                                                    }
                                                >
                                                    <Icon name="chevron"/>
                                                </button>
                                            }.into_any()
                                        } else {
                                            ().into_any()
                                        }}
                                        <button
                                            type="button"
                                            class="torrents-tchk"
                                            role="checkbox"
                                            aria-label=format!("Select {}", display_name)
                                            aria-checked=aria_checked
                                            data-state=chk_attr
                                            on:click=move |ev| {
                                                ev.stop_propagation();
                                                let idx = index.get_untracked();
                                                selected.update(|sel| {
                                                    idx.toggle_folder(fid, sel);
                                                });
                                            }
                                        />
                                        <span class="torrents-rail-name">{display_name}</span>
                                        {(fid != 0).then(|| view! {
                                            <button
                                                type="button"
                                                class="torrents-vrow-only"
                                                title="Download only this folder"
                                                on:click=move |ev| {
                                                    ev.stop_propagation();
                                                    let idx = index.get_untracked();
                                                    selected.update(|sel| {
                                                        idx.set_only_folder(fid, sel);
                                                    });
                                                }
                                            >
                                                "Only"
                                            </button>
                                        })}
                                        <span class="torrents-rail-count torrents-num">{count_txt}</span>
                                    </div>
                                }.into_any()
                            }).collect_view()
                        }}
                    </div>
                </aside>
            </Show>

            <div class="torrents-vtree">
                <div class="torrents-tree-toolbar">
                    <div class="torrents-tree-search">
                        <Icon name="search"/>
                        <input
                            node_ref=search_input_ref
                            type="search"
                            aria-label="Filter torrent files"
                            placeholder="Filter files\u{2026} e.g. 1080p !sample"
                            prop:value=move || query_text.get()
                            on:input=move |ev| {
                                query_text.set(event_target_value(&ev));
                                scroll_top.set(0.0);
                                if let Some(el) = scroll_ref.get_untracked() {
                                    el.set_scroll_top(0);
                                }
                            }
                            on:keydown=move |ev| {
                                if ev.key() == "Escape" && !query_text.with_untracked(String::is_empty) {
                                    ev.prevent_default();
                                    ev.stop_propagation();
                                    query_text.set(String::new());
                                }
                            }
                        />
                        {move || has_active_filter.get().then(|| {
                            let (cnt, bytes) = projected.with(|p| (p.matched_file_indices.len(), p.matched_bytes));
                            view! {
                                <span class="torrents-badge torrents-num">
                                    {format!("{cnt} \u{00b7} {}", format_bytes(bytes as f64))}
                                </span>
                            }
                        })}
                        {move || (!query_text.with(String::is_empty)).then(|| view! {
                            <button
                                type="button"
                                class="icon-button"
                                aria-label="Clear filter"
                                on:click=move |_| {
                                    query_text.set(String::new());
                                    if let Some(el) = search_input_ref.get_untracked() {
                                        let _ = el.focus();
                                    }
                                }
                            >
                                <Icon name="close"/>
                            </button>
                        })}
                    </div>

                    <div class="torrents-seg" role="group" aria-label="File tree view mode">
                        <button
                            type="button"
                            class=move || if view_mode.get() == TreeViewMode::Tree { "is-active" } else { "" }
                            aria-pressed=move || (view_mode.get() == TreeViewMode::Tree).to_string()
                            on:click=move |_| view_mode.set(TreeViewMode::Tree)
                        >
                            "Tree"
                        </button>
                        <button
                            type="button"
                            class=move || if view_mode.get() == TreeViewMode::Flat { "is-active" } else { "" }
                            aria-pressed=move || (view_mode.get() == TreeViewMode::Flat).to_string()
                            on:click=move |_| view_mode.set(TreeViewMode::Flat)
                        >
                            "Flat"
                        </button>
                        <button
                            type="button"
                            class=move || if view_mode.get() == TreeViewMode::SelectedOnly { "is-active" } else { "" }
                            aria-pressed=move || (view_mode.get() == TreeViewMode::SelectedOnly).to_string()
                            on:click=move |_| view_mode.set(TreeViewMode::SelectedOnly)
                        >
                            "Selected"
                        </button>
                    </div>

                    {(mode != FileTreeMode::CompactInspector).then(|| view! {
                        <Show when=move || view_mode.get() != TreeViewMode::Flat && index.with(|i| i.subfolder_count() > 0)>
                            <button
                                type="button"
                                class="torrents-pill-btn"
                                on:click=toggle_expand_all
                            >
                                {move || if all_expanded.get() { "Collapse all" } else { "Expand all" }}
                            </button>
                        </Show>
                        <button
                            type="button"
                            class="torrents-pill-btn"
                            title="Cycle file sort order"
                            on:click=move |_| sort.update(|s| *s = next_sort(*s))
                        >
                            <Icon name="sort"/>
                            <span>{move || sort_label(sort.get())}</span>
                        </button>
                        <Show when=move || !is_phone.get() && index.with(|i| i.subfolder_count() > 0)>
                            <button
                                type="button"
                                class=move || if show_folder_rail.get() { "torrents-pill-btn is-tonal" } else { "torrents-pill-btn" }
                                aria-pressed=move || show_folder_rail.get().to_string()
                                on:click=move |_| show_folder_rail.update(|v| *v = !*v)
                            >
                                <Icon name="sidebar"/>
                                <span>"Folders"</span>
                            </button>
                        </Show>
                    })}
                </div>

                <div class="torrents-tree-chips" role="toolbar" aria-label="Filter by file type">
                    {move || {
                        let cats = stats.with(|s| s.categories);
                        let active_cat = cat_filter.get();
                        let mut chips = Vec::new();
                        for variant in FileCategoryFilter::ALL_VARIANTS {
                            let cnt = cats.get(variant);
                            if variant != FileCategoryFilter::All && cnt == 0 {
                                continue;
                            }
                            let is_active = active_cat == variant;
                            chips.push(view! {
                                <button
                                    type="button"
                                    class=if is_active { "torrents-tree-chip is-active" } else { "torrents-tree-chip" }
                                    aria-pressed=is_active.to_string()
                                    on:click=move |_| cat_filter.set(variant)
                                >
                                    <span>{variant.label()}</span>
                                    <small>{cnt}</small>
                                </button>
                            });
                        }
                        chips.collect_view()
                    }}

                    {move || scope_folder.get().and_then(|fid| index.with(|idx| idx.folders.get(fid).map(|f| f.name.clone()))).map(|fname| view! {
                        <button
                            type="button"
                            class="torrents-tree-chip is-active"
                            title="Clear folder scope"
                            on:click=move |_| scope_folder.set(None)
                        >
                            <Icon name="folder"/>
                            <span>{fname}</span>
                            <Icon name="close"/>
                        </button>
                    })}

                    <button
                        type="button"
                        class="torrents-tree-chip"
                        title="Select all currently shown files"
                        on:click=move |_| {
                            let matched = projected.with_untracked(|p| p.matched_file_indices.clone());
                            selected.update(|sel| {
                                TorrentTreeIndex::set_indices(&matched, true, sel);
                            });
                        }
                    >
                        {move || format!("Select shown ({})", projected.with(|p| p.matched_file_indices.len()))}
                    </button>
                    <button
                        type="button"
                        class="torrents-tree-chip"
                        title="Deselect currently shown files"
                        on:click=move |_| {
                            let matched = projected.with_untracked(|p| p.matched_file_indices.clone());
                            selected.update(|sel| {
                                TorrentTreeIndex::set_indices(&matched, false, sel);
                            });
                        }
                    >
                        "None"
                    </button>
                </div>

                <div
                    node_ref=scroll_ref
                    class="torrents-vtree-scroll"
                    role="treegrid"
                    aria-label="Torrent files"
                    on:scroll=move |_| {
                        if let Some(el) = scroll_ref.get_untracked() {
                            let top = el.scroll_top() as f64;
                            if scroll_top.try_get_untracked() != Some(top) {
                                let _ = scroll_top.try_set(top);
                            }
                        }
                    }
                >
                    {move || {
                        let total = projected.with(|p| p.visible_rows.len());
                        if total == 0 {
                            return view! {
                                <div class="torrents-empty">
                                    <h2>"No matching files"</h2>
                                    <p>"Try clearing your search tokens, exclusions, or category filter."</p>
                                    {has_active_filter.get().then(|| view! {
                                        <button
                                            type="button"
                                            class="torrents-pill-btn is-tonal"
                                            on:click=move |_| {
                                                query_text.set(String::new());
                                                cat_filter.set(FileCategoryFilter::All);
                                                view_mode.set(TreeViewMode::Tree);
                                                scope_folder.set(None);
                                            }
                                        >
                                            "Reset filters"
                                        </button>
                                    })}
                                </div>
                            }.into_any();
                        }
                        view! {
                            <div node_ref=spacer_ref class="torrents-vtree-spacer">
                                <div node_ref=window_ref class="torrents-vtree-window">
                                    {move || {
                                        let (start, end, _) = window_range.get();
                                        let idx = index.get();
                                        let pq = parsed_query.get();
                                        let vm = view_mode.get();
                                        let auto_expand = !pq.is_empty() || cat_filter.get() != FileCategoryFilter::All;
                                        let exp = expanded.get();
                                        let st = stats.get();
                                        let dest_id = destination_folder_id.get();

                                        let slice: Vec<(usize, VisibleRow)> = projected.with(|p| {
                                            if start >= end || end > p.visible_rows.len() {
                                                Vec::new()
                                            } else {
                                                p.visible_rows[start..end]
                                                    .iter()
                                                    .enumerate()
                                                    .map(|(off, &row)| (start + off, row))
                                                    .collect()
                                            }
                                        });

                                        slice.into_iter().map(|(row_idx, row)| {
                                            let guides = row.depth.min(5);
                                            match row.kind {
                                                VisibleRowKind::Folder(fid) => {
                                                    let Some(folder) = idx.folders.get(fid) else {
                                                        return ().into_any();
                                                    };
                                                    let fs = st.folders.get(fid).copied().unwrap_or_default();
                                                    let is_open = auto_expand || exp.contains(&fid);
                                                    let chk_attr = fs.check_state.as_attr();
                                                    let aria_checked = match fs.check_state {
                                                        CheckState::All => "true",
                                                        CheckState::Partial => "mixed",
                                                        CheckState::None => "false",
                                                    };
                                                    let name_view = render_highlighted(&folder.name, &pq.pos_tokens);
                                                    let sub_txt = format!("{}/{} files", fs.selected_count, fs.total_count);
                                                    let size_txt = format_bytes(folder.total_size as f64);
                                                    let pct = fs.progress_pct;
                                                    let prog_cls = if pct >= 100 {
                                                        "torrents-progress is-done"
                                                    } else {
                                                        "torrents-progress"
                                                    };

                                                    view! {
                                                        <div
                                                            class="torrents-vrow is-folder"
                                                            role="row"
                                                            data-row=row_idx
                                                        >
                                                            {(guides > 0).then(|| view! {
                                                                <span class="torrents-vrow-indent" aria-hidden="true">
                                                                    {(0..guides).map(|_| view! { <span class="torrents-vrow-guide torrents-indent-guide"></span> }).collect_view()}
                                                                </span>
                                                            })}
                                                            <button
                                                                type="button"
                                                                class=if is_open { "torrents-vrow-twist is-open" } else { "torrents-vrow-twist" }
                                                                aria-label=if is_open { "Collapse folder" } else { "Expand folder" }
                                                                on:click=move |_| {
                                                                    expanded.update(|set| {
                                                                        if !set.remove(&fid) {
                                                                            set.insert(fid);
                                                                        }
                                                                    });
                                                                }
                                                            >
                                                                <Icon name="chevron"/>
                                                            </button>
                                                            <button
                                                                type="button"
                                                                class="torrents-tchk"
                                                                role="checkbox"
                                                                aria-label=format!("Select folder {}", folder.name)
                                                                aria-checked=aria_checked
                                                                data-state=chk_attr
                                                                on:click=move |_| {
                                                                    let idx = index.get_untracked();
                                                                    selected.update(|sel| {
                                                                        idx.toggle_folder(fid, sel);
                                                                    });
                                                                    last_clicked_row.set(Some(row_idx));
                                                                }
                                                            />
                                                            <span class="torrents-ftile ft-folder" aria-hidden="true">
                                                                <Icon name="folder"/>
                                                            </span>
                                                            <span
                                                                class="torrents-vrow-name"
                                                                title=folder.path.clone()
                                                                on:click=move |_| {
                                                                    expanded.update(|set| {
                                                                        if !set.remove(&fid) {
                                                                            set.insert(fid);
                                                                        }
                                                                    });
                                                                }
                                                            >
                                                                {name_view}
                                                                <span class="torrents-vrow-sub torrents-num">{sub_txt}</span>
                                                            </span>
                                                            <button
                                                                type="button"
                                                                class="torrents-vrow-only"
                                                                title="Select only this folder"
                                                                on:click=move |_| {
                                                                    let idx = index.get_untracked();
                                                                    selected.update(|sel| {
                                                                        idx.set_only_folder(fid, sel);
                                                                    });
                                                                }
                                                            >
                                                                "Only"
                                                            </button>
                                                            {(mode != FileTreeMode::AddPicker).then(|| {
                                                                if fs.all_in_files {
                                                                    view! {
                                                                        <span class="torrents-badge is-committed">"In Files"</span>
                                                                    }.into_any()
                                                                } else {
                                                                    view! {
                                                                        <span class="torrents-vrow-prog">
                                                                            <progress class=prog_cls max="100" value=pct.to_string()/>
                                                                        </span>
                                                                    }.into_any()
                                                                }
                                                            })}
                                                            <span class="torrents-vrow-size torrents-num torrents-mono">{size_txt}</span>
                                                        </div>
                                                    }.into_any()
                                                }
                                                VisibleRowKind::File(fi) => {
                                                    let Some(file) = idx.files.get(fi) else {
                                                        return ().into_any();
                                                    };
                                                    let is_sel = selected.with(|s| s.get(fi).copied().unwrap_or(false));
                                                    let is_high = is_sel && high_priority.with(|h| h.get(fi).copied().unwrap_or(false));
                                                    let dl = downloaded_map.with(|d| d.get(fi).copied().unwrap_or(0));
                                                    let committed_entry = committed_map.with(|c| c.get(fi).cloned().flatten());
                                                    let pct: u8 = if committed_entry.is_some() {
                                                        100
                                                    } else if file.size == 0 {
                                                        0
                                                    } else {
                                                        ((dl.min(file.size) as u128 * 100) / file.size as u128) as u8
                                                    };

                                                    let name_view = render_highlighted(&file.name, &pq.pos_tokens);
                                                    let parent_path = if vm == TreeViewMode::Flat {
                                                        idx.folders
                                                            .get(file.folder_idx)
                                                            .map(|f| f.path.clone())
                                                            .filter(|p| !p.is_empty())
                                                    } else {
                                                        None
                                                    };
                                                    let ftile_cls = format!("torrents-ftile {}", file.category.css_class());
                                                    let short_tag = file.category.short_tag();
                                                    let size_txt = format_bytes(file.size as f64);
                                                    let prio_label = if !is_sel {
                                                        "Skip"
                                                    } else if is_high {
                                                        "High"
                                                    } else {
                                                        "Normal"
                                                    };
                                                    let prio_cls = if !is_sel {
                                                        "torrents-badge"
                                                    } else if is_high {
                                                        "torrents-badge is-private"
                                                    } else {
                                                        "torrents-vrow-only"
                                                    };
                                                    let prog_cls = if pct >= 100 {
                                                        "torrents-progress is-done"
                                                    } else {
                                                        "torrents-progress"
                                                    };

                                                    view! {
                                                        <div
                                                            class=if is_sel { "torrents-vrow" } else { "torrents-vrow is-unselected" }
                                                            role="row"
                                                            data-row=row_idx
                                                        >
                                                            {(guides > 0).then(|| view! {
                                                                <span class="torrents-vrow-indent" aria-hidden="true">
                                                                    {(0..guides).map(|_| view! { <span class="torrents-vrow-guide torrents-indent-guide"></span> }).collect_view()}
                                                                </span>
                                                            })}
                                                            {(vm != TreeViewMode::Flat).then(|| view! {
                                                                <span class="torrents-vrow-twist-gap" aria-hidden="true"></span>
                                                            })}
                                                            <button
                                                                type="button"
                                                                class="torrents-tchk"
                                                                role="checkbox"
                                                                aria-label=format!("Select {}", file.name)
                                                                aria-checked=is_sel.to_string()
                                                                data-state=if is_sel { "all" } else { "none" }
                                                                on:click=move |ev| {
                                                                    let target = !selected.with_untracked(|s| s.get(fi).copied().unwrap_or(false));
                                                                    if ev.shift_key()
                                                                        && let Some(anchor) = last_clicked_row.get_untracked()
                                                                    {
                                                                        let idx = index.get_untracked();
                                                                        let rows = projected.with_untracked(|p| p.visible_rows.clone());
                                                                        selected.update(|sel| {
                                                                            idx.toggle_range(&rows, anchor, row_idx, target, sel);
                                                                        });
                                                                    } else {
                                                                        selected.update(|sel| {
                                                                            if let Some(slot) = sel.get_mut(fi) {
                                                                                *slot = target;
                                                                            }
                                                                        });
                                                                    }
                                                                    last_clicked_row.set(Some(row_idx));
                                                                }
                                                            />
                                                            <span class=ftile_cls aria-hidden="true">
                                                                <span>{short_tag}</span>
                                                            </span>
                                                            <span class="torrents-vrow-name" title=file.full_path.clone()>
                                                                {name_view}
                                                                {parent_path.map(|pp| view! {
                                                                    <span class="torrents-vrow-sub">{pp}</span>
                                                                })}
                                                            </span>
                                                            {(mode != FileTreeMode::CompactInspector).then(|| view! {
                                                                <button
                                                                    type="button"
                                                                    class=prio_cls
                                                                    title="Cycle priority (Normal \u{2192} High \u{2192} Skip)"
                                                                    on:click=move |_| {
                                                                        let cur_sel = selected.with_untracked(|s| s.get(fi).copied().unwrap_or(false));
                                                                        let cur_hi = high_priority.with_untracked(|h| h.get(fi).copied().unwrap_or(false));
                                                                        if !cur_sel {
                                                                            // Skip -> Normal
                                                                            selected.update(|s| if let Some(slot) = s.get_mut(fi) { *slot = true; });
                                                                            high_priority.update(|h| if let Some(slot) = h.get_mut(fi) { *slot = false; });
                                                                        } else if !cur_hi {
                                                                            // Normal -> High
                                                                            high_priority.update(|h| if let Some(slot) = h.get_mut(fi) { *slot = true; });
                                                                        } else {
                                                                            // High -> Skip
                                                                            selected.update(|s| if let Some(slot) = s.get_mut(fi) { *slot = false; });
                                                                            high_priority.update(|h| if let Some(slot) = h.get_mut(fi) { *slot = false; });
                                                                        }
                                                                    }
                                                                >
                                                                    {prio_label}
                                                                </button>
                                                            })}
                                                            {(mode != FileTreeMode::AddPicker).then(|| {
                                                                if let Some(entry_id) = committed_entry {
                                                                    let href = files_entry_href(&dest_id, &entry_id);
                                                                    view! {
                                                                        <a
                                                                            href=href
                                                                            class="torrents-badge is-committed"
                                                                            title="Open saved file in Dar Files"
                                                                        >
                                                                            "In Files \u{2197}"
                                                                        </a>
                                                                    }.into_any()
                                                                } else {
                                                                    view! {
                                                                        <span class="torrents-vrow-prog">
                                                                            <progress class=prog_cls max="100" value=pct.to_string()/>
                                                                        </span>
                                                                    }.into_any()
                                                                }
                                                            })}
                                                            <span class="torrents-vrow-size torrents-num torrents-mono">{size_txt}</span>
                                                        </div>
                                                    }.into_any()
                                                }
                                            }
                                        }).collect_view()
                                    }}
                                </div>
                            </div>
                        }.into_any()
                    }}
                </div>

                <div class=move || if dirty_total.get() != 0 { "torrents-tree-footer is-dirty" } else { "torrents-tree-footer" }>
                    <div class="torrents-footer-stats torrents-num">
                        {move || {
                            let st = stats.get();
                            let total_files = index.with(|i| i.file_count());
                            let q = quota.get();
                            let add_bytes = if mode == FileTreeMode::AddPicker {
                                st.selected_bytes as f64
                            } else {
                                st.dirty_bytes_delta.max(0) as f64
                            };
                            let exceeds = q.would_exceed(add_bytes);
                            let dirty = dirty_total.get();
                            let delta_sign = if st.dirty_bytes_delta >= 0 { "+" } else { "-" };
                            let delta_abs = st.dirty_bytes_delta.unsigned_abs() as f64;
                            view! {
                                <strong>{format!("{} / {} \u{00b7} {}", st.selected_files, total_files, format_bytes(st.selected_bytes as f64))}</strong>
                                {if exceeds {
                                    view! { <span class="torrents-badge is-error">"Exceeds quota"</span> }.into_any()
                                } else {
                                    view! { <span class="torrents-badge is-committed">"\u{2713} Fits quota"</span> }.into_any()
                                }}
                                {(dirty > 0).then(|| view! {
                                    <span class="torrents-badge is-paused">
                                        {format!("{dirty} changed ({delta_sign}{})", format_bytes(delta_abs))}
                                    </span>
                                })}
                            }
                        }}
                    </div>

                    <div class="torrents-footer-actions">
                        {move || {
                            let dirty = dirty_total.get();
                            let st = stats.get();
                            let q = quota.get();
                            let is_busy = busy.get();
                            match mode {
                                FileTreeMode::AddPicker => {
                                    let exceeds = q.would_exceed(st.selected_bytes as f64);
                                    let sel_count = st.selected_files;
                                    view! {
                                        <button
                                            type="button"
                                            class="torrents-pill-btn is-primary"
                                            disabled=is_busy || sel_count == 0 || exceeds
                                            on:click=move |_| {
                                                if let Some(cb) = on_add_submit {
                                                    cb.try_run(build_specs());
                                                }
                                            }
                                        >
                                            {if is_busy {
                                                "Adding\u{2026}".to_owned()
                                            } else {
                                                format!("Add & download ({sel_count})")
                                            }}
                                        </button>
                                    }.into_any()
                                }
                                FileTreeMode::FullStage => {
                                    if dirty > 0 {
                                        view! {
                                            <button
                                                type="button"
                                                class="torrents-pill-btn"
                                                disabled=is_busy
                                                on:click=move |_| {
                                                    if let Some(cb) = on_discard {
                                                        cb.try_run(());
                                                    }
                                                }
                                            >
                                                "Discard"
                                            </button>
                                            <button
                                                type="button"
                                                class="torrents-pill-btn is-primary"
                                                disabled=is_busy
                                                on:click=move |_| {
                                                    if let Some(cb) = on_apply {
                                                        cb.try_run(build_specs());
                                                    }
                                                }
                                            >
                                                {if is_busy { "Applying\u{2026}" } else { "Apply" }}
                                            </button>
                                        }.into_any()
                                    } else {
                                        view! {
                                            <button
                                                type="button"
                                                class="torrents-pill-btn is-tonal"
                                                on:click=move |_| {
                                                    selected.update(|sel| sel.fill(true));
                                                }
                                            >
                                                "All"
                                            </button>
                                            <button
                                                type="button"
                                                class="torrents-pill-btn"
                                                on:click=move |_| {
                                                    selected.update(|sel| sel.fill(false));
                                                }
                                            >
                                                "None"
                                            </button>
                                        }.into_any()
                                    }
                                }
                                FileTreeMode::CompactInspector => {
                                    view! {
                                        {(dirty > 0).then(|| view! {
                                            <button
                                                type="button"
                                                class="torrents-pill-btn"
                                                disabled=is_busy
                                                on:click=move |_| {
                                                    if let Some(cb) = on_discard {
                                                        cb.try_run(());
                                                    }
                                                }
                                            >
                                                "Discard"
                                            </button>
                                            <button
                                                type="button"
                                                class="torrents-pill-btn is-primary"
                                                disabled=is_busy
                                                on:click=move |_| {
                                                    if let Some(cb) = on_apply {
                                                        cb.try_run(build_specs());
                                                    }
                                                }
                                            >
                                                {if is_busy { "Saving\u{2026}" } else { "Apply" }}
                                            </button>
                                        })}
                                        {on_expand_full_stage.map(|cb| view! {
                                            <button
                                                type="button"
                                                class="torrents-pill-btn is-tonal"
                                                on:click=move |_| { cb.try_run(()); }
                                            >
                                                <Icon name="expand"/>
                                                <span>"Expand explorer \u{2922}"</span>
                                            </button>
                                        })}
                                    }.into_any()
                                }
                            }
                        }}
                    </div>
                </div>
            </div>
        </div>
    }
}
