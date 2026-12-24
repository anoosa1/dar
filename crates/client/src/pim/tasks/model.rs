//! Tasks data model, smart-view filtering, subtask tree grouping, sorting, date labels,
//! preference helpers, and Markdown export.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use serde::Deserialize;
use serde_json::{Map, Value};
use wasm_bindgen::JsValue;

use crate::api::RequestError;
use crate::date_popover::add_days;
use crate::pim::Collection;
use crate::ui::window;
pub use crate::workspace::task_occurrences::{TaskData, TaskOccurrence};

pub const LISTS_BASE: &str = "/api/v1/tasks/lists";
pub const ITEMS_BASE: &str = "/api/v1/tasks/items";

pub const SECTION_ORDER: [&str; 6] = [
    "Overdue",
    "Today",
    "Tomorrow",
    "Upcoming",
    "No date",
    "Completed",
];

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskChild {
    pub id: String,
    #[serde(default)]
    pub uid: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub status: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskItem {
    pub id: String,
    pub collection_id: String,
    #[serde(default)]
    pub uid: String,
    pub revision: u64,
    #[serde(default)]
    pub modified_at: String,
    pub data: TaskData,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub collection_name: Option<String>,
    #[serde(default)]
    pub overdue: Option<bool>,
    #[serde(default)]
    pub next_occurrence: Option<TaskOccurrence>,
    #[serde(skip)]
    pub editing_occurrence_id: Option<String>,
    #[serde(default)]
    pub parent_id: Option<String>,
    #[serde(default)]
    pub children: Option<Vec<TaskChild>>,
}

impl TaskItem {
    pub fn is_done(&self) -> bool {
        self.data.status == "COMPLETED"
    }

    pub fn is_cancelled(&self) -> bool {
        self.data.status == "CANCELLED"
    }

    pub fn is_starred(&self) -> bool {
        self.data.starred || (1..=4).contains(&self.data.priority)
    }

    pub fn effective_due(&self) -> &str {
        self.next_occurrence
            .as_ref()
            .map(|o| o.data.due.as_str())
            .unwrap_or(self.data.due.as_str())
    }

    pub fn effective_all_day(&self) -> bool {
        self.next_occurrence
            .as_ref()
            .map(|o| o.data.all_day)
            .unwrap_or(self.data.all_day)
    }

    pub fn is_overdue(&self, today: &str) -> bool {
        if self.is_done() || self.is_cancelled() {
            return false;
        }
        if self.overdue == Some(true) {
            return true;
        }
        let due = self.effective_due();
        let day: String = due.chars().take(10).collect();
        !day.is_empty() && day.as_str() < today
    }

    pub fn children_slice(&self) -> &[TaskChild] {
        self.children.as_deref().unwrap_or(&[])
    }
}

#[derive(Deserialize)]
pub struct CollectionList {
    pub items: Vec<Collection>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskListResponse {
    pub items: Vec<TaskItem>,
    #[serde(default)]
    pub next_cursor: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskLayout {
    List,
    Board,
    Kanban,
}

impl TaskLayout {
    pub fn from_str(s: &str) -> Self {
        match s {
            "board" => Self::Board,
            "kanban" => Self::Kanban,
            _ => Self::List,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::List => "list",
            Self::Board => "board",
            Self::Kanban => "kanban",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskFilterChip {
    All,
    Overdue,
    High,
    Subtasks,
    Recurring,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SmartViewVis {
    pub week: String,
    pub inbox: String,
    pub starred: String,
    pub completed: String,
}

impl Default for SmartViewVis {
    fn default() -> Self {
        Self {
            week: "show".into(),
            inbox: "show".into(),
            starred: "show".into(),
            completed: "show".into(),
        }
    }
}

impl SmartViewVis {
    pub fn from_value(v: Option<&Value>) -> Self {
        let mut out = Self::default();
        if let Some(obj) = v.and_then(Value::as_object) {
            if let Some(s) = obj.get("week").and_then(Value::as_str) {
                out.week = s.to_owned();
            }
            if let Some(s) = obj.get("inbox").and_then(Value::as_str) {
                out.inbox = s.to_owned();
            }
            if let Some(s) = obj.get("starred").and_then(Value::as_str) {
                out.starred = s.to_owned();
            }
            if let Some(s) = obj.get("completed").and_then(Value::as_str) {
                out.completed = s.to_owned();
            }
        }
        out
    }

    pub fn visible(&self, key: &str, count: usize, active: bool) -> bool {
        if active {
            return true;
        }
        let mode = match key {
            "week" => self.week.as_str(),
            "inbox" => self.inbox.as_str(),
            "starred" => self.starred.as_str(),
            "completed" => self.completed.as_str(),
            _ => "show",
        };
        match mode {
            "hide" => false,
            "auto" => count > 0,
            _ => true,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct TasksPrefs {
    pub default_view: String,
    pub default_sort: String,
    pub default_layout: TaskLayout,
    pub default_list: String,
    pub show_completed_inline: bool,
    pub expand_subtasks: bool,
    pub show_pace: bool,
    pub confirm_delete: bool,
    pub smart_views: SmartViewVis,
}

impl Default for TasksPrefs {
    fn default() -> Self {
        Self {
            default_view: "today".into(),
            default_sort: "due".into(),
            default_layout: TaskLayout::List,
            default_list: String::new(),
            show_completed_inline: true,
            expand_subtasks: false,
            show_pace: true,
            confirm_delete: true,
            smart_views: SmartViewVis::default(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SidebarCounts {
    pub all: usize,
    pub inbox: usize,
    pub today: usize,
    pub overdue: usize,
    pub week: usize,
    pub upcoming: usize,
    pub starred: usize,
    pub completed: usize,
    pub done_today: usize,
    pub per_list: BTreeMap<String, usize>,
    pub tags: Vec<(String, usize)>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TaskEditorMode {
    New {
        collection_id: Option<String>,
        data: Option<TaskData>,
    },
    Edit(TaskItem),
}

#[derive(Clone)]
pub enum ConfirmAction {
    DeleteTask {
        id: String,
        revision: u64,
        children: Option<&'static str>,
    },
    CompleteWithSubtasks {
        id: String,
        revision: u64,
    },
    DeleteList {
        id: String,
        revision: u64,
    },
    BulkDelete {
        rows: Vec<TaskItem>,
    },
    CompleteSeries {
        rows: Vec<TaskItem>,
    },
}

#[derive(Clone)]
pub struct ConfirmState {
    pub title: String,
    pub text: String,
    pub destructive: bool,
    pub action: ConfirmAction,
    pub alternative: Option<(String, ConfirmAction)>,
}

#[derive(Clone)]
pub struct MoveState {
    pub rows: Vec<TaskItem>,
    pub copy: bool,
}

/// How to take back one saved change: the fields it changed with their earlier values, written
/// only over the revision the change produced, so nothing saved after it is lost.
#[derive(Clone, Debug, PartialEq)]
pub struct UndoChange {
    pub id: String,
    pub title: String,
    pub revision: u64,
    pub fields: Map<String, Value>,
}

impl UndoChange {
    /// `None` when the write changed nothing.
    pub fn new(before: &TaskItem, after: &TaskItem) -> Option<Self> {
        const SCHEDULE: [&str; 4] = ["start", "due", "timezone", "allDay"];
        // The server derives these from the others.
        const DERIVED: [&str; 3] = ["kind", "completedAt", "recurring"];
        let old = fields(&before.data);
        let new = fields(&after.data);
        let differs = |key: &str| old.get(key) != new.get(key);
        // Dates are only valid together with their timezone and date-only flag.
        let schedule = SCHEDULE.iter().any(|key| differs(key));
        let fields: Map<String, Value> = old
            .iter()
            .filter(|(key, _)| {
                let key = key.as_str();
                !DERIVED.contains(&key) && (differs(key) || (schedule && SCHEDULE.contains(&key)))
            })
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        (!fields.is_empty()).then(|| Self {
            id: after.id.clone(),
            title: after.data.title.clone(),
            revision: after.revision,
            fields,
        })
    }
}

fn fields(data: &TaskData) -> Map<String, Value> {
    match serde_json::to_value(data) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum UndoSnapshot {
    Restore {
        changes: Vec<UndoChange>,
    },
    RecreateTask {
        collection_id: String,
        data: TaskData,
    },
}

impl UndoSnapshot {
    /// `None` when there is nothing to take back.
    pub fn restore(changes: impl IntoIterator<Item = UndoChange>) -> Option<Self> {
        let changes: Vec<_> = changes.into_iter().collect();
        (!changes.is_empty()).then_some(Self::Restore { changes })
    }
}

/// Someone changed or removed the task since it was loaded.
pub fn is_conflict(cause: &RequestError) -> bool {
    matches!(cause.status, 404 | 410 | 412)
        || matches!(cause.message.as_str(), "conflict" | "revisionConflict")
}

/// Whether the saved tasks may differ from the loaded ones after this failure: they changed
/// elsewhere, or the answer to the write was lost.
pub fn may_have_changed(cause: &RequestError) -> bool {
    is_conflict(cause) || matches!(cause.status, 0 | 409) || cause.status >= 500
}

pub fn write_problem(title: &str, cause: &RequestError) -> String {
    if is_conflict(cause) {
        format!(
            "\u{201c}{title}\u{201d} was changed or removed elsewhere, so nothing was overwritten. Check it and try again."
        )
    } else {
        format!(
            "\u{201c}{title}\u{201d} could not be changed: {}",
            cause.message
        )
    }
}

/// The first problems of a bulk action and how many more there are.
pub fn list_problems(problems: &[String]) -> String {
    let mut out = problems
        .iter()
        .take(3)
        .cloned()
        .collect::<Vec<_>>()
        .join(" ");
    if problems.len() > 3 {
        out.push_str(&format!(
            " {} more could not be changed.",
            problems.len() - 3
        ));
    }
    out
}

/// Which tasks Undo left alone because they changed after the action.
pub fn undo_conflicts(titles: &[String], total: usize) -> String {
    let names = titles
        .iter()
        .take(3)
        .map(|t| format!("\u{201c}{t}\u{201d}"))
        .collect::<Vec<_>>()
        .join(", ");
    if total == 1 {
        return format!("{names} was changed or removed after that action, so it was not undone.");
    }
    let more = if titles.len() > 3 {
        format!(" and {} more", titles.len() - 3)
    } else {
        String::new()
    };
    format!(
        "{} of {total} tasks were changed or removed after that action, so they were not undone: {names}{more}.",
        titles.len()
    )
}

/// `saved` as the server returned it from a write, with what only the list and item requests
/// add (role, children, next occurrence) kept from the loaded task.
pub fn merge_saved(old: &TaskItem, saved: TaskItem) -> TaskItem {
    let closed = saved.is_done() || saved.is_cancelled();
    let same_day = (old.data.due.as_str(), old.data.all_day, &old.data.timezone)
        == (
            saved.data.due.as_str(),
            saved.data.all_day,
            &saved.data.timezone,
        );
    TaskItem {
        role: old.role.clone(),
        collection_name: old.collection_name.clone(),
        overdue: old.overdue.and_then(|overdue| {
            if closed {
                Some(false)
            } else if same_day && !old.is_done() && !old.is_cancelled() {
                Some(overdue)
            } else {
                None
            }
        }),
        next_occurrence: old.next_occurrence.clone().filter(|_| saved.data.recurring),
        editing_occurrence_id: None,
        parent_id: old.parent_id.clone(),
        children: old.children.clone(),
        ..saved
    }
}

/// Puts the tasks that writes returned into the loaded ones, so the page shows them before the
/// list is read again.
pub fn apply_saved(items: &mut Vec<TaskItem>, saved: Vec<TaskItem>, collections: &[Collection]) {
    for row in saved {
        let at = items.iter().position(|i| i.id == row.id);
        if at.is_some_and(|at| items[at].revision > row.revision) {
            continue;
        }
        let parent = (!row.data.parent_uid.is_empty())
            .then(|| {
                items.iter().position(|i| {
                    i.collection_id == row.collection_id && i.uid == row.data.parent_uid
                })
            })
            .flatten();
        for (i, item) in items.iter_mut().enumerate() {
            if Some(i) == parent {
                let summary = TaskChild {
                    id: row.id.clone(),
                    uid: row.uid.clone(),
                    title: row.data.title.clone(),
                    status: row.data.status.clone(),
                };
                let children = item.children.get_or_insert_default();
                match children.iter_mut().find(|c| c.id == row.id) {
                    Some(child) => *child = summary,
                    None => children.push(summary),
                }
            } else if let Some(children) = &mut item.children {
                children.retain(|c| c.id != row.id);
            }
        }
        let parent_id = parent.map(|p| items[p].id.clone());
        match at {
            Some(at) => {
                items[at] = TaskItem {
                    parent_id,
                    ..merge_saved(&items[at], row)
                }
            }
            None => {
                let list = collections.iter().find(|c| c.id == row.collection_id);
                items.push(TaskItem {
                    role: list.map(|c| c.role.clone()).unwrap_or_default(),
                    collection_name: list.map(|c| c.name.clone()),
                    parent_id,
                    ..row
                });
            }
        }
    }
}

/// Removes a deleted task from the loaded ones.
pub fn remove_saved(items: &mut Vec<TaskItem>, id: &str) {
    items.retain(|i| i.id != id);
    for item in items {
        if let Some(children) = &mut item.children {
            children.retain(|c| c.id != id);
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct UndoToast {
    pub message: String,
    pub snapshot: Option<UndoSnapshot>,
}

pub fn normalize_view(v: &str) -> String {
    match v {
        "important" => "starred".into(),
        "all" | "inbox" | "today" | "week" | "upcoming" | "starred" | "completed" => v.to_owned(),
        _ => "today".into(),
    }
}

pub fn view_label(view: &str) -> &'static str {
    match view {
        "all" => "All tasks",
        "inbox" => "Inbox",
        "today" => "Today",
        "week" => "Next 7 days",
        "upcoming" => "Upcoming",
        "starred" | "important" => "Starred",
        "completed" => "Completed",
        _ => "Tasks",
    }
}

pub fn sort_label(sort: &str) -> &'static str {
    match sort {
        "modified" => "Edited",
        "title" => "Title",
        "due" => "Due date",
        "priority" => "Priority",
        "manual" => "My order",
        "start" => "Start date",
        _ => "Sort",
    }
}

pub fn task_status_label(status: &str) -> &'static str {
    match status {
        "NEEDS-ACTION" => "To do",
        "IN-PROCESS" => "In progress",
        "COMPLETED" => "Completed",
        "CANCELLED" => "Cancelled",
        _ => "To do",
    }
}

pub fn task_priority_label(priority: i32) -> &'static str {
    if priority == 0 {
        "None"
    } else if priority < 5 {
        "High"
    } else if priority == 5 {
        "Normal"
    } else {
        "Low"
    }
}

pub fn priority_class(priority: i32) -> &'static str {
    if (1..=4).contains(&priority) {
        "high"
    } else if priority == 5 {
        "medium"
    } else if priority >= 6 {
        "low"
    } else {
        "none"
    }
}

pub fn date_slice(value: &str, all_day: bool) -> String {
    value.chars().take(if all_day { 10 } else { 16 }).collect()
}

pub fn encode_uri(value: &str) -> String {
    js_sys::encode_uri_component(value)
        .as_string()
        .unwrap_or_else(|| value.to_owned())
}

pub fn today_in_zone(zone: &str) -> String {
    let locales = js_sys::Array::of1(&JsValue::from_str("en-CA"));
    let opts = js_sys::Object::new();
    for (k, v) in [
        ("timeZone", zone),
        ("year", "numeric"),
        ("month", "2-digit"),
        ("day", "2-digit"),
    ] {
        let _ = js_sys::Reflect::set(&opts, &JsValue::from_str(k), &JsValue::from_str(v));
    }
    let fmt = js_sys::Intl::DateTimeFormat::new(&locales, &opts);
    let now = js_sys::Date::new_0();
    fmt.format()
        .call1(&JsValue::NULL, &now)
        .ok()
        .and_then(|v| v.as_string())
        .filter(|s| s.len() >= 10)
        .unwrap_or_else(|| {
            now.to_iso_string()
                .as_string()
                .unwrap_or_else(|| "2026-01-01".into())
                .chars()
                .take(10)
                .collect()
        })
}

pub fn section_rank(section: &str) -> usize {
    SECTION_ORDER
        .iter()
        .position(|s| *s == section)
        .unwrap_or(SECTION_ORDER.len())
}

pub fn task_section(row: &TaskItem, today: &str) -> &'static str {
    if row.is_done() || row.is_cancelled() {
        return "Completed";
    }
    if row.is_overdue(today) {
        return "Overdue";
    }
    let due: String = row.effective_due().chars().take(10).collect();
    if due.is_empty() {
        return "No date";
    }
    if due.as_str() < today {
        return "Overdue";
    }
    if due == today {
        return "Today";
    }
    let tomorrow = add_days(today, 1);
    if due == tomorrow {
        "Tomorrow"
    } else {
        "Upcoming"
    }
}

pub fn due_label(value: &str, all_day: bool, today: &str) -> String {
    if value.is_empty() {
        return String::new();
    }
    let date: String = value.chars().take(10).collect();
    let tomorrow = add_days(today, 1);
    let yesterday = add_days(today, -1);
    let time: String = if !all_day && value.chars().count() >= 16 {
        value.chars().skip(11).take(5).collect()
    } else {
        String::new()
    };
    let day = if date == today {
        "Today".to_owned()
    } else if date == tomorrow {
        "Tomorrow".to_owned()
    } else if date == yesterday {
        "Yesterday".to_owned()
    } else {
        let date_ms = js_sys::Date::parse(&date);
        let today_ms = js_sys::Date::parse(today);
        let near = !date_ms.is_nan()
            && !today_ms.is_nan()
            && (date_ms - today_ms).abs() < 6.0 * 86_400_000.0;
        let noon_ms = js_sys::Date::parse(&format!("{date}T12:00:00Z"));
        if noon_ms.is_nan() {
            date
        } else if near {
            crate::dates::local_date(
                noon_ms,
                &[
                    ("weekday", "short"),
                    ("month", "short"),
                    ("day", "numeric"),
                    ("timeZone", "UTC"),
                ],
            )
        } else {
            crate::dates::local_date(
                noon_ms,
                &[("month", "short"), ("day", "numeric"), ("timeZone", "UTC")],
            )
        }
    };
    if time.is_empty() {
        day
    } else {
        format!("{day}, {time}")
    }
}

pub fn set_url_item(id: Option<&str>) {
    let Ok(url) = web_sys::Url::new(&window().location().href().unwrap_or_default()) else {
        return;
    };
    let sp = url.search_params();
    match id {
        Some(id) => sp.set("item", id),
        None => sp.delete("item"),
    }
    let search = sp.to_string().as_string().unwrap_or_default();
    let next = if search.is_empty() {
        url.pathname()
    } else {
        format!("{}?{search}", url.pathname())
    };
    if let Ok(history) = window().history() {
        let _ = history.replace_state_with_url(&JsValue::NULL, "", Some(&next));
    }
}

/// Computes live counts across all loaded tasks for sidebar badges, tags, and Today's pace.
pub fn compute_counts(all_items: &[TaskItem], today: &str) -> SidebarCounts {
    let week_end = add_days(today, 7);
    let mut c = SidebarCounts::default();
    let mut tag_map: BTreeMap<String, usize> = BTreeMap::new();

    for item in all_items {
        let done = item.is_done();
        let cancelled = item.is_cancelled();
        let due_day: String = item.effective_due().chars().take(10).collect();
        let has_due = !due_day.is_empty();

        if done {
            c.completed += 1;
            if item.data.completed_at.starts_with(today) || due_day == today {
                c.done_today += 1;
            }
            continue;
        }
        if cancelled {
            continue;
        }
        c.all += 1;
        *c.per_list.entry(item.collection_id.clone()).or_insert(0) += 1;

        if item.is_overdue(today) {
            c.overdue += 1;
        }
        if has_due && due_day.as_str() <= today {
            c.today += 1;
        }
        if has_due && due_day.as_str() <= week_end.as_str() {
            c.week += 1;
        }
        if has_due && due_day.as_str() > today {
            c.upcoming += 1;
        }
        if !has_due && item.data.parent_uid.is_empty() {
            c.inbox += 1;
        }
        if item.is_starred() {
            c.starred += 1;
        }
        for tag in &item.data.categories {
            let trimmed = tag.trim();
            if !trimmed.is_empty() {
                *tag_map.entry(trimmed.to_owned()).or_insert(0) += 1;
            }
        }
    }
    let mut tags: Vec<(String, usize)> = tag_map.into_iter().collect();
    tags.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    c.tags = tags;
    c
}

/// Filters `all_items` by active scope (collection or smart view), optional tag, and filter chip.
pub fn filter_tasks(
    all_items: &[TaskItem],
    view: &str,
    collection: &str,
    tag_filter: Option<&str>,
    chip: TaskFilterChip,
    today: &str,
) -> Vec<TaskItem> {
    let week_end = add_days(today, 7);
    all_items
        .iter()
        .filter(|item| {
            if !collection.is_empty() {
                if item.collection_id != collection {
                    return false;
                }
            } else {
                let done = item.is_done();
                let cancelled = item.is_cancelled();
                let due_day: String = item.effective_due().chars().take(10).collect();
                let has_due = !due_day.is_empty();
                let keep = match view {
                    "completed" => done,
                    "all" => true,
                    other => {
                        !done
                            && !cancelled
                            && match other {
                                "today" => has_due && due_day.as_str() <= today,
                                "week" => has_due && due_day.as_str() <= week_end.as_str(),
                                "upcoming" => has_due && due_day.as_str() > today,
                                "starred" | "important" => item.is_starred(),
                                "inbox" => !has_due && item.data.parent_uid.is_empty(),
                                _ => true,
                            }
                    }
                };
                if !keep {
                    return false;
                }
            }
            if let Some(tg) = tag_filter
                && !item.data.categories.iter().any(|c| c == tg)
            {
                return false;
            }
            match chip {
                TaskFilterChip::All => true,
                TaskFilterChip::Overdue => item.is_overdue(today),
                TaskFilterChip::High => (1..=4).contains(&item.data.priority),
                TaskFilterChip::Subtasks => !item.children_slice().is_empty(),
                TaskFilterChip::Recurring => {
                    !item.data.recurrence.is_empty() || item.data.recurring
                }
            }
        })
        .cloned()
        .collect()
}

/// Sorts tasks in-place according to the active sort key.
pub fn sort_tasks(list: &mut [TaskItem], sort: &str, today: &str) {
    match sort {
        "title" => list.sort_by(|a, b| {
            a.data
                .title
                .to_lowercase()
                .cmp(&b.data.title.to_lowercase())
                .then_with(|| a.id.cmp(&b.id))
        }),
        "priority" => list.sort_by(|a, b| {
            let star_a = if a.is_starred() { 0 } else { 1 };
            let star_b = if b.is_starred() { 0 } else { 1 };
            let pri_a = if (1..=9).contains(&a.data.priority) {
                a.data.priority
            } else {
                99
            };
            let pri_b = if (1..=9).contains(&b.data.priority) {
                b.data.priority
            } else {
                99
            };
            star_a
                .cmp(&star_b)
                .then_with(|| pri_a.cmp(&pri_b))
                .then_with(|| {
                    section_rank(task_section(a, today)).cmp(&section_rank(task_section(b, today)))
                })
                .then_with(|| a.effective_due().cmp(b.effective_due()))
        }),
        "start" => list.sort_by(|a, b| {
            let sa = if a.data.start.is_empty() {
                "9999"
            } else {
                a.data.start.as_str()
            };
            let sb = if b.data.start.is_empty() {
                "9999"
            } else {
                b.data.start.as_str()
            };
            sa.cmp(sb).then_with(|| b.modified_at.cmp(&a.modified_at))
        }),
        "manual" => list.sort_by(|a, b| {
            a.data
                .sort_order
                .cmp(&b.data.sort_order)
                .then_with(|| b.modified_at.cmp(&a.modified_at))
        }),
        "modified" => list.sort_by(|a, b| b.modified_at.cmp(&a.modified_at)),
        _ => list.sort_by(|a, b| {
            section_rank(task_section(a, today))
                .cmp(&section_rank(task_section(b, today)))
                .then_with(|| {
                    let da = a.effective_due();
                    let db = b.effective_due();
                    let ka = if da.is_empty() { "9999" } else { da };
                    let kb = if db.is_empty() { "9999" } else { db };
                    ka.cmp(kb)
                })
                .then_with(|| b.modified_at.cmp(&a.modified_at))
        }),
    }
}

/// A display row for the List view, pairing a task with its optional section header,
/// nested subtasks (when the parent is visible in this view), and parent title (when orphaned).
#[derive(Clone, Debug, PartialEq)]
pub struct DisplayTaskRow {
    pub item: TaskItem,
    pub section: Option<&'static str>,
    pub section_count: usize,
    pub subtasks: Vec<TaskItem>,
    pub parent_title: Option<String>,
}

/// Builds top-level rows with nested subtasks attached underneath their parent when both live
/// in the same view; subtasks whose parent is NOT in the filtered view stay visible with a
/// subtle parent-title breadcrumb so nothing is ever lost.
pub fn build_display_rows(
    filtered: Vec<TaskItem>,
    all_items: &[TaskItem],
    sort: &str,
    today: &str,
    separate_completed: bool,
) -> (Vec<DisplayTaskRow>, Vec<TaskItem>) {
    let mut open: Vec<TaskItem> = Vec::new();
    let mut completed: Vec<TaskItem> = Vec::new();

    for item in filtered {
        if separate_completed && (item.is_done() || item.is_cancelled()) {
            completed.push(item);
        } else {
            open.push(item);
        }
    }

    // Index all tasks by (collection_id, uid) so subtasks can be nested under visible parents.
    let mut all_by_uid: HashMap<(&str, &str), &TaskItem> = HashMap::new();
    let mut kids_by_parent: HashMap<(String, String), Vec<TaskItem>> = HashMap::new();
    let visible_open_uids: HashSet<(String, String)> = open
        .iter()
        .filter(|t| !t.uid.is_empty())
        .map(|t| (t.collection_id.clone(), t.uid.clone()))
        .collect();
    for item in all_items {
        if !item.uid.is_empty() {
            all_by_uid.insert((item.collection_id.as_str(), item.uid.as_str()), item);
        }
        if !item.data.parent_uid.is_empty() {
            let parent = (item.collection_id.clone(), item.data.parent_uid.clone());
            if visible_open_uids.contains(&parent) {
                kids_by_parent.entry(parent).or_default().push(item.clone());
            }
        }
    }

    for children in kids_by_parent.values_mut() {
        children.sort_by(|a, b| {
            a.is_done()
                .cmp(&b.is_done())
                .then_with(|| a.data.sort_order.cmp(&b.data.sort_order))
                .then_with(|| a.data.title.cmp(&b.data.title))
        });
    }

    // Hide subtasks from top-level open list ONLY when their parent is already visible in `open`.
    let mut top_open: Vec<TaskItem> = open
        .into_iter()
        .filter(|t| {
            t.data.parent_uid.is_empty()
                || !visible_open_uids
                    .contains(&(t.collection_id.clone(), t.data.parent_uid.clone()))
        })
        .collect();

    sort_tasks(&mut top_open, sort, today);
    sort_tasks(&mut completed, "modified", today);

    // Count tasks per section when sorted by due date.
    let mut section_counts: HashMap<&'static str, usize> = HashMap::new();
    if sort == "due" {
        for row in &top_open {
            *section_counts.entry(task_section(row, today)).or_insert(0) += 1;
        }
    }

    let mut prev_section: Option<&'static str> = None;
    let display: Vec<DisplayTaskRow> = top_open
        .into_iter()
        .map(|item| {
            let section = if sort == "due" {
                let sec = task_section(&item, today);
                let show = prev_section != Some(sec);
                prev_section = Some(sec);
                show.then_some(sec)
            } else {
                None
            };
            let sec_cnt = section
                .and_then(|s| section_counts.get(s).copied())
                .unwrap_or(0);
            // A visible child also hides its own children from the top level. Include
            // them in the same expandable group, in order, without recursing.
            let mut pending = kids_by_parent
                .remove(&(item.collection_id.clone(), item.uid.clone()))
                .unwrap_or_default();
            pending.reverse();
            let mut subtasks = Vec::new();
            while let Some(child) = pending.pop() {
                if let Some(children) =
                    kids_by_parent.remove(&(child.collection_id.clone(), child.uid.clone()))
                {
                    pending.extend(children.into_iter().rev());
                }
                subtasks.push(child);
            }
            let parent_title = if !item.data.parent_uid.is_empty() {
                all_by_uid
                    .get(&(item.collection_id.as_str(), item.data.parent_uid.as_str()))
                    .map(|p| p.data.title.clone())
                    .filter(|t| !t.is_empty())
            } else {
                None
            };
            DisplayTaskRow {
                item,
                section,
                section_count: sec_cnt,
                subtasks,
                parent_title,
            }
        })
        .collect();

    // Filter out completed subtasks whose parent is also in `completed`? Keep completed flat so
    // every completed item is easy to reopen.
    (display, completed)
}

/// A list as a Markdown checklist (compatible with Dar Notes): every task once, subtasks
/// indented below their parent at any depth.
pub fn export_markdown(list_name: &str, items: &[TaskItem]) -> String {
    let mut out = format!("# {}\n\n", one_line(list_name));
    let uids: HashSet<&str> = items.iter().map(|i| i.uid.as_str()).collect();
    let mut kids: HashMap<&str, Vec<usize>> = HashMap::new();
    let mut roots: Vec<usize> = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let parent = item.data.parent_uid.as_str();
        if !parent.is_empty() && uids.contains(parent) {
            kids.entry(parent).or_default().push(i);
        } else {
            roots.push(i);
        }
    }
    let mut written = vec![false; items.len()];
    // Tasks that no root leads to (parents in a cycle) follow as roots of their own.
    for root in roots.into_iter().chain(0..items.len()) {
        let mut stack = vec![(root, 0)];
        while let Some((i, depth)) = stack.pop() {
            if std::mem::replace(&mut written[i], true) {
                continue;
            }
            write_checklist_line(&mut out, depth, &items[i]);
            if let Some(children) = kids.get(items[i].uid.as_str()) {
                stack.extend(children.iter().rev().map(|&child| (child, depth + 1)));
            }
        }
    }
    out
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn write_checklist_line(out: &mut String, depth: usize, task: &TaskItem) {
    let mark = if task.is_done() { "x" } else { " " };
    let title = one_line(&task.data.title);
    let title = if title.is_empty() {
        "Untitled task"
    } else {
        &title
    };
    out.push_str(&format!("{}- [{mark}] {title}", "  ".repeat(depth)));
    if !task.data.due.is_empty() {
        out.push_str(&format!(" (due {})", date_slice(&task.data.due, true)));
    }
    for tag in &task.data.categories {
        out.push_str(&format!(" #{tag}"));
    }
    out.push('\n');
}

pub fn visible_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
        Some(trimmed.to_owned())
    } else {
        None
    }
}

pub fn collect_unique_tags(items: &[TaskItem]) -> Vec<String> {
    let mut set = BTreeSet::new();
    for item in items {
        for tag in &item.data.categories {
            let t = tag.trim();
            if !t.is_empty() {
                set.insert(t.to_owned());
            }
        }
    }
    set.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn task(id: &str, parent: &str, data: Value) -> TaskItem {
        let mut data = data;
        data["title"] = data.get("title").cloned().unwrap_or(json!(id));
        data["parentUid"] = json!(parent);
        serde_json::from_value(json!({
            "id": id, "uid": id, "collectionId": "list", "revision": 1, "role": "owner",
            "collectionName": "List", "overdue": false, "data": data,
        }))
        .unwrap()
    }

    fn saved(before: &TaskItem, change: impl FnOnce(&mut TaskData)) -> TaskItem {
        let mut after = before.clone();
        change(&mut after.data);
        after.revision += 1;
        (after.role, after.collection_name, after.overdue) = (String::new(), None, None);
        after
    }

    #[test]
    fn undo_restores_only_what_the_action_changed() {
        let before = task("a", "", json!({ "status": "IN-PROCESS", "progress": 40 }));
        let after = saved(&before, |d| {
            d.status = "COMPLETED".into();
            d.progress = 100;
            d.completed_at = "2026-01-01T00:00:00Z".into();
        });
        let undo = UndoChange::new(&before, &after).unwrap();
        assert_eq!(undo.revision, 2);
        assert_eq!(
            Value::Object(undo.fields),
            json!({ "status": "IN-PROCESS", "progress": 40 })
        );
        assert_eq!(UndoChange::new(&before, &saved(&before, |_| {})), None);
    }

    #[test]
    fn undo_restores_dates_together_and_removed_reminders_as_null() {
        let before = task(
            "a",
            "",
            json!({ "due": "2026-01-01T10:00:00", "timezone": "Asia/Riyadh" }),
        );
        let after = saved(&before, |d| {
            d.due = "2026-02-01".into();
            d.all_day = true;
            d.timezone = "floating".into();
            d.reminder_minutes = Some(5);
        });
        assert_eq!(
            Value::Object(UndoChange::new(&before, &after).unwrap().fields),
            json!({
                "start": "", "due": "2026-01-01T10:00:00", "timezone": "Asia/Riyadh",
                "allDay": false, "reminderMinutes": null,
            })
        );
    }

    #[test]
    fn conflicts_are_named() {
        let error = |status, message: &str| RequestError {
            status,
            message: message.into(),
        };
        assert!(is_conflict(&error(412, "revisionConflict")));
        assert!(is_conflict(&error(409, "conflict")));
        assert!(!is_conflict(&error(
            409,
            "Choose whether to detach or delete subtasks."
        )));
        assert!(may_have_changed(&error(
            0,
            "The connection was interrupted."
        )));
        assert!(!may_have_changed(&error(400, "Invalid task.")));
        let titles: Vec<String> = ["a", "b", "c", "d"].map(str::to_owned).to_vec();
        assert!(undo_conflicts(&titles[..1], 1).starts_with("\u{201c}a\u{201d} was changed"));
        let many = undo_conflicts(&titles, 9);
        assert!(many.starts_with("4 of 9 tasks"), "{many}");
        assert!(many.ends_with("and 1 more."), "{many}");
    }

    #[test]
    fn saved_tasks_update_the_loaded_ones() {
        let mut items = vec![task("a", "", json!({})), task("b", "a", json!({}))];
        items[0].children = Some(vec![TaskChild {
            id: "b".into(),
            uid: "b".into(),
            title: "b".into(),
            status: "NEEDS-ACTION".into(),
        }]);
        let done = saved(&items[1], |d| d.status = "COMPLETED".into());
        let mut added = task("c", "b", json!({}));
        added.role = String::new();
        let list: Collection = serde_json::from_value(json!({
            "id": "list", "ownerId": "o", "kind": "calendar", "name": "List", "color": "#fff",
            "revision": 1, "role": "write",
        }))
        .unwrap();
        apply_saved(&mut items, vec![done, added], &[list]);
        assert_eq!(items[0].children_slice()[0].status, "COMPLETED");
        assert_eq!((items[1].revision, items[1].role.as_str()), (2, "owner"));
        assert_eq!(items[1].parent_id.as_deref(), Some("a"));
        assert_eq!(items[1].children_slice()[0].id, "c");
        assert_eq!(items[2].role, "write");
        assert_eq!(items[2].parent_id.as_deref(), Some("b"));

        // An older answer never replaces a newer task.
        let mut old = items[1].clone();
        (old.revision, old.data.title) = (1, "old".into());
        apply_saved(&mut items, vec![old], &[]);
        assert_eq!(items[1].data.title, "b");

        remove_saved(&mut items, "c");
        assert_eq!(items.len(), 2);
        assert!(items[1].children_slice().is_empty());
    }

    #[test]
    fn overdue_is_kept_only_while_it_holds() {
        let mut old = task("a", "", json!({ "due": "2026-01-01", "allDay": true }));
        old.overdue = Some(true);
        let star = saved(&old, |d| d.starred = true);
        assert_eq!(merge_saved(&old, star).overdue, Some(true));
        let done = saved(&old, |d| d.status = "COMPLETED".into());
        assert_eq!(merge_saved(&old, done).overdue, Some(false));
        let later = saved(&old, |d| d.due = "2026-03-01".into());
        assert!(!merge_saved(&old, later).is_overdue("2026-02-01"));
    }

    #[test]
    fn visible_subtasks_do_not_hide_their_children() {
        let items = vec![
            task("third", "second", json!({})),
            task("second", "first", json!({})),
            task("first", "", json!({})),
        ];
        let (rows, _) = build_display_rows(items.clone(), &items, "title", "", true);
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0]
                .subtasks
                .iter()
                .map(|t| t.uid.as_str())
                .collect::<Vec<_>>(),
            ["second", "third"]
        );
        let (rows, _) = build_display_rows(
            vec![items[0].clone(), items[2].clone()],
            &items,
            "title",
            "",
            true,
        );
        assert_eq!(rows.len(), 2);
        assert_eq!(rows.iter().flat_map(|r| &r.subtasks).count(), 1);
    }

    #[test]
    fn markdown_holds_every_task_at_every_depth() {
        let mut items: Vec<TaskItem> = (0..1205)
            .map(|i| task(&format!("top {i}"), "", json!({})))
            .collect();
        // Children come before their parents here, as the server's order allows.
        items.insert(
            0,
            task("grandchild", "child", json!({ "status": "COMPLETED" })),
        );
        items.insert(
            1,
            task("great", "grandchild", json!({ "title": "two\nlines" })),
        );
        items.insert(
            2,
            task(
                "child",
                "top 0",
                json!({ "due": "2026-01-02T10:00:00", "categories": ["x"] }),
            ),
        );
        let md = export_markdown("Work", &items);
        assert!(md.starts_with(
            "# Work\n\n- [ ] top 0\n  - [ ] child (due 2026-01-02) #x\n    - [x] grandchild\n      - [ ] two lines\n- [ ] top 1\n"
        ));
        assert_eq!(md.matches("- [").count(), items.len());
    }

    #[test]
    fn markdown_keeps_tasks_whose_parents_form_a_cycle() {
        let items = vec![
            task("a", "b", json!({})),
            task("b", "a", json!({})),
            task("orphan", "gone", json!({})),
        ];
        assert_eq!(
            export_markdown("L", &items),
            "# L\n\n- [ ] orphan\n- [ ] a\n  - [ ] b\n"
        );
    }
}
