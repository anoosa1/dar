//! Loading tasks: when the list has to be read again, and reading every page of it.

use std::collections::HashMap;

use super::model::{ITEMS_BASE, LISTS_BASE, TaskItem, TaskListResponse, encode_uri};
use crate::api;
use crate::pim::Collection;
use crate::workspace::search_params;

/// Decides when the task list is loaded, so a change is read once however many times it is
/// reported (the response of the write, then the live notification).
///
/// One load runs at a time. Changes reported while it runs are read by one more load after it,
/// and changes reported during a write wait for the write. A write discards the running load,
/// which may hold tasks from before it.
#[derive(Debug, Default)]
pub struct ListSync {
    generation: u32,
    loading: bool,
    writes: u32,
    stale: bool,
    /// The account's change revision that the last load is known to include.
    revision: f64,
}

impl ListSync {
    /// Something changed. True when a load has to start now.
    pub fn changed(&mut self) -> bool {
        self.stale = true;
        !self.loading && self.writes == 0
    }

    /// The list has to be read again whatever is running (another timezone, Reload).
    pub fn restart(&mut self) -> bool {
        self.stale = true;
        self.writes == 0
    }

    /// A response carried this change revision. True when a load has to start now.
    pub fn seen(&mut self, revision: f64) -> bool {
        // A running load compares the revision when it ends.
        !self.loading && revision > self.revision && self.changed()
    }

    pub fn begin_write(&mut self) {
        self.writes += 1;
        if self.loading {
            self.generation += 1;
            self.loading = false;
            self.stale = true;
        }
    }

    /// True when a load has to start now.
    pub fn end_write(&mut self, changed: bool) -> bool {
        self.writes = self.writes.saturating_sub(1);
        self.stale |= changed;
        self.stale && self.writes == 0
    }

    /// Starts a load, replacing a running one.
    pub fn start(&mut self) -> u32 {
        self.generation += 1;
        self.loading = true;
        self.generation
    }

    pub fn is_current(&self, generation: u32) -> bool {
        self.loading && self.generation == generation
    }

    /// Call right before the first page is requested: it includes everything known by now.
    pub fn begin_pages(&mut self, generation: u32, revision: f64) -> bool {
        if !self.is_current(generation) {
            return false;
        }
        self.stale = false;
        self.revision = revision;
        true
    }

    /// The load is complete. True when something changed meanwhile and it has to run again.
    pub fn finish(&mut self, generation: u32, revision: f64) -> bool {
        if !self.is_current(generation) {
            return false;
        }
        self.stale |= revision > self.revision;
        self.loading = self.stale;
        self.stale
    }

    /// The load failed; the next change or Reload tries again.
    pub fn fail(&mut self, generation: u32) {
        if self.is_current(generation) {
            self.loading = false;
            self.stale = true;
        }
    }
}

/// Collects pages; a task that moved between two pages meanwhile is kept once.
#[derive(Default)]
struct Pages {
    items: Vec<TaskItem>,
    index: HashMap<String, usize>,
    cursor: String,
}

impl Pages {
    /// Adds a page. `Ok(true)` when it was the last one; a page that leads nowhere is an error,
    /// never the end of the list.
    fn add(&mut self, page: TaskListResponse) -> Result<bool, String> {
        for item in page.items {
            match self.index.get(&item.id) {
                Some(&at) => self.items[at] = item,
                None => {
                    self.index.insert(item.id.clone(), self.items.len());
                    self.items.push(item);
                }
            }
        }
        if page.next_cursor.is_empty() {
            return Ok(true);
        }
        if page.next_cursor == self.cursor {
            return Err("Not every task could be loaded. Try again.".into());
        }
        self.cursor = page.next_cursor;
        Ok(false)
    }
}

/// Every task of a list, or of all lists when `collection` is empty. `None` when `current`
/// says the result is no longer wanted.
pub async fn load_tasks(
    collection: &str,
    sort: &str,
    timezone: &str,
    current: impl Fn() -> bool,
) -> Result<Option<Vec<TaskItem>>, String> {
    let mut pages = Pages::default();
    loop {
        let mut pairs = vec![
            ("view", "all".to_owned()),
            ("sort", sort.to_owned()),
            ("timezone", timezone.to_owned()),
        ];
        if !collection.is_empty() {
            pairs.push(("collection", collection.to_owned()));
        }
        if !pages.cursor.is_empty() {
            pairs.push(("cursor", pages.cursor.clone()));
        }
        let page =
            api::get::<TaskListResponse>(&format!("{ITEMS_BASE}?{}", search_params(&pairs))).await;
        if !current() {
            return Ok(None);
        }
        if pages.add(page.map_err(|e| e.message)?)? {
            return Ok(Some(pages.items));
        }
    }
}

/// A list with all of its tasks, for a file. A change between two pages could drop a task, so
/// the pages are read again until nothing changed meanwhile.
pub async fn load_complete_list(id: &str) -> Result<(Collection, Vec<TaskItem>), String> {
    for _ in 0..5 {
        let list = api::get::<Collection>(&format!("{LISTS_BASE}/{}", encode_uri(id)))
            .await
            .map_err(|e| e.message)?;
        let revision = api::loaded_pim_revision();
        let items = load_tasks(id, "modified", "UTC", || true)
            .await?
            .unwrap_or_default();
        if api::loaded_pim_revision() <= revision {
            return Ok((list, items));
        }
    }
    Err("This list kept changing while it was read. Try the export again.".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn page(ids: std::ops::Range<usize>, next: &str) -> TaskListResponse {
        let items: Vec<_> = ids
            .map(|i| json!({ "id": format!("t{i}"), "collectionId": "c", "revision": 1, "data": {} }))
            .collect();
        serde_json::from_value(json!({ "items": items, "nextCursor": next })).unwrap()
    }

    /// A load that started at `revision` and saw nothing newer.
    fn loaded(revision: f64) -> ListSync {
        let mut s = ListSync::default();
        assert!(s.changed());
        let g = s.start();
        assert!(s.begin_pages(g, revision));
        assert!(!s.finish(g, revision));
        s
    }

    #[test]
    fn a_write_and_its_notification_load_once() {
        // The notification arrives before the response.
        let mut s = loaded(5.0);
        s.begin_write();
        assert!(!s.changed());
        assert!(s.end_write(true));
        let g = s.start();
        assert!(s.begin_pages(g, 6.0));
        assert!(!s.finish(g, 6.0));
        assert!(!s.seen(6.0));

        // It arrives after the response, before the first page is requested.
        s.begin_write();
        assert!(s.end_write(true));
        let g = s.start();
        assert!(!s.changed());
        assert!(s.begin_pages(g, 7.0));
        assert!(!s.finish(g, 7.0));
    }

    #[test]
    fn many_writes_load_once() {
        let mut s = loaded(1.0);
        s.begin_write();
        for revision in 2..20 {
            assert!(!s.changed());
            assert!(!s.seen(revision as f64));
        }
        assert!(s.end_write(true));

        // Overlapping writes wait for the last one.
        let mut s = loaded(1.0);
        s.begin_write();
        s.begin_write();
        assert!(!s.end_write(true));
        assert!(s.end_write(false));
    }

    #[test]
    fn changes_during_a_load_are_read_after_it() {
        let mut s = loaded(1.0);
        assert!(s.changed());
        let g = s.start();
        assert!(s.begin_pages(g, 2.0));
        assert!(!s.changed());
        assert!(!s.changed());
        assert!(s.finish(g, 2.0));
        assert!(s.begin_pages(g, 3.0));
        // A later page was newer than the first.
        assert!(s.finish(g, 4.0));
        assert!(s.begin_pages(g, 4.0));
        assert!(!s.finish(g, 4.0));
    }

    #[test]
    fn a_write_discards_the_running_load() {
        let mut s = loaded(1.0);
        assert!(s.changed());
        let g = s.start();
        assert!(s.begin_pages(g, 2.0));
        s.begin_write();
        assert!(!s.is_current(g));
        assert!(!s.finish(g, 2.0));
        // Even a rejected write leaves the discarded load to do.
        assert!(s.end_write(false));

        let mut s = loaded(1.0);
        s.begin_write();
        assert!(!s.end_write(false));
    }

    #[test]
    fn every_page_is_kept() {
        let mut pages = Pages::default();
        for i in 0..7 {
            assert_eq!(
                pages.add(page(i * 200..(i + 1) * 200, &format!("c{i}"))),
                Ok(false)
            );
        }
        // One task moved from the page before.
        assert_eq!(pages.add(page(1399..1405, "")), Ok(true));
        assert_eq!(pages.items.len(), 1405);
    }

    #[test]
    fn a_page_that_leads_nowhere_is_an_error() {
        let mut pages = Pages::default();
        assert_eq!(pages.add(page(0..200, "a")), Ok(false));
        assert!(pages.add(page(200..400, "a")).is_err());
    }
}
