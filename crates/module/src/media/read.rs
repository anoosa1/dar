//! What the apps show: libraries, titles, files, progress and lists, for one viewer.

use std::cell::OnceCell;
use std::collections::{BTreeMap, HashMap, HashSet};

use serde_json::{Map, Value, json};
use spacetimedb::ReducerContext;

use super::index::{corrected, mark, plain};
use super::place::{Places, SECTIONS, section_app};
use super::{Doc, ids, keys, number, opaque, text};
use crate::tables::*;
use crate::{Res, fail, locale_compare};

const PAGE: usize = 500;
/// The longest queue a source expands to.
const QUEUE: usize = 5000;

pub struct View<'a> {
    pub ctx: &'a ReducerContext,
    pub user_id: String,
    pub app: String,
    pub places: Places<'a>,
    states: OnceCell<HashMap<String, MediaState>>,
}

fn parse(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|_| json!({}))
}

fn section_of(kind: &str) -> &'static str {
    match kind {
        "movie" => "movies",
        "series" => "series",
        "album" => "music",
        "audiobook" => "audiobooks",
        _ => "podcasts",
    }
}

fn episode_order(a: &MediaItem, b: &MediaItem) -> std::cmp::Ordering {
    // Specials (season 0) come last.
    let season = |i: &MediaItem| if i.season == 0 { u32::MAX } else { i.season };
    let number = |i: &MediaItem| if i.number == 0 { u32::MAX } else { i.number };
    season(a)
        .cmp(&season(b))
        .then(number(a).cmp(&number(b)))
        .then_with(|| a.list_key.cmp(&b.list_key))
}

/// Files in play order: disc then track, with single-disc files (disc 0) counted as disc 1.
fn track_order(a: &MediaItem, b: &MediaItem) -> std::cmp::Ordering {
    let number = |i: &MediaItem| if i.number == 0 { u32::MAX } else { i.number };
    a.season
        .max(1)
        .cmp(&b.season.max(1))
        .then(number(a).cmp(&number(b)))
        .then_with(|| a.folder.cmp(&b.folder))
        .then_with(|| a.list_key.cmp(&b.list_key))
}

impl<'a> View<'a> {
    pub fn new(ctx: &'a ReducerContext, user_id: &str, app: &str) -> Self {
        Self {
            ctx,
            user_id: user_id.into(),
            app: app.into(),
            places: Places::new(ctx, user_id),
            states: OnceCell::new(),
        }
    }

    fn states(&self) -> &HashMap<String, MediaState> {
        self.states.get_or_init(|| {
            self.ctx
                .db
                .media_states()
                .user_id()
                .filter(self.user_id.as_str())
                .map(|s| (s.file_id.clone(), s))
                .collect()
        })
    }

    /// A visible item of this app by its file ID.
    pub fn item(&self, file_id: &str) -> Res<(MediaItem, FileEntry)> {
        let item = self
            .ctx
            .db
            .media_items()
            .file_id()
            .find(file_id.to_owned())
            .filter(|i| section_app(&i.section) == self.app)
            .ok_or("notFound")?;
        let entry = self.places.visible(&item).ok_or("notFound")?;
        Ok((item, entry))
    }

    /// A title's visible files in order.
    pub fn title_items(&self, title: &MediaTitle) -> Vec<(MediaItem, FileEntry)> {
        let mut items: Vec<(MediaItem, FileEntry)> = self
            .ctx
            .db
            .media_items()
            .title_id()
            .filter(title.id.as_str())
            .filter_map(|i| self.places.visible(&i).map(|e| (i, e)))
            .collect();
        match title.kind.as_str() {
            "series" => items.sort_by(|a, b| episode_order(&a.0, &b.0)),
            "movie" => items.sort_by_key(|i| std::cmp::Reverse(i.0.height)),
            _ => items.sort_by(|a, b| track_order(&a.0, &b.0)),
        }
        items
    }

    fn shows(&self, title: &MediaTitle) -> bool {
        title.items > 0
            && self
                .ctx
                .db
                .media_items()
                .title_id()
                .filter(title.id.as_str())
                .any(|i| self.places.visible(&i).is_some())
    }

    /// A visible title of this app.
    pub fn title(&self, id: &str) -> Res<MediaTitle> {
        self.ctx
            .db
            .media_titles()
            .id()
            .find(id.to_owned())
            .filter(|t| section_app(section_of(&t.kind)) == self.app && self.shows(t))
            .ok_or_else(|| "notFound".into())
    }

    /// The library asked for: the viewer's own, or one shared with them.
    fn library(&self, p: &Doc) -> Res<String> {
        match p.get("library") {
            None => Ok(self.user_id.clone()),
            Some(Value::String(s)) if s.is_empty() => Ok(self.user_id.clone()),
            v => {
                let owner = opaque(v)?;
                if owner == self.user_id || self.shared().contains(&owner) {
                    Ok(owner)
                } else {
                    fail("notFound")
                }
            }
        }
    }

    /// Owners whose media the viewer can see through a grant.
    fn shared(&self) -> Vec<String> {
        let mut owners: Vec<String> = Vec::new();
        for id in self.places.grants().iter() {
            let Some(entry) = self.ctx.db.file_entries().id().find(id.clone()) else {
                continue;
            };
            if entry.owner_id == self.user_id || owners.contains(&entry.owner_id) {
                continue;
            }
            let ours = |section: usize| SECTIONS[section].app == self.app;
            let inside = if entry.kind == "file" {
                self.places.of(&entry).and_then(|p| p.section)
            } else {
                self.places.folder(&entry.id).section
            };
            // A granted folder may also hold the section folders.
            let above = || {
                self.places
                    .roots(&entry.owner_id)
                    .iter()
                    .any(|(root, index)| ours(*index) && self.places.folder(root).granted)
            };
            if inside.is_some_and(ours) || entry.kind == "folder" && above() {
                owners.push(entry.owner_id);
            }
        }
        owners
    }

    fn owner_name(&self, id: &str) -> String {
        self.ctx
            .db
            .accounts()
            .id()
            .find(id.to_owned())
            .map_or_else(|| "Someone".into(), |a| a.display_name)
    }

    pub fn expose_state(state: Option<&MediaState>) -> Value {
        match state {
            None => Value::Null,
            Some(s) => {
                json!({ "position": s.position, "duration": s.duration, "finished": s.finished, "plays": s.plays, "playedAt": s.played_at })
            }
        }
    }

    /// The library of an owner, as the requests name it: empty for the viewer's own.
    fn library_of<'b>(&self, owner: &'b str) -> &'b str {
        if owner == self.user_id { "" } else { owner }
    }

    fn expose_file(&self, i: &MediaItem, e: &FileEntry) -> Value {
        let mut v = self.expose_item(i);
        v["size"] = json!(e.size);
        v["name"] = json!(e.name);
        v
    }

    pub fn expose_item(&self, i: &MediaItem) -> Value {
        json!({
            "id": i.file_id, "section": i.section, "titleId": i.title_id, "title": i.title,
            "artist": i.artist, "album": i.album, "genre": i.genre, "year": i.year,
            "season": i.season, "number": i.number, "duration": i.duration, "width": i.width,
            "height": i.height, "container": i.container, "video": i.video, "audio": i.audio,
            "matched": i.matched, "error": i.error, "folder": i.folder, "addedAt": i.added_at,
            "shared": i.owner_id != self.user_id, "library": self.library_of(&i.owner_id), "revision": i.revision,
            "state": Self::expose_state(self.states().get(&i.file_id)),
            "art": format!("/api/v1/{}/items/{}/art?v={}", self.app, i.file_id, i.signature),
        })
    }

    pub fn expose_title(&self, t: &MediaTitle) -> Value {
        let details = parse(&t.details);
        let mut v = json!({
            "id": t.id, "kind": t.kind, "name": t.name, "artist": t.artist, "year": t.year,
            "genres": details.get("genres").cloned().unwrap_or_else(|| json!([])),
            "items": t.items, "duration": t.duration, "addedAt": t.added_at,
            "matched": t.matched, "shared": t.owner_id != self.user_id, "library": self.library_of(&t.owner_id), "revision": t.revision,
            "art": format!("/api/v1/{}/titles/{}/art?v={}", self.app, t.id, t.revision),
        });
        if !t.backdrop.is_empty() {
            v["backdrop"] = json!(format!(
                "/api/v1/{}/titles/{}/backdrop?v={}",
                self.app, t.id, t.revision
            ));
        }
        v
    }

    /// A title with the viewer's progress in it. A movie also names the file to play.
    fn title_row(&self, t: &MediaTitle) -> Value {
        let mut v = self.expose_title(t);
        let items = self.title_items(t);
        let states = self.states();
        let watched = items
            .iter()
            .filter(|(i, _)| states.get(&i.file_id).is_some_and(|s| s.finished))
            .count();
        v["items"] = json!(items.len());
        if t.kind == "movie" {
            let last = items
                .iter()
                .filter_map(|(i, _)| states.get(&i.file_id))
                .max_by(|a, b| a.played_at.total_cmp(&b.played_at));
            v["watched"] = json!(watched > 0);
            v["state"] = Self::expose_state(last);
            v["duration"] = json!(items.first().map_or(0.0, |i| i.0.duration));
            v["height"] = json!(items.first().map_or(0, |i| i.0.height));
            v["fileId"] = json!(
                last.map(|s| s.file_id.clone())
                    .or(items.first().map(|i| i.0.file_id.clone()))
            );
        } else {
            v["watched"] = json!(watched == items.len());
            v["finished"] = json!(watched);
            let played = items.iter().filter_map(|(i, _)| states.get(&i.file_id));
            v["playedAt"] = json!(played.clone().map(|s| s.played_at).fold(0.0, f64::max));
            v["plays"] = json!(played.map(|s| s.plays).sum::<u32>());
            if t.kind == "series" {
                let seasons: HashSet<u32> = items.iter().map(|(i, _)| i.season).collect();
                v["seasons"] = json!(seasons.len());
            }
        }
        v
    }

    fn last_played(&self, t: &MediaTitle) -> f64 {
        let states = self.states();
        self.ctx
            .db
            .media_items()
            .title_id()
            .filter(t.id.as_str())
            .filter_map(|i| states.get(&i.file_id).map(|s| s.played_at))
            .fold(0.0, f64::max)
    }

    fn titles_of(&self, owner: &str, kind: &str) -> Vec<MediaTitle> {
        self.ctx
            .db
            .media_titles()
            .owner_id()
            .filter(owner)
            .filter(|t| t.kind == kind && self.shows(t))
            .collect()
    }

    /// A section's items in title order.
    fn section_items(&self, owner: &str, section: &str) -> std::vec::IntoIter<MediaItem> {
        let window = crate::folder_window(&format!("{owner}/{section}/"));
        self.ctx
            .db
            .media_items()
            .list_key()
            .filter(crate::bounds(&window))
            .filter(|i| i.present)
            .collect::<Vec<_>>()
            .into_iter()
    }

    fn page<T>(p: &Doc, list: Vec<T>, expose: impl Fn(&T) -> Value) -> Res<Value> {
        let offset = number(p.get("offset"), 1e7)? as usize;
        let limit = match p.get("limit") {
            None => 100,
            v => (number(v, 1e7)? as usize).clamp(1, PAGE),
        };
        let items: Vec<Value> = list.iter().skip(offset).take(limit).map(expose).collect();
        Ok(json!({ "total": list.len(), "offset": offset, "items": items }))
    }

    pub fn read(&self, operation: &str, p: &Doc) -> Res<Value> {
        match operation {
            "overview" => self.overview(p),
            "titles" => self.titles(p),
            "title" => self.title_detail(p),
            "files" => self.files(p),
            "item" => self.item_detail(p),
            "file" => self.file(p),
            "season" => self.season(p),
            "art" => self.art(p),
            "tracks" => self.tracks(p),
            "artists" => self.artists(p),
            "artist" => self.artist(p),
            "genres" => self.genres(p),
            "lists" => Ok(json!({ "lists": self.lists() })),
            "list" => self.list_detail(p),
            "queue" => self.queue(p),
            "mixes" => Ok(json!({ "mixes": self.mixes() })),
            "tags" => self.tags(p),
            _ => fail("notFound"),
        }
    }

    fn overview(&self, p: &Doc) -> Res<Value> {
        keys(p, &[])?;
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        let mut unmatched = 0;
        for section in SECTIONS.iter().filter(|s| s.app == self.app) {
            counts.insert(section.name, 0);
        }
        let mut total = 0;
        for item in self
            .ctx
            .db
            .media_items()
            .owner_id()
            .filter(self.user_id.as_str())
        {
            if !item.present {
                continue;
            }
            let Some(section) = SECTIONS
                .iter()
                .find(|s| s.name == item.section && s.app == self.app)
            else {
                continue;
            };
            total += 1;
            *counts.entry(section.name).or_default() += 1;
            if item.matched.is_empty() && section.name != "home" && section.name != "recordings" {
                unmatched += 1;
            }
        }
        let mut titles: BTreeMap<String, usize> = BTreeMap::new();
        for t in self
            .ctx
            .db
            .media_titles()
            .owner_id()
            .filter(self.user_id.as_str())
        {
            if t.items > 0 && section_app(section_of(&t.kind)) == self.app {
                *titles.entry(t.kind).or_default() += 1;
            }
        }
        let folders: Vec<Value> = SECTIONS
            .iter()
            .filter(|s| s.app == self.app)
            .map(|s| {
                let index = SECTIONS.iter().position(|x| x.name == s.name).unwrap_or(0);
                let id = self
                    .places
                    .roots(&self.user_id)
                    .iter()
                    .find(|(_, i)| *i == index)
                    .map(|(id, _)| id.clone())
                    .unwrap_or_default();
                let path = crate::folders::media_folder_parts(
                    self.ctx,
                    &self.user_id,
                    s.preference,
                    s.folder,
                )
                .join("/");
                json!({ "section": s.name, "path": path, "id": id, "preference": s.preference })
            })
            .collect();
        let shared: Vec<Value> = self
            .shared()
            .iter()
            .map(|owner| {
                let sections: Vec<&str> = SECTIONS
                    .iter()
                    .filter(|s| {
                        s.app == self.app
                            && self
                                .section_items(owner, s.name)
                                .any(|i| self.places.visible(&i).is_some())
                    })
                    .map(|s| s.name)
                    .collect();
                json!({ "id": owner, "name": self.owner_name(owner), "sections": sections })
            })
            .collect();
        let mut value = json!({
            "files": total, "counts": counts, "titles": titles, "unmatched": unmatched, "folders": folders,
            "libraries": shared, "lists": self.lists(), "indexing": mark(self.ctx, "scan") == "busy" || !mark(self.ctx, "dirty").is_empty(),
            "recent": self.recent(),
        });
        let (resume, next) = self.resume();
        value["continue"] = json!(resume);
        value["next"] = json!(next);
        Ok(value)
    }

    fn recent(&self) -> Vec<Value> {
        let mut titles: Vec<MediaTitle> = self
            .ctx
            .db
            .media_titles()
            .owner_id()
            .filter(self.user_id.as_str())
            .filter(|t| t.items > 0 && section_app(section_of(&t.kind)) == self.app)
            .collect();
        titles.sort_by(|a, b| b.added_at.total_cmp(&a.added_at));
        titles
            .iter()
            .filter(|t| self.shows(t))
            .take(24)
            .map(|t| self.title_row(t))
            .collect()
    }

    /// What to continue, newest first (one entry per title), and the next episodes of series
    /// whose last played episode is finished.
    fn resume(&self) -> (Vec<Value>, Vec<Value>) {
        let mut states: Vec<&MediaState> = self.states().values().collect();
        states.sort_by(|a, b| b.played_at.total_cmp(&a.played_at));
        let (mut resume, mut next) = (Vec::new(), Vec::new());
        let mut seen: HashSet<String> = HashSet::new();
        for state in states.iter().take(3000) {
            if resume.len() >= 20 && next.len() >= 20 {
                break;
            }
            let Ok((item, _)) = self.item(&state.file_id) else {
                continue;
            };
            let group = if item.title_id.is_empty() {
                item.file_id.clone()
            } else {
                item.title_id.clone()
            };
            if !seen.insert(group) {
                continue;
            }
            let title = self.ctx.db.media_titles().id().find(item.title_id.clone());
            let row = |item: &MediaItem, title: &Option<MediaTitle>| {
                let mut v = json!({ "item": self.expose_item(item) });
                if let Some(t) = title {
                    v["title"] = self.expose_title(t);
                }
                v
            };
            let sequel = ["series", "audiobooks"].contains(&item.section.as_str());
            if state.position > 0.0 {
                // A song is not something to continue; its album is something to return to.
                if resume.len() < 20 {
                    resume.push(row(&item, &title));
                }
            } else if sequel {
                let Some(t) = &title else { continue };
                let items = self.title_items(t);
                let at = items.iter().position(|(i, _)| i.file_id == item.file_id);
                let after = items
                    .iter()
                    .skip(at.map_or(0, |i| i + 1))
                    .find(|(i, _)| !self.states().get(&i.file_id).is_some_and(|s| s.finished));
                if let Some((after, _)) = after
                    && next.len() < 20
                {
                    next.push(row(after, &title));
                }
            } else if self.app == "audio" && resume.len() < 20 {
                resume.push(row(&item, &title));
            }
        }
        (resume, next)
    }

    fn titles(&self, p: &Doc) -> Res<Value> {
        keys(
            p,
            &[
                "kind", "library", "filter", "genre", "query", "sort", "offset", "limit",
            ],
        )?;
        let kind = text(p.get("kind"), 20)?;
        if section_app(section_of(&kind)) != self.app
            || !["movie", "series", "album", "audiobook", "podcast"].contains(&kind.as_str())
        {
            return fail("invalidInput");
        }
        let owner = self.library(p)?;
        let mut list = self.titles_of(&owner, &kind);
        let mut genres: BTreeMap<String, usize> = BTreeMap::new();
        for t in &list {
            for g in parse(&t.details)["genres"].as_array().into_iter().flatten() {
                if let Some(g) = g.as_str() {
                    *genres.entry(g.to_owned()).or_default() += 1;
                }
            }
        }
        let query = plain(&text(p.get("query"), 200)?);
        if !query.is_empty() {
            list.retain(|t| plain(&t.name).contains(&query) || plain(&t.artist).contains(&query));
        }
        let genre = text(p.get("genre"), 100)?;
        if !genre.is_empty() {
            list.retain(|t| {
                parse(&t.details)["genres"]
                    .as_array()
                    .is_some_and(|l| l.iter().any(|g| g == &json!(genre)))
            });
        }
        let states = self.states();
        let done = |t: &MediaTitle, all: bool| {
            let mut items = self
                .ctx
                .db
                .media_items()
                .title_id()
                .filter(t.id.as_str())
                .filter(|i| i.present);
            let finished = |i: MediaItem| states.get(&i.file_id).is_some_and(|s| s.finished);
            if all {
                items.all(finished)
            } else {
                items.any(finished)
            }
        };
        match text(p.get("filter"), 60)?.as_str() {
            "" | "all" => {}
            "watched" => list.retain(|t| done(t, t.kind != "movie")),
            "unwatched" => list.retain(|t| !done(t, t.kind != "movie")),
            "unmatched" => list.retain(|t| t.matched.is_empty()),
            _ => return fail("invalidInput"),
        }
        match text(p.get("sort"), 20)?.as_str() {
            "" | "name" => {
                list.sort_by(|a, b| a.sort_name.cmp(&b.sort_name).then(a.year.cmp(&b.year)))
            }
            "added" => list.sort_by(|a, b| b.added_at.total_cmp(&a.added_at)),
            "year" => list.sort_by(|a, b| b.year.cmp(&a.year).then(a.sort_name.cmp(&b.sort_name))),
            "artist" => list.sort_by(|a, b| {
                locale_compare(&a.artist, &b.artist)
                    .then(a.year.cmp(&b.year))
                    .then(a.sort_name.cmp(&b.sort_name))
            }),
            "played" => {
                let mut keyed: Vec<(f64, MediaTitle)> = list
                    .into_iter()
                    .map(|t| (self.last_played(&t), t))
                    .collect();
                keyed.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.sort_name.cmp(&b.1.sort_name)));
                list = keyed.into_iter().map(|k| k.1).collect();
            }
            _ => return fail("invalidInput"),
        }
        let mut v = Self::page(p, list, |t| self.title_row(t))?;
        v["genres"] = json!(genres);
        Ok(v)
    }

    fn title_detail(&self, p: &Doc) -> Res<Value> {
        keys(p, &["id"])?;
        let title = self.title(&opaque(p.get("id"))?)?;
        let mut v = self.title_row(&title);
        let details = parse(&title.details);
        for (key, value) in details.as_object().cloned().unwrap_or_default() {
            match key.as_str() {
                "onlineFields" | "genres" => {}
                "seasons" => v["seasonInfo"] = value,
                _ => v[key] = value,
            }
        }
        v["locked"] = json!(
            title
                .locked
                .split(',')
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
        );
        v["online"] = json!(title.online);
        let files: Vec<Value> = self
            .title_items(&title)
            .iter()
            .map(|(i, e)| {
                let mut row = self.expose_file(i, e);
                if self.app == "videos"
                    && let Some(d) = self
                        .ctx
                        .db
                        .media_details()
                        .file_id()
                        .find(i.file_id.clone())
                {
                    let identity = corrected(&d.identity, &d.overrides);
                    let facts = parse(&d.facts);
                    row["overview"] = identity.get("overview").cloned().unwrap_or(json!(""));
                    row["released"] = identity.get("released").cloned().unwrap_or(json!(""));
                    row["numberEnd"] = identity.get("numberEnd").cloned().unwrap_or(json!(0));
                    row["hdr"] = facts["video"].get("hdr").cloned().unwrap_or(json!(""));
                    row["edition"] = identity.get("edition").cloned().unwrap_or(json!(""));
                }
                row
            })
            .collect();
        v["files"] = json!(files);
        v["lists"] = json!(self.lists_with(&title.id));
        Ok(v)
    }

    /// Files of a section without titles (home videos, recordings), by folder.
    fn files(&self, p: &Doc) -> Res<Value> {
        keys(
            p,
            &[
                "section", "library", "folder", "query", "sort", "filter", "offset", "limit",
            ],
        )?;
        let section = text(p.get("section"), 20)?;
        if section_app(&section) != self.app {
            return fail("invalidInput");
        }
        let owner = self.library(p)?;
        let query = plain(&text(p.get("query"), 200)?);
        let folder = match p.get("folder") {
            None => None,
            v => Some(text(v, 2000)?),
        };
        let only_unmatched = match text(p.get("filter"), 20)?.as_str() {
            "" | "all" => false,
            "unmatched" => true,
            _ => return fail("invalidInput"),
        };
        let mut list: Vec<(MediaItem, FileEntry)> = Vec::new();
        let mut folders: BTreeMap<String, usize> = BTreeMap::new();
        for item in self.section_items(&owner, &section) {
            if only_unmatched && !item.matched.is_empty()
                || !query.is_empty() && !plain(&item.title).contains(&query)
            {
                continue;
            }
            let Some(entry) = self.places.visible(&item) else {
                continue;
            };
            *folders.entry(item.folder.clone()).or_default() += 1;
            if folder.as_ref().is_none_or(|f| *f == item.folder) {
                list.push((item, entry));
            }
        }
        match text(p.get("sort"), 20)?.as_str() {
            "" | "name" => {}
            "added" => list.sort_by(|a, b| b.0.added_at.total_cmp(&a.0.added_at)),
            "modified" => list.sort_by(|a, b| b.1.modified_at.total_cmp(&a.1.modified_at)),
            _ => return fail("invalidInput"),
        }
        let mut v = Self::page(p, list, |(i, e)| {
            let mut row = self.expose_file(i, e);
            row["modifiedAt"] = json!(e.modified_at);
            row
        })?;
        v["folders"] = json!(folders);
        Ok(v)
    }

    /// Everything the player and the details pane need about one file.
    fn item_detail(&self, p: &Doc) -> Res<Value> {
        keys(p, &["id"])?;
        let (item, entry) = self.item(&opaque(p.get("id"))?)?;
        let detail = self
            .ctx
            .db
            .media_details()
            .file_id()
            .find(item.file_id.clone());
        let (facts, identity, edited) = detail.map_or((json!({}), json!({}), false), |d| {
            (
                parse(&d.facts),
                corrected(&d.identity, &d.overrides),
                d.overrides != "{}",
            )
        });
        let mut v = self.expose_item(&item);
        v["name"] = json!(entry.name);
        v["size"] = json!(entry.size);
        v["blobId"] = json!(entry.blob_id);
        v["modifiedAt"] = json!(entry.modified_at);
        v["path"] = json!(self.path_of(&entry));
        v["parentId"] = json!(entry.parent_id);
        v["facts"] = facts;
        v["identity"] = identity;
        v["edited"] = json!(edited);
        if let Some(t) = self.ctx.db.media_titles().id().find(item.title_id.clone()) {
            let items = if t.kind == "movie" {
                Vec::new()
            } else {
                self.title_items(&t)
            };
            let at = items.iter().position(|(i, _)| i.file_id == item.file_id);
            let near = |i: Option<usize>| {
                i.and_then(|i| items.get(i))
                    .map_or(Value::Null, |(i, _)| self.expose_item(i))
            };
            v["next"] = near(at.map(|i| i + 1));
            v["previous"] = near(at.and_then(|i| i.checked_sub(1)));
            v["parent"] = self.expose_title(&t);
        }
        Ok(v)
    }

    /// The path in Files as its owner sees it, or for a shared file, from the shared folder down.
    fn path_of(&self, entry: &FileEntry) -> String {
        let mut parts = vec![entry.name.clone()];
        let mut id = entry.parent_id.clone();
        for _ in 0..128 {
            if id.is_empty() || entry.owner_id != self.user_id && !self.places.folder(&id).granted {
                break;
            }
            let Some(f) = self.ctx.db.file_entries().id().find(id) else {
                break;
            };
            parts.push(f.name);
            id = f.parent_id;
        }
        parts.reverse();
        format!("/{}", parts.join("/"))
    }

    /// The bytes behind a media file and its sidecars, for the runtime. Not sent to browsers.
    fn file(&self, p: &Doc) -> Res<Value> {
        keys(p, &["id"])?;
        let (item, entry) = self.item(&opaque(p.get("id"))?)?;
        let detail = self
            .ctx
            .db
            .media_details()
            .file_id()
            .find(item.file_id.clone());
        let (facts, identity) = detail.map_or((json!({}), json!({})), |d| {
            (parse(&d.facts), corrected(&d.identity, &d.overrides))
        });
        let mut sidecars = Map::new();
        for field in ["subtitles", "lyrics"] {
            let Some(list) = identity.get(field).and_then(Value::as_array) else {
                continue;
            };
            for s in list {
                let Some(id) = s["fileId"].as_str() else {
                    continue;
                };
                let Some(side) = self.ctx.db.file_entries().id().find(id.to_owned()) else {
                    continue;
                };
                // Still beside the media, and still visible with it.
                let place = self.places.folder(&side.parent_id);
                if side.trashed
                    || side.owner_id != item.owner_id
                    || place.section.is_none()
                    || !self.places.sees(&side, &place)
                {
                    continue;
                }
                sidecars.insert(
                    id.into(),
                    json!({ "blobId": side.blob_id, "name": side.name, "size": side.size }),
                );
            }
        }
        Ok(json!({
            "id": item.file_id, "ownerId": item.owner_id, "userId": self.user_id, "blobId": entry.blob_id,
            "name": entry.name, "size": entry.size, "mediaType": entry.media_type,
            "facts": facts, "identity": identity, "sidecars": sidecars,
        }))
    }

    /// The nearest episodes of the same season, whose sound the runtime compares.
    fn season(&self, p: &Doc) -> Res<Value> {
        keys(p, &["id"])?;
        let (item, _) = self.item(&opaque(p.get("id"))?)?;
        let mut near: Vec<(u32, MediaItem, FileEntry)> = Vec::new();
        if item.section == "series" && item.number > 0 && !item.title_id.is_empty() {
            near = self
                .ctx
                .db
                .media_items()
                .title_id()
                .filter(item.title_id.as_str())
                .filter(|i| i.season == item.season && i.number > 0 && i.number != item.number)
                .filter_map(|i| {
                    self.places
                        .visible(&i)
                        .map(|e| (i.number.abs_diff(item.number), i, e))
                })
                .collect();
        }
        near.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.number.cmp(&a.1.number)));
        near.dedup_by_key(|n| n.1.number);
        near.truncate(3);
        let episodes: Vec<Value> = near
            .iter()
            .map(|(_, i, e)| json!({ "blobId": e.blob_id, "duration": i.duration }))
            .collect();
        Ok(json!({ "episodes": episodes }))
    }

    /// Where a picture comes from, for the runtime.
    fn art(&self, p: &Doc) -> Res<Value> {
        keys(p, &["id", "kind"])?;
        let id = opaque(p.get("id"))?;
        let kind = text(p.get("kind"), 20)?;
        let from = |source: &str, owner: &str| -> Option<Value> {
            if let Some(id) = source.strip_prefix("file:") {
                let e = self.ctx.db.file_entries().id().find(id.to_owned())?;
                // Neither the trash nor the Locked folder, whoever looks.
                crate::files::access(self.ctx, &e, owner, crate::files::Unlock::Nobody)
                    .filter(|_| e.owner_id == owner && e.kind == "file")?;
                return Some(json!({ "source": "blob", "blobId": e.blob_id }));
            }
            if let Some(id) = source.strip_prefix("embedded:") {
                let item = self.ctx.db.media_items().file_id().find(id.to_owned())?;
                let e = self.places.visible(&item)?;
                return Some(json!({ "source": "embedded", "blobId": e.blob_id }));
            }
            let (provider, path) = source.strip_prefix("remote:")?.split_once(':')?;
            Some(json!({ "source": "remote", "provider": provider, "path": path }))
        };
        let frame = |item: &MediaItem, entry: &FileEntry| {
            if item.video.is_empty() {
                json!({ "source": "none", "name": item.title })
            } else {
                json!({ "source": "frame", "blobId": entry.blob_id, "duration": item.duration })
            }
        };
        if kind == "item" {
            let (item, entry) = self.item(&id)?;
            let identity = self
                .ctx
                .db
                .media_details()
                .file_id()
                .find(item.file_id.clone())
                .map_or(json!({}), |d| corrected(&d.identity, &d.overrides));
            for field in ["thumb", "still"] {
                if let Some(v) = identity[field]
                    .as_str()
                    .and_then(|s| from(s, &item.owner_id))
                {
                    return Ok(v);
                }
            }
            if self.app == "audio" {
                if identity["poster"].as_str() == Some(&format!("embedded:{}", item.file_id)) {
                    return Ok(json!({ "source": "embedded", "blobId": entry.blob_id }));
                }
                if let Some(t) = self.ctx.db.media_titles().id().find(item.title_id.clone())
                    && let Some(v) = from(&t.poster, &t.owner_id)
                {
                    return Ok(v);
                }
            }
            return Ok(frame(&item, &entry));
        }
        let title = self.title(&id)?;
        if let Some(season) = kind.strip_prefix("season")
            && let Some(v) = parse(&title.details)["seasons"][season]["poster"]
                .as_str()
                .and_then(|p| from(p, &title.owner_id))
        {
            return Ok(v);
        }
        let art = if kind == "backdrop" {
            &title.backdrop
        } else {
            &title.poster
        };
        if let Some(v) = from(art, &title.owner_id) {
            return Ok(v);
        }
        if kind == "backdrop" {
            return fail("notFound");
        }
        match self.title_items(&title).first() {
            Some((item, entry)) => {
                let mut v = frame(item, entry);
                v["name"] = json!(title.name);
                Ok(v)
            }
            None => fail("notFound"),
        }
    }

    // ---------- Audio ----------

    fn tracks(&self, p: &Doc) -> Res<Value> {
        keys(
            p,
            &[
                "library", "query", "genre", "sort", "offset", "limit", "filter",
            ],
        )?;
        let owner = self.library(p)?;
        let query = plain(&text(p.get("query"), 200)?);
        let genre = text(p.get("genre"), 100)?;
        let unmatched = text(p.get("filter"), 20)? == "unmatched";
        let mut list: Vec<MediaItem> = self
            .section_items(&owner, "music")
            .filter(|i| {
                (genre.is_empty() || i.genre == genre)
                    && (!unmatched || i.matched.is_empty())
                    && (query.is_empty()
                        || plain(&i.title).contains(&query)
                        || plain(&i.artist).contains(&query)
                        || plain(&i.album).contains(&query))
            })
            .collect();
        // One lookup per file is only needed for someone else's library: in one's own, the page
        // below checks the rows it shows.
        if owner != self.user_id {
            list.retain(|i| self.places.visible(i).is_some());
        }
        match text(p.get("sort"), 20)?.as_str() {
            "" | "name" => {}
            "artist" => {
                list.sort_by_cached_key(|i| (plain(&i.artist), plain(&i.album), i.season, i.number))
            }
            "album" => list.sort_by_cached_key(|i| (plain(&i.album), i.season, i.number)),
            "added" => list.sort_by(|a, b| b.added_at.total_cmp(&a.added_at)),
            "duration" => list.sort_by(|a, b| b.duration.total_cmp(&a.duration)),
            "plays" => {
                let states = self.states();
                list.sort_by_key(|i| {
                    std::cmp::Reverse(states.get(&i.file_id).map_or(0, |s| s.plays))
                });
            }
            _ => return fail("invalidInput"),
        }
        let mut v = Self::page(p, list, |i| {
            self.places
                .visible(i)
                .map_or(Value::Null, |e| self.expose_file(i, &e))
        })?;
        if let Some(items) = v["items"].as_array_mut() {
            items.retain(|i| !i.is_null());
        }
        Ok(v)
    }

    fn artists(&self, p: &Doc) -> Res<Value> {
        keys(p, &["library", "query", "offset", "limit"])?;
        let owner = self.library(p)?;
        let query = plain(&text(p.get("query"), 200)?);
        let mut found: BTreeMap<String, (String, u32, u32, String)> = BTreeMap::new();
        for t in self.titles_of(&owner, "album") {
            let slot = found.entry(plain(&t.artist)).or_insert_with(|| {
                (
                    t.artist.clone(),
                    0,
                    0,
                    format!("/api/v1/audio/titles/{}/art?v={}", t.id, t.revision),
                )
            });
            slot.1 += 1;
            slot.2 += t.items;
        }
        for i in self.ctx.db.media_items().title_id().filter("") {
            if i.owner_id == owner && i.section == "music" && self.places.visible(&i).is_some() {
                found
                    .entry(plain(&i.artist))
                    .or_insert_with(|| (i.artist.clone(), 0, 0, String::new()))
                    .2 += 1;
            }
        }
        let list: Vec<_> = found
            .into_iter()
            .filter(|(key, v)| !v.0.is_empty() && (query.is_empty() || key.contains(&query)))
            .map(|(_, v)| v)
            .collect();
        Self::page(
            p,
            list,
            |(name, albums, tracks, art)| json!({ "name": name, "albums": albums, "tracks": tracks, "art": art }),
        )
    }

    fn artist(&self, p: &Doc) -> Res<Value> {
        keys(p, &["name", "library"])?;
        let owner = self.library(p)?;
        let name = text(p.get("name"), 300)?;
        let key = plain(&name);
        let mut albums: Vec<MediaTitle> = self
            .titles_of(&owner, "album")
            .into_iter()
            .filter(|t| plain(&t.artist) == key)
            .collect();
        albums.sort_by(|a, b| b.year.cmp(&a.year).then(a.sort_name.cmp(&b.sort_name)));
        let own: HashSet<&str> = albums.iter().map(|a| a.id.as_str()).collect();
        let lower = name.to_lowercase();
        let others: Vec<MediaItem> = self
            .section_items(&owner, "music")
            .filter(|i| {
                !own.contains(i.title_id.as_str()) && i.artist.to_lowercase().contains(&lower)
            })
            .filter(|i| self.places.visible(i).is_some())
            .take(200)
            .collect();
        if name.is_empty() || albums.is_empty() && others.is_empty() {
            return fail("notFound");
        }
        let shown = albums.first().map_or(name, |a| a.artist.clone());
        Ok(json!({
            "name": shown,
            "albums": albums.iter().map(|t| self.title_row(t)).collect::<Vec<_>>(),
            "appearsOn": others.iter().map(|i| self.expose_item(i)).collect::<Vec<_>>(),
        }))
    }

    fn genres(&self, p: &Doc) -> Res<Value> {
        keys(p, &["library"])?;
        let owner = self.library(p)?;
        let mut found: BTreeMap<String, (usize, f64)> = BTreeMap::new();
        for i in self.section_items(&owner, "music") {
            if !i.genre.is_empty() && (owner == self.user_id || self.places.visible(&i).is_some()) {
                let slot = found.entry(i.genre).or_default();
                slot.0 += 1;
                slot.1 += i.duration;
            }
        }
        let list: Vec<Value> = found
            .iter()
            .map(|(name, (tracks, duration))| json!({ "name": name, "tracks": tracks, "duration": duration }))
            .collect();
        Ok(json!({ "genres": list }))
    }

    /// Lists built from the viewer's own library and plays.
    fn mix(&self, id: &str) -> Vec<MediaItem> {
        let states = self.states();
        let month = crate::now(self.ctx) - 30.0 * 86_400_000.0;
        let plays = |i: &MediaItem| states.get(&i.file_id).map_or(0, |s| s.plays);
        let mut list: Vec<MediaItem> = self
            .section_items(&self.user_id, "music")
            .filter(|i| match id {
                "most-played" => plays(i) > 0,
                "unplayed" => plays(i) == 0 && i.added_at > month,
                "lossless" => ["flac", "alac", "ape", "wavpack"].contains(&i.audio.as_str()),
                genre => genre.strip_prefix("genre:") == Some(i.genre.as_str()),
            })
            .collect();
        match id {
            "most-played" => list.sort_by_key(|i| std::cmp::Reverse(plays(i))),
            "unplayed" => list.sort_by(|a, b| b.added_at.total_cmp(&a.added_at)),
            // Spread over artists and albums, the same way until the library changes.
            _ => list.sort_by_cached_key(|i| i.file_id.bytes().rev().collect::<Vec<u8>>()),
        }
        list.truncate(100);
        list
    }

    fn mixes(&self) -> Vec<Value> {
        let states = self.states();
        let mut genres: HashMap<String, u32> = HashMap::new();
        for i in self.section_items(&self.user_id, "music") {
            if !i.genre.is_empty() {
                // Played music counts most.
                *genres.entry(i.genre).or_default() +=
                    1 + 10 * states.get(&i.file_id).map_or(0, |s| s.plays.min(100));
            }
        }
        let mut top: Vec<(String, u32)> = genres.into_iter().collect();
        top.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
        let mut wanted = vec![
            ("most-played".to_owned(), "Most played".to_owned()),
            ("unplayed".to_owned(), "Unplayed additions".to_owned()),
        ];
        wanted.extend(
            top.into_iter()
                .take(3)
                .map(|(g, _)| (format!("genre:{g}"), format!("{g} mix"))),
        );
        wanted
            .into_iter()
            .filter_map(|(id, name)| {
                let items = self.mix(&id);
                if items.len() < 3 {
                    return None;
                }
                let mut art: Vec<String> = Vec::new();
                let mut seen: HashSet<&str> = HashSet::new();
                for i in &items {
                    if art.len() < 4 && seen.insert(&i.title_id) {
                        art.push(format!("/api/v1/audio/items/{}/art?v={}", i.file_id, i.signature));
                    }
                }
                let duration: f64 = items.iter().map(|i| i.duration).sum();
                Some(json!({ "id": id, "name": name, "tracks": items.len(), "duration": duration, "art": art }))
            })
            .collect()
    }

    /// The files a source plays, in order: `title:<id>`, `list:<id>`, `mix:<id>`,
    /// `artist:<name>`, `genre:<name>`, `tracks`, or `files` with `ids`.
    fn queue(&self, p: &Doc) -> Res<Value> {
        keys(p, &["source", "ids", "library"])?;
        let source = text(p.get("source"), 400)?;
        let owner = self.library(p)?;
        let (kind, id) = source.split_once(':').unwrap_or((&source, ""));
        let items: Vec<MediaItem> = match kind {
            "title" => {
                let title = self.title(&opaque(Some(&json!(id)))?)?;
                self.title_items(&title).into_iter().map(|i| i.0).collect()
            }
            "list" => {
                let list = self.list(&opaque(Some(&json!(id)))?)?;
                self.list_rows(&list)
                    .into_iter()
                    .filter_map(|r| self.item(&r.item_id).ok())
                    .map(|i| i.0)
                    .collect()
            }
            "mix" => self.mix(id),
            "artist" => {
                let key = plain(id);
                let mut albums = self.titles_of(&owner, "album");
                albums.retain(|t| plain(&t.artist) == key);
                albums.sort_by(|a, b| b.year.cmp(&a.year).then(a.sort_name.cmp(&b.sort_name)));
                albums
                    .iter()
                    .flat_map(|t| self.title_items(t))
                    .map(|i| i.0)
                    .collect()
            }
            "genre" => self
                .section_items(&owner, "music")
                .filter(|i| i.genre == id)
                .collect(),
            "tracks" => self.section_items(&owner, "music").take(QUEUE).collect(),
            "files" => ids(p.get("ids"), QUEUE)?
                .iter()
                .filter_map(|id| self.item(id).ok())
                .map(|i| i.0)
                .collect(),
            _ => return fail("invalidInput"),
        };
        let rows: Vec<Value> = items
            .iter()
            .filter_map(|i| self.places.visible(i).map(|e| (i, e)))
            .take(QUEUE)
            .map(|(i, e)| {
                let mut v = self.expose_file(i, &e);
                // How loud the file says it is, for the player.
                if self.app == "audio"
                    && let Some(d) = self
                        .ctx
                        .db
                        .media_details()
                        .file_id()
                        .find(i.file_id.clone())
                    && d.facts.contains("\"gain\"")
                {
                    v["gain"] = parse(&d.facts)["gain"].clone();
                }
                v
            })
            .collect();
        Ok(json!({ "items": rows }))
    }

    /// Editable tags of some files: the value they share, or `null` where they differ.
    fn tags(&self, p: &Doc) -> Res<Value> {
        keys(p, &["ids"])?;
        let mut shared: Option<Map<String, Value>> = None;
        let mut edited = false;
        for id in ids(p.get("ids"), 500)? {
            let (item, _) = self.item(&id)?;
            let Some(d) = self
                .ctx
                .db
                .media_details()
                .file_id()
                .find(item.file_id.clone())
            else {
                continue;
            };
            edited |= d.overrides != "{}";
            let identity = corrected(&d.identity, &d.overrides);
            let group = &identity["group"];
            let fields = [
                ("title", json!(item.title)),
                ("artist", json!(item.artist)),
                (
                    "albumArtist",
                    group.get("artist").cloned().unwrap_or(json!("")),
                ),
                ("album", group.get("name").cloned().unwrap_or(json!(""))),
                ("year", json!(item.year)),
                ("genre", json!(item.genre)),
                ("disc", json!(item.season)),
                ("number", json!(item.number)),
            ];
            match &mut shared {
                None => shared = Some(fields.into_iter().map(|(k, v)| (k.to_owned(), v)).collect()),
                Some(all) => {
                    for (k, v) in fields {
                        if all.get(k) != Some(&v) {
                            all.insert(k.into(), Value::Null);
                        }
                    }
                }
            }
        }
        Ok(json!({ "tags": shared.unwrap_or_default(), "edited": edited }))
    }

    // ---------- Lists ----------

    pub fn list(&self, id: &str) -> Res<MediaList> {
        self.ctx
            .db
            .media_lists()
            .id()
            .find(id.to_owned())
            .filter(|l| {
                l.owner_id == self.user_id && (l.kind == "playlist") == (self.app == "audio")
            })
            .ok_or_else(|| "notFound".into())
    }

    pub fn list_rows(&self, list: &MediaList) -> Vec<MediaListItem> {
        let mut rows: Vec<MediaListItem> = self
            .ctx
            .db
            .media_list_items()
            .list_id()
            .filter(list.id.as_str())
            .collect();
        rows.sort_by(|a, b| a.position.total_cmp(&b.position).then(a.id.cmp(&b.id)));
        rows
    }

    fn lists(&self) -> Vec<Value> {
        let mut lists: Vec<MediaList> = self
            .ctx
            .db
            .media_lists()
            .owner_id()
            .filter(self.user_id.as_str())
            .filter(|l| (l.kind == "playlist") == (self.app == "audio"))
            .collect();
        lists.sort_by(|a, b| locale_compare(&a.name, &b.name));
        lists
            .iter()
            .map(|l| {
                let count = self.ctx.db.media_list_items().list_id().filter(l.id.as_str()).count();
                json!({ "id": l.id, "kind": l.kind, "name": l.name, "description": l.description, "count": count, "updatedAt": l.updated_at, "revision": l.revision })
            })
            .collect()
    }

    /// The viewer's lists that hold a title.
    fn lists_with(&self, id: &str) -> Vec<String> {
        self.ctx
            .db
            .media_list_items()
            .item_id()
            .filter(id)
            .filter(|i| {
                self.ctx
                    .db
                    .media_lists()
                    .id()
                    .find(i.list_id.clone())
                    .is_some_and(|l| l.owner_id == self.user_id)
            })
            .map(|i| i.list_id)
            .collect()
    }

    fn list_detail(&self, p: &Doc) -> Res<Value> {
        keys(p, &["id"])?;
        let list = self.list(&opaque(p.get("id"))?)?;
        let mut duration = 0.0;
        let items: Vec<Value> = self
            .list_rows(&list)
            .iter()
            .filter_map(|r| {
                let mut v = if list.kind == "playlist" {
                    let (item, entry) = self.item(&r.item_id).ok()?;
                    duration += item.duration;
                    self.expose_file(&item, &entry)
                } else {
                    self.title_row(&self.title(&r.item_id).ok()?)
                };
                v["rowId"] = json!(r.id);
                Some(v)
            })
            .collect();
        Ok(json!({
            "id": list.id, "kind": list.kind, "name": list.name, "description": list.description,
            "updatedAt": list.updated_at, "revision": list.revision, "duration": duration, "items": items,
        }))
    }
}

/// Titles and files for global search.
pub fn media_search(
    ctx: &ReducerContext,
    user_id: &str,
    app: &str,
    s: &mut crate::global_search::Search,
) {
    let view = View::new(ctx, user_id, app);
    let group = if app == "videos" { "Videos" } else { "Audio" };
    let mut owners = vec![user_id.to_owned()];
    owners.extend(view.shared());
    for owner in owners {
        for t in ctx.db.media_titles().owner_id().filter(owner.as_str()) {
            if section_app(section_of(&t.kind)) != app {
                continue;
            }
            if !s.visit() {
                return;
            }
            if (s.matches(&t.name) || s.matches(&t.artist)) && view.shows(&t) {
                let mut detail = match t.kind.as_str() {
                    "movie" => "Movie",
                    "series" => "Series",
                    "album" => "Album",
                    "audiobook" => "Audiobook",
                    _ => "Podcast",
                }
                .to_owned();
                for part in [
                    t.artist.clone(),
                    if t.year > 0 {
                        t.year.to_string()
                    } else {
                        String::new()
                    },
                ] {
                    if !part.is_empty() {
                        detail = format!("{detail} · {part}");
                    }
                }
                s.found(
                    group,
                    t.id.clone(),
                    t.name.clone(),
                    detail,
                    format!("/{app}?title={}", t.id),
                    format!(
                        "/api/v1/{app}/titles/{}/art?size=small&v={}",
                        t.id, t.revision
                    ),
                );
            }
        }
        for i in ctx.db.media_items().owner_id().filter(owner.as_str()) {
            if section_app(&i.section) != app || i.section == "movies" {
                continue;
            }
            if !s.visit() {
                return;
            }
            if s.matches(&i.title) && view.places.visible(&i).is_some() {
                let (detail, href) = if i.section == "music" {
                    (
                        [i.artist.as_str(), i.album.as_str()]
                            .into_iter()
                            .filter(|x| !x.is_empty())
                            .collect::<Vec<_>>()
                            .join(" · "),
                        format!("/{app}?track={}", i.file_id),
                    )
                } else if app == "videos" {
                    ("Video".into(), format!("/{app}?play={}", i.file_id))
                } else {
                    ("Audio".into(), format!("/{app}?track={}", i.file_id))
                };
                s.found(
                    group,
                    i.file_id.clone(),
                    i.title.clone(),
                    detail,
                    href,
                    format!(
                        "/api/v1/{app}/items/{}/art?size=small&v={}",
                        i.file_id, i.signature
                    ),
                );
            }
        }
    }
}
