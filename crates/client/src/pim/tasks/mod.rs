//! Tasks workspace: modular layout with live sidebar counts, List / Board / Status Kanban
//! layouts, Smart Quick-Add, expandable subtask trees, direct-manipulation inspector,
//! Undo toast, bulk actions, keyboard shortcuts, and live PIM synchronization.

pub mod board;
pub mod inspector;
pub mod list;
pub mod model;
pub mod settings;
pub mod sidebar;
mod sync;

pub use settings::TasksSettings;

use std::collections::HashSet;
use std::sync::Arc;

use leptos::prelude::*;
use leptos::task::spawn_local;
use serde_json::{Value, json};
use wasm_bindgen::JsCast;

use board::{TasksBoard, TasksKanban};
use inspector::{TaskEditor, TaskInspector};
use list::{TasksHeader, TasksList};
use model::{
    CollectionList, ConfirmAction, ConfirmState, ITEMS_BASE, LISTS_BASE, MoveState, SmartViewVis,
    TaskData, TaskEditorMode, TaskFilterChip, TaskItem, TaskLayout, TasksPrefs, UndoChange,
    UndoSnapshot, UndoToast, apply_saved, build_display_rows, compute_counts, encode_uri,
    filter_tasks, is_conflict, list_problems, may_have_changed, merge_saved, normalize_view,
    remove_saved, sort_tasks, today_in_zone, undo_conflicts, view_label, write_problem,
};
use settings::ShortcutsDialog;
use sidebar::TasksSidebar;
use sync::{ListSync, load_tasks};

use crate::api::{self, BrowserSession, RequestError};
use crate::icons::Icon;
use crate::pim::{Collection, CollectionEditor, Done, Sharing, etag, send, use_pim};
use crate::shared::{PREFERENCES, Preferences, context, save_preferences};
use crate::ui::{Dialog, document, listen, window};
use crate::workspace::task_occurrences::ReminderInbox;
use crate::workspace::{ReactiveSelect, WorkspaceShell, browser_timezone};

#[derive(serde::Deserialize)]
struct ReminderCountResp {
    items: Vec<Value>,
}

fn is_typing_target(target: Option<web_sys::EventTarget>) -> bool {
    let Some(el) = target.and_then(|t| t.dyn_into::<web_sys::Element>().ok()) else {
        return false;
    };
    let tag = el.tag_name().to_uppercase();
    if matches!(tag.as_str(), "INPUT" | "TEXTAREA" | "SELECT") {
        return true;
    }
    if el.get_attribute("contenteditable").is_some() {
        return true;
    }
    el.closest("[role=\"dialog\"],[data-editor-pane],[data-settings-sheet],[role=\"menu\"],[role=\"listbox\"]")
        .ok()
        .flatten()
        .is_some()
}

/// Tasks application (`TasksWorkspace`).
#[component]
pub fn TasksWorkspace(session: BrowserSession, on_signed_out: Callback<()>) -> impl IntoView {
    let pim = use_pim(on_signed_out);
    let shared_prefs = context().preferences;
    let session_sv = StoredValue::new(session.clone());

    let collections: RwSignal<Vec<Collection>> = RwSignal::new(Vec::new());
    let all_items: RwSignal<Vec<TaskItem>> = RwSignal::new(Vec::new());
    let selected: RwSignal<Option<TaskItem>> = RwSignal::new(None);

    let collection = RwSignal::new(String::new());
    let view = RwSignal::new("today".to_owned());
    let sort = RwSignal::new("due".to_owned());
    let layout = RwSignal::new(TaskLayout::List);
    let active_tag = RwSignal::new(Option::<String>::None);
    let filter_chip = RwSignal::new(TaskFilterChip::All);
    let zone = RwSignal::new(browser_timezone());

    let selected_ids: RwSignal<HashSet<String>> = RwSignal::new(HashSet::new());
    let expanded_subtasks: RwSignal<HashSet<String>> = RwSignal::new(HashSet::new());
    let hidden_board_lists: RwSignal<HashSet<String>> = RwSignal::new(HashSet::new());

    let error = RwSignal::new(String::new());
    let selection_error = RwSignal::new(String::new());
    let loading = RwSignal::new(true);
    let busy = RwSignal::new(false);
    let toast: RwSignal<Option<UndoToast>> = RwSignal::new(None);
    let toast_seq = RwSignal::new(0u32);
    let reminder_count = RwSignal::new(0usize);

    let collection_editor: RwSignal<Option<Option<Collection>>> = RwSignal::new(None);
    let sharing: RwSignal<Option<Collection>> = RwSignal::new(None);
    let task_editor: RwSignal<Option<TaskEditorMode>> = RwSignal::new(None);
    let confirm: RwSignal<Option<ConfirmState>> = RwSignal::new(None);
    let move_dialog: RwSignal<Option<MoveState>> = RwSignal::new(None);
    let inbox = RwSignal::new(false);
    let shortcuts_open = RwSignal::new(false);

    let sync = StoredValue::new(ListSync::default());
    // Moves after each write, for what is read besides the list (the open task).
    let written = RwSignal::new(0u32);
    let sel_seq = RwSignal::new(0u32);
    let reload = RwSignal::new(0u32);
    let prefs_applied = RwSignal::new(false);

    let prefs = Memo::new(move |_| {
        shared_prefs.value.with(|p| {
            let mut out = TasksPrefs::default();
            if let Some(p) = p {
                if let Some(v) = p.rest.get("tasksView").and_then(Value::as_str) {
                    out.default_view = normalize_view(v);
                }
                if let Some(s) = p.rest.get("tasksSort").and_then(Value::as_str) {
                    out.default_sort = s.to_owned();
                }
                if let Some(l) = p.rest.get("tasksLayout").and_then(Value::as_str) {
                    out.default_layout = TaskLayout::from_str(l);
                }
                if let Some(dl) = p.rest.get("tasksDefaultList").and_then(Value::as_str) {
                    out.default_list = dl.to_owned();
                }
                if let Some(b) = p.rest.get("tasksShowCompleted").and_then(Value::as_bool) {
                    out.show_completed_inline = b;
                }
                if let Some(b) = p.rest.get("tasksExpandSubtasks").and_then(Value::as_bool) {
                    out.expand_subtasks = b;
                }
                if let Some(b) = p.rest.get("tasksShowPace").and_then(Value::as_bool) {
                    out.show_pace = b;
                }
                if let Some(b) = p.rest.get("tasksConfirmDelete").and_then(Value::as_bool) {
                    out.confirm_delete = b;
                }
                out.smart_views = SmartViewVis::from_value(p.rest.get("tasksSmartViews"));
            }
            out
        })
    });

    let pref_zone = Memo::new(move |_| {
        shared_prefs.value.with(|p| {
            p.as_ref()
                .and_then(|p| p.rest.get("timezone").and_then(Value::as_str))
                .map(str::to_owned)
        })
    });

    Effect::new(move |_| {
        // Setting the same timezone again would load every task again.
        if let Some(z) = pref_zone.get()
            && zone.with_untracked(|current| *current != z)
        {
            zone.set(z);
        }
    });

    // Apply default view, sort, and layout once preferences load, and keep sort/layout reactive when changed in Settings.
    Effect::new(move |_| {
        let has_prefs = shared_prefs.value.with(Option::is_some);
        if !has_prefs {
            return;
        }
        let p = prefs.get();
        if !prefs_applied.get_untracked() {
            prefs_applied.set(true);
            view.set(p.default_view.clone());
            sort.set(p.default_sort.clone());
            layout.set(p.default_layout);
        } else {
            // Keep default sort / layout / view synced if changed while settings sheet is open.
            sort.set(p.default_sort.clone());
        }
    });

    let show_toast = move |message: String, snapshot: Option<UndoSnapshot>| {
        let seq = toast_seq.try_get_untracked().unwrap_or_default() + 1;
        toast_seq.try_set(seq);
        toast.try_set(Some(UndoToast { message, snapshot }));
        spawn_local(async move {
            crate::sleep(6000).await;
            if toast_seq.try_get_untracked() == Some(seq) {
                toast.try_set(None);
            }
        });
    };

    let today = Memo::new(move |_| today_in_zone(&zone.get()));
    let counts = Memo::new(move |_| {
        let items = all_items.get();
        let t = today.get();
        compute_counts(&items, &t)
    });

    let current_collection = Memo::new(move |_| {
        let cid = collection.get();
        collections.with(|cols| cols.iter().find(|c| c.id == cid).cloned())
    });

    let quick_target = Memo::new(move |_| {
        if let Some(c) = current_collection.get()
            && c.role != "read"
        {
            return Some(c);
        }
        let pref_list = prefs.with(|p| p.default_list.clone());
        if !pref_list.is_empty()
            && let Some(c) = collections.with(|cols| {
                cols.iter()
                    .find(|c| c.id == pref_list && c.role != "read")
                    .cloned()
            })
        {
            return Some(c);
        }
        collections.with(|cols| cols.iter().find(|c| c.role != "read").cloned())
    });

    let close_task = move || {
        selected.try_set(None);
        model::set_url_item(None);
    };

    // Fetches all task lists and every task in them, so smart views, counts, tags, Today's pace,
    // subtask trees, List Board and Status Kanban stay instant and complete. Returns once the
    // page shows everything known, or as soon as a newer load or a write replaced this one.
    let load_list = move || async move {
        let Some(generation) = sync.try_update_value(ListSync::start) else {
            return;
        };
        let current = move || sync.try_with_value(|s| s.is_current(generation)) == Some(true);
        loop {
            let loaded = async {
                let lists = api::get::<CollectionList>(LISTS_BASE)
                    .await
                    .map_err(|e| e.message)?;
                let revision = api::loaded_pim_revision();
                if sync.try_update_value(|s| s.begin_pages(generation, revision)) != Some(true) {
                    return Ok(None);
                }
                // An unchanged value keeps the details and their focus.
                if collections.with_untracked(|c| *c != lists.items) {
                    collections.set(lists.items);
                }
                load_tasks("", "due", &zone.get_untracked(), current).await
            }
            .await;
            if !current() {
                return;
            }
            match loaded {
                Ok(Some(items)) => {
                    // If expand_subtasks preference is enabled, auto-expand parents on first load.
                    if prefs.with_untracked(|p| p.expand_subtasks)
                        && expanded_subtasks.with_untracked(HashSet::is_empty)
                    {
                        let parents: HashSet<String> = items
                            .iter()
                            .filter(|t| !t.children_slice().is_empty())
                            .map(|t| t.id.clone())
                            .collect();
                        if !parents.is_empty() {
                            expanded_subtasks.set(parents);
                        }
                    }
                    all_items.set(items);
                    loading.set(false);
                }
                Ok(None) => return,
                Err(message) => {
                    // The tasks shown stay; a part of the list never replaces them.
                    error.set(message);
                    loading.set(false);
                    sync.update_value(|s| s.fail(generation));
                    return;
                }
            }
            // Best-effort refresh of due reminder badge count.
            if let Ok(rems) = api::get::<ReminderCountResp>("/api/v1/pim/reminders").await {
                reminder_count.try_set(rems.items.len());
            }
            let revision = api::loaded_pim_revision();
            if sync.try_update_value(|s| s.finish(generation, revision)) != Some(true) {
                return;
            }
        }
    };

    // Loads the list if a response came from a newer revision than it: once this page has seen
    // that revision, no live notification reports it any more.
    let follow_revision = move || {
        let revision = api::loaded_pim_revision();
        if sync.try_update_value(|s| s.seen(revision)) == Some(true) {
            spawn_local(load_list());
        }
    };

    // Every write runs between `begin_write` and one of the two ends below. Live notifications
    // wait for the end, so the write and its notifications load the list once.
    let begin_write = move || {
        busy.try_set(true);
        error.try_set(String::new());
        sync.try_update_value(ListSync::begin_write);
    };
    let end_write = move |changed: bool| {
        if changed {
            written.try_update(|n| *n += 1);
        }
        sync.try_update_value(|s| s.end_write(changed)) == Some(true)
    };
    // For writes whose result `show_saved` already put on the page.
    let finish_write = move |changed: bool| {
        if end_write(changed) {
            spawn_local(load_list());
        }
        busy.try_set(false);
    };
    // For writes that return no tasks: the page stays busy until it has the new revisions.
    let finish_write_and_load = move |changed: bool| async move {
        if end_write(changed) {
            load_list().await;
        }
        busy.try_set(false);
    };

    let show_saved = move |rows: Vec<TaskItem>| {
        if rows.is_empty() {
            return;
        }
        let merged = selected.try_with_untracked(|s| {
            let open = s.as_ref()?;
            let row = rows
                .iter()
                .find(|r| r.id == open.id && r.revision >= open.revision)?;
            Some(merge_saved(open, row.clone())).filter(|next| next != open)
        });
        if let Some(Some(next)) = merged {
            selected.try_set(Some(next));
        }
        let lists = collections.try_get_untracked().unwrap_or_default();
        all_items.try_update(|items| apply_saved(items, rows, &lists));
    };

    let open_task_async = move |id: String| async move {
        match api::get::<TaskItem>(&format!("{ITEMS_BASE}/{}", encode_uri(&id))).await {
            Ok(value) => {
                model::set_url_item(Some(&value.id));
                selected.try_set(Some(value));
                follow_revision();
            }
            Err(cause) => {
                error.try_set(cause.message);
            }
        }
    };

    let open_task = move |id: String| {
        spawn_local(open_task_async(id));
    };

    Effect::new(move |previous: Option<(String, u32)>| {
        pim.epoch.track();
        let inputs = (zone.get(), reload.get());
        let start = if previous.as_ref() == Some(&inputs) {
            sync.try_update_value(ListSync::changed)
        } else {
            loading.set(true);
            sync.try_update_value(ListSync::restart)
        };
        if start == Some(true) {
            spawn_local(load_list());
        }
        inputs
    });

    // Deep-link ?item=<id> on initial mount.
    {
        let initial_item = web_sys::UrlSearchParams::new_with_str(
            &window().location().search().unwrap_or_default(),
        )
        .ok()
        .and_then(|p| p.get("item"));
        if let Some(id) = initial_item
            && !id.is_empty()
        {
            spawn_local(async move {
                match api::get::<TaskItem>(&format!("{ITEMS_BASE}/{}", encode_uri(&id))).await {
                    Ok(value) => {
                        selected.try_set(Some(value));
                    }
                    Err(cause) => {
                        error.try_set(cause.message);
                    }
                }
            });
        }
    }

    // Refresh the selected task whenever live PIM data changes or a new task is selected.
    let selected_id = Memo::new(move |_| selected.with(|s| s.as_ref().map(|i| i.id.clone())));
    Effect::new(move |_| {
        pim.epoch.track();
        written.track();
        selection_error.set(String::new());
        let seq = sel_seq.get_untracked() + 1;
        sel_seq.set(seq);
        let Some(id) = selected_id.get() else { return };
        spawn_local(async move {
            match api::get::<TaskItem>(&format!("{ITEMS_BASE}/{}", encode_uri(&id))).await {
                Ok(value) if sel_seq.try_get_untracked() == Some(seq) => {
                    // An older answer or an equal one leaves the open details as they are.
                    let newer = selected.with_untracked(|s| {
                        s.as_ref().is_none_or(|open| {
                            open.id != value.id
                                || (open.revision <= value.revision && *open != value)
                        })
                    });
                    if newer {
                        selected.set(Some(value));
                    }
                    follow_revision();
                }
                Err(cause) if sel_seq.try_get_untracked() == Some(seq) => {
                    if matches!(cause.status, 401 | 403 | 404 | 410) {
                        close_task();
                        error.try_set("The selected item is no longer accessible.".into());
                    } else {
                        selection_error.try_set(
                            "This task could not be refreshed. Your editor is still open.".into(),
                        );
                    }
                }
                _ => {}
            }
        });
    });

    // Filtered items for List & Kanban.
    let filtered_items = Memo::new(move |_| {
        let all = all_items.get();
        let v = view.get();
        let col = collection.get();
        let tg = active_tag.get();
        let chip = filter_chip.get();
        let t = today.get();
        let mut out = filter_tasks(&all, &v, &col, tg.as_deref(), chip, &t);
        sort_tasks(&mut out, &sort.get(), &t);
        out
    });

    // Display rows (top-level + nested subtasks) and completed drawer rows for List view.
    // Deliberately does NOT subscribe to `selected` so `.workspace-row-content` DOM nodes keep
    // identity for focus restoration on Escape/close.
    let list_split = Memo::new(move |_| {
        let filtered = filtered_items.get();
        let all = all_items.get();
        let s = sort.get();
        let t = today.get();
        let separate_completed = view.get() != "completed";
        build_display_rows(filtered, &all, &s, &t, separate_completed)
    });
    let display_rows = Memo::new(move |_| list_split.with(|(d, _)| d.clone()));
    let completed_rows = Memo::new(move |_| list_split.with(|(_, c)| c.clone()));

    let save_pref_field = move |key: &'static str, value: Value| {
        let sess = session_sv.get_value();
        spawn_local(async move {
            if let Ok(old) = api::get::<Preferences>(PREFERENCES).await {
                let rev = old.revision;
                let mut body = serde_json::to_value(&old).unwrap_or_else(|_| json!({}));
                if let Some(obj) = body.as_object_mut() {
                    obj.insert(key.into(), value);
                }
                if let Ok(next) = save_preferences(body, rev, &sess).await {
                    shared_prefs.value.try_set(Some(next));
                }
            }
        });
    };

    let patch_task_data = move |row: TaskItem, next_data: TaskData, toast_msg: Option<String>| {
        let csrf = session_sv.with_value(|s| s.csrf_token.clone());
        spawn_local(async move {
            begin_write();
            match send::<TaskItem>(
                &format!("{ITEMS_BASE}/{}", encode_uri(&row.id)),
                "PUT",
                Some(json!({ "data": next_data })),
                &csrf,
                Some(etag(&row.id, row.revision)),
            )
            .await
            {
                Ok(updated) => {
                    if let Some(msg) = toast_msg {
                        show_toast(msg, UndoSnapshot::restore(UndoChange::new(&row, &updated)));
                    }
                    show_saved(vec![updated]);
                    finish_write(true);
                }
                Err(cause) => {
                    error.try_set(write_problem(&row.data.title, &cause));
                    finish_write(may_have_changed(&cause));
                }
            }
        });
    };

    let toggle_star = move |row: TaskItem| {
        let mut next = row.data.clone();
        if row.is_starred() {
            next.starred = false;
            if (1..=4).contains(&next.priority) {
                next.priority = 0;
            }
        } else {
            next.starred = true;
        }
        let msg = if next.starred {
            format!("Starred \u{201c}{}\u{201d}", row.data.title)
        } else {
            format!("Removed star from \u{201c}{}\u{201d}", row.data.title)
        };
        patch_task_data(row, next, Some(msg));
    };

    let complete_task = move |row: TaskItem| {
        let csrf = session_sv.with_value(|s| s.csrf_token.clone());
        spawn_local(async move {
            busy.try_set(true);
            error.try_set(String::new());
            let reopen = row.is_done();
            // The change starts from the saved task, never from the row, which may be older.
            let full = match api::get::<TaskItem>(&format!("{ITEMS_BASE}/{}", encode_uri(&row.id)))
                .await
            {
                Ok(full) => full,
                Err(cause) => {
                    error.try_set(cause.message);
                    busy.try_set(false);
                    return;
                }
            };
            let recurring = full.data.recurring || !full.data.recurrence.is_empty();
            if !recurring
                && !reopen
                && full
                    .children_slice()
                    .iter()
                    .any(|c| !matches!(c.status.as_str(), "COMPLETED" | "CANCELLED"))
            {
                confirm.try_set(Some(ConfirmState {
                    title: "Complete task and subtasks?".into(),
                    text: "All unfinished subtasks will be marked completed. Reopening the parent later will keep its children completed.".into(),
                    destructive: false,
                    action: ConfirmAction::CompleteWithSubtasks {
                        id: full.id,
                        revision: full.revision,
                    },
                    alternative: None,
                }));
                follow_revision();
                busy.try_set(false);
                return;
            }
            let (status, progress) = if reopen {
                ("NEEDS-ACTION", 0)
            } else {
                ("COMPLETED", 100)
            };
            if recurring {
                let mut edited = full;
                let next = edited.next_occurrence.clone();
                edited.editing_occurrence_id = next.as_ref().map(|o| o.recurrence_id.clone());
                if let Some(occurrence) = next {
                    edited.data = occurrence.data;
                }
                edited.data.status = status.into();
                edited.data.progress = progress;
                task_editor.try_set(Some(TaskEditorMode::Edit(edited)));
                show_toast(
                    "Choose an occurrence in the task editor to complete it.".into(),
                    None,
                );
                follow_revision();
                busy.try_set(false);
                return;
            }
            if full.is_done() != reopen {
                // Someone else already did it.
                show_saved(vec![full]);
                follow_revision();
                busy.try_set(false);
                return;
            }
            let mut next = full.data.clone();
            next.status = status.into();
            next.progress = progress;
            begin_write();
            match send::<TaskItem>(
                &format!("{ITEMS_BASE}/{}", encode_uri(&full.id)),
                "PUT",
                Some(json!({ "data": next })),
                &csrf,
                Some(etag(&full.id, full.revision)),
            )
            .await
            {
                Ok(updated) => {
                    show_toast(
                        format!(
                            "{} \u{201c}{}\u{201d}",
                            if reopen { "Reopened" } else { "Completed" },
                            updated.data.title
                        ),
                        UndoSnapshot::restore(UndoChange::new(&full, &updated)),
                    );
                    show_saved(vec![updated]);
                    finish_write(true);
                }
                Err(cause) => {
                    error.try_set(write_problem(&full.data.title, &cause));
                    finish_write(may_have_changed(&cause));
                }
            }
        });
    };

    let delete_task_direct = move |row: TaskItem| {
        let csrf = session_sv.with_value(|s| s.csrf_token.clone());
        spawn_local(async move {
            begin_write();
            match send::<Value>(
                &format!("{ITEMS_BASE}/{}", encode_uri(&row.id)),
                "DELETE",
                None,
                &csrf,
                Some(etag(&row.id, row.revision)),
            )
            .await
            {
                Ok(_) => {
                    if selected.try_with_untracked(|s| s.as_ref().is_some_and(|x| x.id == row.id))
                        == Some(true)
                    {
                        close_task();
                    }
                    all_items.try_update(|items| remove_saved(items, &row.id));
                    show_toast(
                        format!("Deleted \u{201c}{}\u{201d}", row.data.title),
                        Some(UndoSnapshot::RecreateTask {
                            collection_id: row.collection_id,
                            data: row.data,
                        }),
                    );
                    finish_write(true);
                }
                Err(cause) => {
                    error.try_set(write_problem(&row.data.title, &cause));
                    finish_write(may_have_changed(&cause));
                }
            }
        });
    };

    let remove_task = move |row: TaskItem| {
        let need_confirm = prefs.with_untracked(|p| p.confirm_delete);
        spawn_local(async move {
            match api::get::<TaskItem>(&format!("{ITEMS_BASE}/{}", encode_uri(&row.id))).await {
                Ok(full) => {
                    let has_children = !full.children_slice().is_empty();
                    if !need_confirm && !has_children {
                        delete_task_direct(full);
                        return;
                    }
                    confirm.try_set(Some(ConfirmState {
                        title: "Delete task?".into(),
                        destructive: true,
                        text: if has_children {
                            "Deleting this task keeps its subtasks as top-level tasks. You can instead delete the entire subtree.".into()
                        } else {
                            "This permanently removes the task.".into()
                        },
                        action: ConfirmAction::DeleteTask {
                            id: full.id.clone(),
                            revision: full.revision,
                            children: has_children.then_some("detach"),
                        },
                        alternative: has_children.then(|| {
                            (
                                "Delete task and all subtasks".into(),
                                ConfirmAction::DeleteTask {
                                    id: full.id,
                                    revision: full.revision,
                                    children: Some("delete"),
                                },
                            )
                        }),
                    }));
                }
                Err(cause) => {
                    error.try_set(cause.message);
                }
            }
        });
    };

    let open_subtask_editor = move |parent: TaskItem| {
        let mut data = parent.data.clone();
        data.title = String::new();
        data.parent_uid = parent.uid.clone();
        data.status = "NEEDS-ACTION".into();
        data.progress = 0;
        data.completed_at = String::new();
        data.recurrence = String::new();
        data.recurring = false;
        data.reminder_minutes = None;
        task_editor.set(Some(TaskEditorMode::New {
            collection_id: Some(parent.collection_id),
            data: Some(data),
        }));
    };

    let quick_add = move |title: String,
                          due_override: Option<String>,
                          pri_override: Option<i32>,
                          list_override: Option<String>| {
        let target_id = list_override
            .or_else(|| quick_target.get_untracked().map(|c| c.id))
            .unwrap_or_default();
        if target_id.is_empty() || title.trim().is_empty() {
            return;
        }
        let target_name = collections
            .with_untracked(|cols| {
                cols.iter()
                    .find(|c| c.id == target_id)
                    .map(|c| c.name.clone())
            })
            .unwrap_or_else(|| "Tasks".into());
        let cur_view = view.get_untracked();
        let in_list = !collection.with_untracked(String::is_empty);
        let cur_today = today.get_untracked();
        let cur_tag = active_tag.get_untracked();
        let csrf = session_sv.with_value(|s| s.csrf_token.clone());

        spawn_local(async move {
            begin_write();
            let mut data = json!({ "title": title.trim() });
            if let Some(obj) = data.as_object_mut() {
                let effective_due = due_override.or_else(|| {
                    if !in_list && cur_view == "today" {
                        Some(cur_today)
                    } else {
                        None
                    }
                });
                if let Some(d) = effective_due {
                    obj.insert("due".into(), Value::String(d));
                    obj.insert("start".into(), Value::String(String::new()));
                    obj.insert("allDay".into(), Value::Bool(true));
                    obj.insert("timezone".into(), Value::String("floating".into()));
                }
                if let Some(p) = pri_override {
                    obj.insert("priority".into(), Value::from(p));
                } else if !in_list && (cur_view == "starred" || cur_view == "important") {
                    obj.insert("starred".into(), Value::Bool(true));
                }
                if let Some(tg) = cur_tag {
                    obj.insert("categories".into(), json!([tg]));
                }
            }
            let body = json!({ "collectionId": target_id, "data": data });
            match send::<TaskItem>(ITEMS_BASE, "POST", Some(body), &csrf, None).await {
                Ok(row) => {
                    show_toast(
                        format!("Added \u{201c}{}\u{201d} to {target_name}", row.data.title),
                        None,
                    );
                    show_saved(vec![row]);
                    finish_write(true);
                }
                Err(cause) => {
                    let changed = may_have_changed(&cause);
                    error.try_set(cause.message);
                    finish_write(changed);
                }
            }
        });
    };

    let quick_subtask = move |parent: TaskItem, title: String| {
        let csrf = session_sv.with_value(|s| s.csrf_token.clone());
        let parent_id = parent.id.clone();
        spawn_local(async move {
            begin_write();
            let data = json!({
                "title": title,
                "parentUid": parent.uid,
                "status": "NEEDS-ACTION",
                "progress": 0,
            });
            let body = json!({ "collectionId": parent.collection_id, "data": data });
            match send::<TaskItem>(ITEMS_BASE, "POST", Some(body), &csrf, None).await {
                Ok(row) => {
                    expanded_subtasks.try_update(|e| {
                        e.insert(parent_id.clone());
                    });
                    show_saved(vec![row]);
                    open_task_async(parent_id).await;
                    finish_write(true);
                }
                Err(cause) => {
                    let changed = may_have_changed(&cause);
                    error.try_set(cause.message);
                    finish_write(changed);
                }
            }
        });
    };

    let duplicate_task = move |row: TaskItem| {
        let csrf = session_sv.with_value(|s| s.csrf_token.clone());
        spawn_local(async move {
            begin_write();
            match send::<Value>(
                &format!("{ITEMS_BASE}/{}/copy", encode_uri(&row.id)),
                "POST",
                Some(json!({ "collectionId": row.collection_id })),
                &csrf,
                Some(etag(&row.id, row.revision)),
            )
            .await
            {
                Ok(_) => {
                    show_toast(
                        format!("Duplicated \u{201c}{}\u{201d}", row.data.title),
                        None,
                    );
                    finish_write_and_load(true).await;
                }
                Err(cause) => {
                    error.try_set(write_problem(&row.data.title, &cause));
                    finish_write_and_load(may_have_changed(&cause)).await;
                }
            }
        });
    };

    let run_undo = move || {
        let Some(t) = toast.get_untracked() else {
            return;
        };
        toast.set(None);
        let Some(snap) = t.snapshot else { return };
        let csrf = session_sv.with_value(|s| s.csrf_token.clone());
        spawn_local(async move {
            begin_write();
            match snap {
                UndoSnapshot::Restore { changes } => {
                    let total = changes.len();
                    let (mut saved, mut conflicts) = (Vec::new(), Vec::new());
                    let (mut left, mut problems) = (Vec::new(), Vec::new());
                    for change in changes {
                        // Only the fields the action changed, over the revision it produced.
                        match send::<TaskItem>(
                            &format!("{ITEMS_BASE}/{}", encode_uri(&change.id)),
                            "PUT",
                            Some(json!({ "data": change.fields })),
                            &csrf,
                            Some(etag(&change.id, change.revision)),
                        )
                        .await
                        {
                            Ok(row) => saved.push(row),
                            Err(cause) if is_conflict(&cause) => conflicts.push(change.title),
                            Err(cause) => {
                                problems.push(write_problem(&change.title, &cause));
                                left.push(change);
                            }
                        }
                    }
                    show_saved(saved);
                    let mut message = Vec::new();
                    if !conflicts.is_empty() {
                        message.push(undo_conflicts(&conflicts, total));
                    }
                    if !problems.is_empty() {
                        message.push(list_problems(&problems));
                        show_toast(
                            "Undo did not finish.".into(),
                            Some(UndoSnapshot::Restore { changes: left }),
                        );
                    }
                    if !message.is_empty() {
                        error.try_set(message.join(" "));
                    }
                }
                UndoSnapshot::RecreateTask {
                    collection_id,
                    data,
                } => {
                    let body = json!({ "collectionId": collection_id, "data": data });
                    match send::<TaskItem>(ITEMS_BASE, "POST", Some(body), &csrf, None).await {
                        Ok(row) => show_saved(vec![row]),
                        Err(cause) => {
                            error.try_set(format!(
                                "\u{201c}{}\u{201d} could not be restored: {}",
                                data.title, cause.message
                            ));
                            show_toast(
                                "Undo did not finish.".into(),
                                Some(UndoSnapshot::RecreateTask {
                                    collection_id,
                                    data,
                                }),
                            );
                        }
                    }
                }
            }
            finish_write(true);
        });
    };

    // Changes several tasks one after another. Undo covers those that were saved; the others
    // are named and stay selected.
    let change_tasks = move |rows: Vec<TaskItem>,
                             mutate: fn(&mut TaskData, &str),
                             describe: Box<dyn Fn(usize) -> String>| {
        if rows.is_empty() {
            return;
        }
        let t = today.get_untracked();
        let csrf = session_sv.with_value(|s| s.csrf_token.clone());
        spawn_local(async move {
            begin_write();
            let (mut changes, mut saved, mut problems) = (Vec::new(), Vec::new(), Vec::new());
            let mut done = HashSet::new();
            for row in rows {
                let mut next = row.data.clone();
                mutate(&mut next, &t);
                if next == row.data {
                    done.insert(row.id);
                    continue;
                }
                match send::<TaskItem>(
                    &format!("{ITEMS_BASE}/{}", encode_uri(&row.id)),
                    "PUT",
                    Some(json!({ "data": next })),
                    &csrf,
                    Some(etag(&row.id, row.revision)),
                )
                .await
                {
                    Ok(updated) => {
                        changes.extend(UndoChange::new(&row, &updated));
                        saved.push(updated);
                        done.insert(row.id);
                    }
                    Err(cause) => problems.push(write_problem(&row.data.title, &cause)),
                }
            }
            let changed = !saved.is_empty() || !problems.is_empty();
            show_saved(saved);
            selected_ids.try_update(|ids| ids.retain(|id| !done.contains(id)));
            if !done.is_empty() {
                show_toast(describe(done.len()), UndoSnapshot::restore(changes));
            }
            if !problems.is_empty() {
                error.try_set(list_problems(&problems));
            }
            finish_write(changed);
        });
    };

    let move_overdue_to_today = move || {
        let t = today.get_untracked();
        let overdue_rows: Vec<TaskItem> = display_rows
            .get_untracked()
            .into_iter()
            .map(|d| d.item)
            .filter(|r| r.role != "read" && r.is_overdue(&t))
            .collect();
        change_tasks(
            overdue_rows,
            |d, t| {
                d.due = t.to_owned();
                d.all_day = true;
                d.timezone = "floating".into();
            },
            Box::new(|count| {
                format!(
                    "Moved {count} overdue task{} to Today",
                    if count == 1 { "" } else { "s" }
                )
            }),
        );
    };

    let selected_rows_vec = move || -> Vec<TaskItem> {
        let ids = selected_ids.get_untracked();
        all_items
            .get_untracked()
            .into_iter()
            .filter(|t| ids.contains(&t.id) && t.role != "read")
            .collect()
    };

    let bulk_mutate =
        move |rows: Vec<TaskItem>, label: &'static str, mutate: fn(&mut TaskData, &str)| {
            change_tasks(
                rows,
                mutate,
                Box::new(move |count| {
                    format!("{label} {count} task{}", if count == 1 { "" } else { "s" })
                }),
            );
        };

    let complete_rows = move |rows| {
        bulk_mutate(rows, "Completed", |d, _| {
            d.status = "COMPLETED".into();
            d.progress = 100;
        });
    };

    let run_confirm = move |action: ConfirmAction| {
        let csrf = session_sv.with_value(|s| s.csrf_token.clone());
        spawn_local(async move {
            // Bulk changes manage their own write and refresh.
            if !matches!(action, ConfirmAction::CompleteSeries { .. }) {
                begin_write();
            }
            let mut problems = Vec::new();
            let result: Result<(), RequestError> = match action {
                ConfirmAction::CompleteSeries { rows } => {
                    confirm.try_set(None);
                    complete_rows(rows);
                    return;
                }
                ConfirmAction::DeleteTask {
                    id,
                    revision,
                    children,
                } => {
                    let body = children.map(|c| json!({ "children": c }));
                    send::<Value>(
                        &format!("{ITEMS_BASE}/{}", encode_uri(&id)),
                        "DELETE",
                        body,
                        &csrf,
                        Some(etag(&id, revision)),
                    )
                    .await
                    .map(|_| close_task())
                }
                ConfirmAction::CompleteWithSubtasks { id, revision } => {
                    match send::<Value>(
                        &format!("{ITEMS_BASE}/{}/complete", encode_uri(&id)),
                        "POST",
                        Some(json!({ "children": "complete" })),
                        &csrf,
                        Some(etag(&id, revision)),
                    )
                    .await
                    {
                        Ok(_) => {
                            open_task_async(id).await;
                            Ok(())
                        }
                        Err(cause) => Err(cause),
                    }
                }
                ConfirmAction::DeleteList { id, revision } => send::<Value>(
                    &format!("{LISTS_BASE}/{}", encode_uri(&id)),
                    "DELETE",
                    None,
                    &csrf,
                    Some(etag(&id, revision)),
                )
                .await
                .map(|_| {
                    if collection.try_get_untracked().as_ref() == Some(&id) {
                        collection.try_set(String::new());
                    }
                    if selected
                        .try_with_untracked(|s| s.as_ref().is_some_and(|x| x.collection_id == id))
                        == Some(true)
                    {
                        close_task();
                    }
                }),
                ConfirmAction::BulkDelete { rows } => {
                    let mut done = HashSet::new();
                    for row in rows {
                        match send::<Value>(
                            &format!("{ITEMS_BASE}/{}", encode_uri(&row.id)),
                            "DELETE",
                            None,
                            &csrf,
                            Some(etag(&row.id, row.revision)),
                        )
                        .await
                        {
                            Ok(_) => {
                                done.insert(row.id);
                            }
                            Err(cause) => problems.push(write_problem(&row.data.title, &cause)),
                        }
                    }
                    selected_ids.try_update(|ids| ids.retain(|id| !done.contains(id)));
                    close_task();
                    Ok(())
                }
            };
            let changed = match result {
                Ok(()) => {
                    confirm.try_set(None);
                    true
                }
                Err(cause) => {
                    let changed = may_have_changed(&cause);
                    if is_conflict(&cause) {
                        // The dialog asked about a revision that is gone.
                        confirm.try_set(None);
                        problems.push(
                            "This was changed or removed elsewhere, so nothing was done. Check it and try again."
                                .to_owned(),
                        );
                    } else {
                        problems.push(cause.message);
                    }
                    changed
                }
            };
            if !problems.is_empty() {
                error.try_set(list_problems(&problems));
            }
            finish_write_and_load(changed).await;
        });
    };

    // Single-key keyboard shortcuts (outside inputs/dialogs/editors).
    Effect::new(move |_| {
        listen(&document(), "keydown", false, move |event| {
            let Ok(ke) = event.dyn_into::<web_sys::KeyboardEvent>() else {
                return;
            };
            if ke.ctrl_key() || ke.meta_key() || ke.alt_key() || ke.default_prevented() {
                return;
            }
            let key = ke.key();
            if key == "Escape" {
                if !selected_ids.with_untracked(HashSet::is_empty) {
                    ke.prevent_default();
                    selected_ids.set(HashSet::new());
                    return;
                }
                if selected.with_untracked(Option::is_some) && !is_typing_target(ke.target()) {
                    ke.prevent_default();
                    close_task();
                    return;
                }
                return;
            }
            if is_typing_target(ke.target()) {
                return;
            }
            match key.as_str() {
                "c" | "C" => {
                    ke.prevent_default();
                    if !collections.with_untracked(|cols| cols.iter().any(|c| c.role != "read")) {
                        collection_editor.set(Some(None));
                    } else {
                        task_editor.set(Some(TaskEditorMode::New {
                            collection_id: None,
                            data: None,
                        }));
                    }
                }
                "?" => {
                    ke.prevent_default();
                    shortcuts_open.set(true);
                }
                "1" => {
                    ke.prevent_default();
                    layout.set(TaskLayout::List);
                }
                "2" => {
                    ke.prevent_default();
                    layout.set(TaskLayout::Board);
                }
                "3" => {
                    ke.prevent_default();
                    layout.set(TaskLayout::Kanban);
                }
                "j" | "J" | "k" | "K" => {
                    let rows = display_rows.get_untracked();
                    if rows.is_empty() {
                        return;
                    }
                    ke.prevent_default();
                    let cur_id = selected.with_untracked(|s| s.as_ref().map(|x| x.id.clone()));
                    let idx = cur_id
                        .as_deref()
                        .and_then(|id| rows.iter().position(|r| r.item.id == id));
                    let next_idx = match (idx, key.as_str()) {
                        (Some(i), "j" | "J") => (i + 1).min(rows.len() - 1),
                        (Some(i), _) => i.saturating_sub(1),
                        (None, _) => 0,
                    };
                    open_task(rows[next_idx].item.id.clone());
                }
                " " => {
                    if let Some(row) = selected.get_untracked()
                        && row.role != "read"
                    {
                        ke.prevent_default();
                        complete_task(row);
                    }
                }
                "s" | "S" => {
                    if let Some(row) = selected.get_untracked()
                        && row.role != "read"
                    {
                        ke.prevent_default();
                        toggle_star(row);
                    }
                }
                "e" | "E" => {
                    if let Some(row) = selected.get_untracked()
                        && row.role != "read"
                    {
                        ke.prevent_default();
                        task_editor.set(Some(TaskEditorMode::Edit(row)));
                    }
                }
                "x" | "X" => {
                    if let Some(row) = selected.get_untracked() {
                        ke.prevent_default();
                        selected_ids.update(|set| {
                            if !set.remove(&row.id) {
                                set.insert(row.id);
                            }
                        });
                    }
                }
                _ => {}
            }
        });
    });

    let heading_title = Signal::derive(move || {
        if layout.get() == TaskLayout::Board {
            return "Board".to_owned();
        }
        if let Some(c) = current_collection.get() {
            c.name
        } else {
            view_label(&view.get()).to_owned()
        }
    });

    let total_count = Signal::derive(move || {
        if layout.get() == TaskLayout::Board {
            counts.with(|c| c.all)
        } else {
            display_rows.with(Vec::len)
        }
    });

    let overdue_count = Signal::derive(move || counts.with(|c| c.overdue));
    let show_completed_inline = Signal::derive(move || prefs.with(|p| p.show_completed_inline));

    let sidebar: ChildrenFn = Arc::new(move || {
        view! {
            <TasksSidebar
                collections=Signal::derive(move || collections.get())
                counts=counts
                prefs=Signal::from(prefs)
                layout=layout
                view=view
                collection=collection
                active_tag=active_tag
                hidden_board_lists=hidden_board_lists
                zone=zone
                reminder_count=reminder_count
                busy=busy
                on_new_task=Callback::new(move |_| {
                    if !collections.with_untracked(|cols| cols.iter().any(|c| c.role != "read")) {
                        collection_editor.set(Some(None));
                    } else {
                        task_editor.set(Some(TaskEditorMode::New { collection_id: None, data: None }));
                    }
                })
                on_new_list=Callback::new(move |_| collection_editor.set(Some(None)))
                on_select_view=Callback::new(move |val: String| {
                    if layout.get_untracked() == TaskLayout::Board {
                        layout.set(TaskLayout::List);
                    }
                    view.set(val);
                    collection.set(String::new());
                    active_tag.set(None);
                    selected_ids.set(HashSet::new());
                    close_task();
                })
                on_select_list=Callback::new(move |c: Collection| {
                    collection.set(c.id);
                    view.set("all".into());
                    active_tag.set(None);
                    selected_ids.set(HashSet::new());
                    close_task();
                })
                on_toggle_board_list=Callback::new(move |id: String| {
                    hidden_board_lists.update(|set| {
                        if !set.remove(&id) {
                            set.insert(id);
                        }
                    });
                })
                on_toggle_tag=Callback::new(move |tg: String| {
                    active_tag.update(|cur| {
                        if cur.as_deref() == Some(tg.as_str()) {
                            *cur = None;
                        } else {
                            *cur = Some(tg);
                        }
                    });
                })
                on_edit_list=Callback::new(move |row: Collection| collection_editor.set(Some(Some(row))))
                on_share_list=Callback::new(move |row: Collection| sharing.set(Some(row)))
                on_delete_list=Callback::new(move |target: Collection| {
                    confirm.set(Some(ConfirmState {
                        title: "Delete task list?".into(),
                        destructive: true,
                        text: format!("Delete \u{201c}{}\u{201d}? All events and tasks in this calendar will be permanently removed.", target.name),
                        action: ConfirmAction::DeleteList { id: target.id, revision: target.revision },
                        alternative: None,
                    }));
                })
                on_open_reminders=Callback::new(move |_| inbox.set(true))
            />
        }
        .into_any()
    });

    let details: ChildrenFn = Arc::new(move || {
        view! {
            {move || (!selection_error.get().is_empty()).then(|| view! {
                <div role="alert" class="error">
                    <span>{selection_error.get()}</span>
                    <button type="button" class="text-button" on:click=move |_| pim.refresh()>"Retry refresh"</button>
                </div>
            })}
            {move || selected.get().map(|row| {
                let col = collections.with(|cols| cols.iter().find(|c| c.id == row.collection_id).cloned());
                let row_edit = row.clone();
                let row_comp = row.clone();
                let row_star = row.clone();
                let row_sub = row.clone();
                let row_del = row.clone();
                let row_move = row.clone();
                view! {
                    <TaskInspector
                        row=row
                        collection=col
                        all_items=Signal::derive(move || all_items.get())
                        today=today
                        busy=busy.into()
                        on_close=Callback::new(move |_| close_task())
                        on_edit=Callback::new(move |_| task_editor.set(Some(TaskEditorMode::Edit(row_edit.clone()))))
                        on_complete=Callback::new(move |_| complete_task(row_comp.clone()))
                        on_toggle_star=Callback::new(move |_| toggle_star(row_star.clone()))
                        on_patch=Callback::new(move |(r, next): (TaskItem, TaskData)| patch_task_data(r, next, None))
                        on_subtask_modal=Callback::new(move |_| open_subtask_editor(row_sub.clone()))
                        on_quick_subtask=Callback::new(move |(p, title): (TaskItem, String)| quick_subtask(p, title))
                        on_toggle_child=Callback::new(move |child: TaskItem| complete_task(child))
                        on_delete=Callback::new(move |_| remove_task(row_del.clone()))
                        on_move=Callback::new(move |copy: bool| move_dialog.set(Some(MoveState { rows: vec![row_move.clone()], copy })))
                        on_open=Callback::new(move |id: String| open_task(id))
                    />
                }
            })}
        }
        .into_any()
    });

    let has_details = Signal::from(Memo::new(move |_| selected.with(Option::is_some)));

    view! {
        <WorkspaceShell
            kind="tasks"
            session=session
            on_signed_out=on_signed_out
            sidebar=sidebar
            has_details=has_details
            details=details
            pim=pim
        >
            <div class="workspace-list tasks-main">
                <TasksHeader
                    heading_title=heading_title
                    total_count=total_count
                    overdue_count=overdue_count
                    active_tag=active_tag
                    layout=layout
                    sort=sort
                    filter_chip=filter_chip
                    selected_ids=selected_ids
                    busy=busy
                    on_set_layout=Callback::new(move |next: TaskLayout| {
                        layout.set(next);
                        save_pref_field("tasksLayout", Value::String(next.as_str().into()));
                    })
                    on_set_sort=Callback::new(move |next: String| {
                        sort.set(next.clone());
                        save_pref_field("tasksSort", Value::String(next));
                    })
                    on_open_shortcuts=Callback::new(move |_| shortcuts_open.set(true))
                    on_clear_tag=Callback::new(move |_| active_tag.set(None))
                    on_bulk_complete=Callback::new(move |_| {
                        let rows = selected_rows_vec();
                        if rows.iter().any(|r| r.data.recurring || !r.data.recurrence.is_empty()) {
                            confirm.set(Some(ConfirmState {
                                title: "Complete tasks and entire series?".into(),
                                text: "This completes all selected tasks, including every occurrence of repeating tasks. To finish just one occurrence, cancel and use that task’s checkbox.".into(),
                                destructive: false,
                                action: ConfirmAction::CompleteSeries { rows },
                                alternative: None,
                            }));
                        } else {
                            complete_rows(rows);
                        }
                    })
                    on_bulk_today=Callback::new(move |_| {
                        bulk_mutate(selected_rows_vec(), "Moved to Today:", |d, t| {
                            d.due = t.to_owned();
                            d.all_day = true;
                            d.timezone = "floating".into();
                        });
                    })
                    on_bulk_star=Callback::new(move |_| {
                        bulk_mutate(selected_rows_vec(), "Starred", |d, _| {
                            d.starred = true;
                        });
                    })
                    on_bulk_move=Callback::new(move |_| {
                        let rows = selected_rows_vec();
                        if !rows.is_empty() {
                            move_dialog.set(Some(MoveState { rows, copy: false }));
                        }
                    })
                    on_bulk_delete=Callback::new(move |_| {
                        let rows = selected_rows_vec();
                        if !rows.is_empty() {
                            let n = rows.len();
                            confirm.set(Some(ConfirmState {
                                title: format!("Delete {n} task{}?", if n == 1 { "" } else { "s" }),
                                text: "This permanently removes the selected tasks.".into(),
                                destructive: true,
                                action: ConfirmAction::BulkDelete { rows },
                                alternative: None,
                            }));
                        }
                    })
                    on_clear_selection=Callback::new(move |_| selected_ids.set(HashSet::new()))
                />

                {move || (!error.get().is_empty()).then(|| view! {
                    <div role="alert" class="error tasks-error-banner">
                        <span>{error.get()}</span>
                        <button type="button" class="text-button" on:click=move |_| {
                            error.set(String::new());
                            reload.update(|n| *n += 1);
                            pim.refresh();
                        }>"Reload"</button>
                    </div>
                })}

                {move || match layout.get() {
                    TaskLayout::List => view! {
                        <TasksList
                            collections=Signal::derive(move || collections.get())
                            collection=collection
                            view=view
                            today=today
                            display_rows=display_rows
                            completed_rows=completed_rows
                            selected_id=selected_id
                            selected_ids=selected_ids
                            expanded_subtasks=expanded_subtasks
                            show_completed_inline=show_completed_inline
                            quick_target=quick_target
                            busy=busy
                            loading=loading
                            on_quick_add=Callback::new(move |(t, d, p, l)| quick_add(t, d, p, l))
                            on_open_task=Callback::new(move |id: String| open_task(id))
                            on_complete_task=Callback::new(move |r: TaskItem| complete_task(r))
                            on_toggle_star=Callback::new(move |r: TaskItem| toggle_star(r))
                            on_add_subtask=Callback::new(move |r: TaskItem| open_subtask_editor(r))
                            on_duplicate_task=Callback::new(move |r: TaskItem| duplicate_task(r))
                            on_move_task=Callback::new(move |(r, copy): (TaskItem, bool)| move_dialog.set(Some(MoveState { rows: vec![r], copy })))
                            on_delete_task=Callback::new(move |r: TaskItem| remove_task(r))
                            on_toggle_select=Callback::new(move |id: String| {
                                selected_ids.update(|set| {
                                    if !set.remove(&id) {
                                        set.insert(id);
                                    }
                                });
                            })
                            on_toggle_expand=Callback::new(move |id: String| {
                                expanded_subtasks.update(|set| {
                                    if !set.remove(&id) {
                                        set.insert(id);
                                    }
                                });
                            })
                            on_move_overdue_today=Callback::new(move |_| move_overdue_to_today())
                            on_pick_tag=Callback::new(move |tg: String| active_tag.set(Some(tg)))
                        />
                    }.into_any(),
                    TaskLayout::Board => view! {
                        <TasksBoard
                            collections=Signal::derive(move || collections.get())
                            all_items=Signal::derive(move || all_items.get())
                            hidden_board_lists=hidden_board_lists
                            active_tag=active_tag
                            filter_chip=filter_chip
                            sort=sort
                            today=today
                            selected_id=selected_id
                            show_completed_inline=show_completed_inline
                            busy=busy
                            on_open_task=Callback::new(move |id: String| open_task(id))
                            on_complete_task=Callback::new(move |r: TaskItem| complete_task(r))
                            on_toggle_star=Callback::new(move |r: TaskItem| toggle_star(r))
                            on_quick_add_to_list=Callback::new(move |(col_id, title): (String, String)| {
                                quick_add(title, None, None, Some(col_id));
                            })
                            on_drag_move_to_list=Callback::new(move |(task_id, dest_col): (String, String)| {
                                let Some(row) = all_items.with_untracked(|items| items.iter().find(|i| i.id == task_id).cloned()) else {
                                    return;
                                };
                                if row.collection_id == dest_col || row.role == "read" {
                                    return;
                                }
                                let csrf = session_sv.with_value(|s| s.csrf_token.clone());
                                spawn_local(async move {
                                    begin_write();
                                    match send::<Value>(
                                        &format!("{ITEMS_BASE}/{}/move", encode_uri(&row.id)),
                                        "POST",
                                        Some(json!({ "collectionId": dest_col })),
                                        &csrf,
                                        Some(etag(&row.id, row.revision)),
                                    )
                                    .await
                                    {
                                        Ok(_) => finish_write_and_load(true).await,
                                        Err(cause) => {
                                            error.try_set(write_problem(&row.data.title, &cause));
                                            finish_write_and_load(may_have_changed(&cause)).await;
                                        }
                                    }
                                });
                            })
                            on_new_list=Callback::new(move |_| collection_editor.set(Some(None)))
                        />
                    }.into_any(),
                    TaskLayout::Kanban => view! {
                        <TasksKanban
                            collections=Signal::derive(move || collections.get())
                            items=filtered_items
                            today=today
                            selected_id=selected_id
                            busy=busy
                            on_open_task=Callback::new(move |id: String| open_task(id))
                            on_complete_task=Callback::new(move |r: TaskItem| complete_task(r))
                            on_toggle_star=Callback::new(move |r: TaskItem| toggle_star(r))
                            on_drag_set_status=Callback::new(move |(task_id, new_status): (String, &'static str)| {
                                let Some(row) = all_items.with_untracked(|items| items.iter().find(|i| i.id == task_id).cloned()) else {
                                    return;
                                };
                                if row.data.status == new_status || row.role == "read" {
                                    return;
                                }
                                if new_status == "COMPLETED" && (row.data.recurring || !row.data.recurrence.is_empty()) {
                                    complete_task(row);
                                    return;
                                }
                                let mut next = row.data.clone();
                                next.status = new_status.to_owned();
                                next.progress = match new_status {
                                    "COMPLETED" => 100,
                                    "IN-PROCESS" => if next.progress == 0 || next.progress == 100 { 50 } else { next.progress },
                                    _ => 0,
                                };
                                let msg = format!(
                                    "Moved \u{201c}{}\u{201d} to {}",
                                    row.data.title,
                                    model::task_status_label(new_status)
                                );
                                patch_task_data(row, next, Some(msg));
                            })
                        />
                    }.into_any(),
                }}

                {move || toast.get().map(|t| view! {
                    <div class="tasks-toast" role="status" aria-live="polite">
                        <span>{t.message}</span>
                        {t.snapshot.is_some().then(|| view! {
                            <button type="button" class="text-button" on:click=move |_| run_undo()>"Undo"</button>
                        })}
                        <button type="button" class="icon-button" aria-label="Dismiss notification" on:click=move |_| toast.set(None)>
                            <Icon name="close"/>
                        </button>
                    </div>
                })}
            </div>
        </WorkspaceShell>

        {move || collection_editor.get().map(|old| {
            let title = if old.is_some() { "Edit list" } else { "New task list" };
            let old_for_save = old.clone();
            let initial = old.unwrap_or_else(|| Collection {
                id: String::new(),
                owner_id: String::new(),
                kind: String::new(),
                name: String::new(),
                color: "#73396f".into(),
                revision: 0,
                role: String::new(),
                subscription: None,
            });
            view! {
                <CollectionEditor
                    title=title
                    collection=initial
                    on_close=Callback::new(move |_| collection_editor.set(None))
                    on_save=Callback::new(move |(name, color, done): (String, String, Done)| {
                        let target = old_for_save.clone();
                        let csrf = session_sv.with_value(|s| s.csrf_token.clone());
                        spawn_local(async move {
                            begin_write();
                            let (url, method, if_match) = match &target {
                                Some(t) => (format!("{LISTS_BASE}/{}", encode_uri(&t.id)), "PUT", Some(etag(&t.id, t.revision))),
                                None => (LISTS_BASE.to_owned(), "POST", None),
                            };
                            match send::<Collection>(&url, method, Some(json!({ "name": name, "color": color })), &csrf, if_match).await {
                                Ok(saved) => {
                                    if target.is_none() {
                                        collection.try_set(saved.id);
                                        view.try_set("all".into());
                                        if layout.try_get_untracked() == Some(TaskLayout::Board) {
                                            layout.try_set(TaskLayout::List);
                                        }
                                    }
                                    finish_write_and_load(true).await;
                                    done.try_run(Ok(()));
                                }
                                Err(e) => {
                                    finish_write(may_have_changed(&e));
                                    done.try_run(Err(e.message));
                                }
                            }
                        });
                    })
                />
            }
        })}

        {move || sharing.get().map(|target| {
            let base = format!("{LISTS_BASE}/{}", target.id);
            view! {
                <Sharing
                    collection=target
                    base=base
                    session=session_sv.get_value()
                    on_close=Callback::new(move |_| sharing.set(None))
                    on_changed=Callback::new(move |_| {
                        reload.update(|n| *n += 1);
                        pim.refresh();
                    })
                />
            }
        })}

        {move || confirm.get().map(|state| {
            let label = state.title.trim_end_matches('?').to_owned();
            let primary_action = StoredValue::new(state.action.clone());
            let alt = state.alternative.clone();
            let destructive = state.destructive;
            view! {
                <Dialog title=state.title.clone() on_close=Callback::new(move |_| confirm.set(None))>
                    <p>{state.text.clone()}</p>
                    {move || (!error.get().is_empty()).then(|| view! { <p role="alert" class="error">{error.get()}</p> })}
                    <div class="dialog-actions">
                        <button type="button" class="text-button" on:click=move |_| confirm.set(None)>"Cancel"</button>
                        {alt.clone().map(|(alt_label, alt_action)| view! {
                            <button type="button" class="danger-button" disabled=move || busy.get() on:click=move |_| run_confirm(alt_action.clone())>{alt_label}</button>
                        })}
                        <button type="button" class=if destructive { "danger-button" } else { "primary-button" } disabled=move || busy.get() on:click=move |_| run_confirm(primary_action.get_value())>{label.clone()}</button>
                    </div>
                </Dialog>
            }
        })}

        {move || move_dialog.get().map(|state| {
            let copy = state.copy;
            let single_source_col = if state.rows.len() == 1 {
                Some(state.rows[0].collection_id.clone())
            } else {
                None
            };
            let initial_dest = collections
                .get_untracked()
                .into_iter()
                .find(|c| c.role != "read" && (copy || single_source_col.as_deref() != Some(c.id.as_str())))
                .map(|c| c.id)
                .unwrap_or_default();
            let dest = RwSignal::new(initial_dest);
            let source_col_opts = single_source_col.clone();
            let dest_options = Signal::derive(move || {
                collections
                    .get()
                    .into_iter()
                    .filter(|c| c.role != "read" && (copy || source_col_opts.as_deref() != Some(c.id.as_str())))
                    .map(|c| (c.id, c.name))
                    .collect::<Vec<_>>()
            });
            let rows_submit = StoredValue::new(state.rows);
            let dlg_title = if copy { "Copy item" } else { "Move item" };
            view! {
                <Dialog title=dlg_title on_close=Callback::new(move |_| move_dialog.set(None))>
                    <form on:submit=move |e: web_sys::SubmitEvent| {
                        e.prevent_default();
                        let collection_id = dest.get_untracked();
                        if collection_id.is_empty() {
                            return;
                        }
                        let rows = rows_submit.get_value();
                        let op = if copy { "copy" } else { "move" };
                        let csrf = session_sv.with_value(|s| s.csrf_token.clone());
                        spawn_local(async move {
                            begin_write();
                            let mut failed = None;
                            for r in rows {
                                if !copy && r.collection_id == collection_id {
                                    continue;
                                }
                                if let Err(cause) = send::<Value>(
                                    &format!("{ITEMS_BASE}/{}/{op}", encode_uri(&r.id)),
                                    "POST",
                                    Some(json!({ "collectionId": collection_id })),
                                    &csrf,
                                    Some(etag(&r.id, r.revision)),
                                )
                                .await
                                {
                                    failed = Some(write_problem(&r.data.title, &cause));
                                    break;
                                }
                            }
                            match failed {
                                None => {
                                    move_dialog.try_set(None);
                                    selected_ids.try_set(HashSet::new());
                                    close_task();
                                }
                                Some(msg) => {
                                    error.try_set(msg);
                                }
                            }
                            // Tasks before the failed one have moved.
                            finish_write_and_load(true).await;
                        });
                    }>
                        <label>"Destination"
                            <ReactiveSelect aria_label="Destination" name="collectionId" required=true options=dest_options value=dest/>
                        </label>
                        {move || (!error.get().is_empty()).then(|| view! { <p class="error" role="alert">{error.get()}</p> })}
                        <button class="primary-button" disabled=move || busy.get() || dest.get().is_empty()>"Save"</button>
                    </form>
                </Dialog>
            }
        })}

        {move || inbox.get().then(|| view! {
            <ReminderInbox session=session_sv.get_value() on_close=Callback::new(move |_| {
                inbox.set(false);
                reload.update(|n| *n += 1);
            })/>
        })}

        {move || shortcuts_open.get().then(|| view! {
            <ShortcutsDialog on_close=Callback::new(move |_| shortcuts_open.set(false))/>
        })}

        {move || task_editor.get().map(|mode| {
            view! {
                <TaskEditor
                    zone=zone.get_untracked()
                    mode=mode
                    collections=Signal::derive(move || collections.get())
                    default_collection=collection.get_untracked()
                    session=session_sv.get_value()
                    on_close=Callback::new(move |_| task_editor.set(None))
                    on_save=Callback::new(move |row: TaskItem| {
                        task_editor.set(None);
                        let id = row.id.clone();
                        show_saved(vec![row]);
                        // A live notification may already have loaded the list.
                        follow_revision();
                        open_task(id);
                    })
                />
            }
        })}
    }
}
