//! Finding media files in Files, and storing what the runtime read from them.

use std::collections::{BTreeSet, HashMap};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use spacetimedb::{ReducerContext, Table};

use super::place::{Place, Places, SECTIONS};
use super::{Doc, keys, opaque};
use crate::app_settings::app_enabled;
use crate::folders::name_parts;
use crate::tables::*;
use crate::{Res, fail, now, stringify};

/// Raise it when stored facts must be read again.
pub const INDEX_VERSION: u32 = 1;
const FACTS: usize = 128 * 1024;
const IDENTITY: usize = 64 * 1024;
const IMAGES: [&str; 4] = ["jpg", "jpeg", "png", "webp"];
const SUBTITLES: [&str; 4] = ["srt", "vtt", "ass", "ssa"];
const ART: [&str; 8] = [
    "poster",
    "folder",
    "cover",
    "front",
    "fanart",
    "backdrop",
    "background",
    "landscape",
];

pub fn mark(ctx: &ReducerContext, name: &str) -> String {
    ctx.db
        .media_marks()
        .name()
        .find(name.to_owned())
        .map(|m| m.value)
        .unwrap_or_default()
}

pub fn put_mark(ctx: &ReducerContext, name: &str, value: &str) {
    let next = MediaMark {
        name: name.into(),
        value: value.into(),
    };
    match ctx.db.media_marks().name().find(name.to_owned()) {
        Some(old) if old.value == value => {}
        Some(_) => {
            ctx.db.media_marks().name().update(next);
        }
        None => {
            ctx.db.media_marks().insert(next);
        }
    }
}

/// Files calls this for every file event: the next scan looks through the folders again.
pub fn touched(ctx: &ReducerContext) {
    put_mark(ctx, "dirty", "1");
}

/// How much a source is trusted; the owner's own edits come first.
pub fn rank(matched: &str) -> u8 {
    match matched {
        "manual" => 5,
        "online" => 4,
        "nfo" => 3,
        "tags" => 2,
        "name" => 1,
        _ => 0,
    }
}

/// Text for keys: lower case, letters and digits only, single spaces.
pub fn plain(value: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    let text: String = value
        .nfkd()
        .filter(|c| !unicode_normalization::char::is_combining_mark(*c))
        .flat_map(char::to_lowercase)
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect();
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let short: String = joined.chars().take(200).collect();
    if short.is_empty() {
        value.trim().to_lowercase().chars().take(200).collect()
    } else {
        short
    }
}

/// Sort order: without a leading article, and numbers in numeric order.
pub fn sort_text(value: &str) -> String {
    let text = plain(value);
    let text = ["the ", "a ", "an "]
        .iter()
        .find_map(|a| text.strip_prefix(a))
        .unwrap_or(&text)
        .to_owned();
    let mut out = String::new();
    let mut digits = String::new();
    for c in text.chars().chain(std::iter::once(' ')) {
        if c.is_ascii_digit() {
            digits.push(c);
            continue;
        }
        if !digits.is_empty() {
            out.push_str(&format!("{:0>8}", digits));
            digits.clear();
        }
        out.push(c);
    }
    out.trim_end().to_owned()
}

/// FNV-1a over the parts, as hex.
fn signature(parts: &[&str]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for part in parts {
        for byte in part.bytes().chain(std::iter::once(0)) {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x0100_0000_01b3);
        }
    }
    format!("{hash:016x}")
}

/// Files that describe media, listed once per folder and call.
struct Sidecars<'a> {
    ctx: &'a ReducerContext,
    folders: HashMap<String, Vec<FileEntry>>,
}

impl Sidecars<'_> {
    fn list(&mut self, owner_id: &str, folder_id: &str) -> &[FileEntry] {
        let ctx = self.ctx;
        self.folders.entry(folder_id.to_owned()).or_insert_with(|| {
            let window = crate::folder_window(&format!("{owner_id}/{folder_id}/"));
            ctx.db
                .file_entries()
                .list_key()
                .filter(crate::bounds(&window))
                .take(20_000)
                .filter(|e| {
                    let (_, ext) = name_parts(&e.name);
                    let ext = ext.as_str();
                    !e.trashed
                        && if e.kind == "folder" {
                            ["subs", "subtitles"].contains(&e.name.to_lowercase().as_str())
                        } else {
                            IMAGES.contains(&ext)
                                || SUBTITLES.contains(&ext)
                                || ext == "nfo"
                                || ext == "lrc"
                        }
                })
                .collect()
        })
    }

    /// The files that belong to one media file: `at` is how many folders up they sit, or -1 for
    /// a subtitles folder beside it.
    fn of(&mut self, entry: &FileEntry, place: &Place) -> Vec<(FileEntry, i32)> {
        let stem = name_parts(&entry.name).0.to_lowercase();
        let own = |name: &str| {
            let name = name.to_lowercase();
            name.strip_prefix(&stem)
                .is_some_and(|rest| rest.starts_with(['.', '-', '_', ' ']))
        };
        let shared = |name: &str| {
            let (name, ext) = name_parts(name);
            let name = name.to_lowercase();
            ext == "nfo" && ["movie", "tvshow", "season", "album"].contains(&name.as_str())
                || IMAGES.contains(&ext.as_str())
                    && (ART.contains(&name.as_str())
                        || name.starts_with("season") && name.ends_with("poster"))
        };
        let mut found = Vec::new();
        let mut folder = entry.parent_id.clone();
        for up in 0..=place.folders.len().min(4) {
            for e in self.list(&entry.owner_id, &folder).to_vec() {
                if e.kind == "folder" {
                    if up == 0 {
                        for s in self.list(&entry.owner_id, &e.id) {
                            let (_, ext) = name_parts(&s.name);
                            if SUBTITLES.contains(&ext.as_str())
                                && (own(&s.name)
                                    || SECTIONS[place.section.unwrap_or(0)].name == "movies")
                            {
                                found.push((s.clone(), -1));
                            }
                        }
                    }
                } else if up == 0 && own(&e.name) || shared(&e.name) && up < place.folders.len() {
                    found.push((e, up as i32));
                }
            }
            match self.ctx.db.file_entries().id().find(folder) {
                Some(f) if up < place.folders.len() => folder = f.parent_id,
                _ => break,
            }
        }
        found.truncate(100);
        found
    }
}

/// The signature of a placed file, and the job that indexes it.
fn job(entry: &FileEntry, place: &Place, sidecars: &[(FileEntry, i32)]) -> (String, Value) {
    let section = &SECTIONS[place.section.unwrap_or(0)];
    let folder = place.folders.join("/");
    let mut parts = vec![entry.blob_id.as_str(), &entry.name, section.name, &folder];
    for (s, _) in sidecars {
        parts.extend([s.id.as_str(), &s.blob_id, &s.name]);
    }
    let signature = signature(&parts);
    let list: Vec<Value> = sidecars
        .iter()
        .map(|(s, at)| json!({ "id": s.id, "name": s.name, "blobId": s.blob_id, "size": s.size, "at": at }))
        .collect();
    let doc = json!({
        "fileId": entry.id, "blobId": entry.blob_id, "name": entry.name, "size": entry.size,
        "modifiedAt": entry.modified_at, "app": section.app, "section": section.name,
        "folders": *place.folders, "signature": signature, "sidecars": list,
    });
    (signature, doc)
}

fn sections_on(ctx: &ReducerContext) -> [bool; SECTIONS.len()] {
    let (videos, audio) = (app_enabled(ctx, "videos"), app_enabled(ctx, "audio"));
    std::array::from_fn(|i| {
        if SECTIONS[i].app == "videos" {
            videos
        } else {
            audio
        }
    })
}

/// Where a pass is: every account's section folders in turn, each walked depth first. Only media
/// folders are read. A range over all of Files would be copied whole from the database at each
/// step, even for its first row.
#[derive(Default, Serialize, Deserialize)]
struct Walk {
    owner: String,
    /// The section being walked, and the one after it.
    section: usize,
    next: usize,
    /// The folders from the section's down to the current one.
    stack: Vec<Frame>,
}

#[derive(Serialize, Deserialize)]
struct Frame {
    folder: String,
    /// The `list_key` of the last entry taken.
    after: String,
    #[serde(skip)]
    entries: Option<std::vec::IntoIter<FileEntry>>,
}

impl Walk {
    fn enter(&mut self, folder: String) {
        self.stack.push(Frame {
            folder,
            after: String::new(),
            entries: None,
        });
    }

    /// The next entry in a section that is on, or none at the end of the pass.
    fn next(
        &mut self,
        ctx: &ReducerContext,
        places: &Places,
        on: &[bool; SECTIONS.len()],
    ) -> Option<FileEntry> {
        loop {
            let here = |folder: &str, section| places.folder(folder).section == Some(section);
            let Some(frame) = self.stack.last_mut() else {
                let root = places
                    .roots(&self.owner)
                    .iter()
                    .filter(|(_, index)| *index >= self.next && on[*index])
                    .min_by_key(|(_, index)| *index)
                    .cloned();
                if let Some((folder, index)) = root {
                    self.section = index;
                    self.next = index + 1;
                    self.enter(folder);
                } else {
                    let accounts = ctx.db.accounts();
                    let ids = accounts.iter().map(|a| a.id);
                    self.owner = ids.filter(|id| *id > self.owner).min()?;
                    self.next = 0;
                }
                continue;
            };
            if frame.entries.is_none() {
                // It may have moved away since the last call.
                if !here(&frame.folder, self.section) {
                    self.stack.pop();
                    continue;
                }
                let (first, end) =
                    crate::folder_window(&format!("{}/{}/", self.owner, frame.folder));
                let first = if frame.after.is_empty() {
                    first
                } else {
                    std::ops::Bound::Excluded(frame.after.clone())
                };
                let window = (first, end);
                let entries: Vec<FileEntry> = ctx
                    .db
                    .file_entries()
                    .list_key()
                    .filter(crate::bounds(&window))
                    .collect();
                frame.entries = Some(entries.into_iter());
            }
            let Some(entry) = frame.entries.as_mut().and_then(Iterator::next) else {
                self.stack.pop();
                continue;
            };
            frame.after = entry.list_key.clone();
            // A section's folder inside another's is walked on its own turn.
            if entry.kind == "folder"
                && here(&entry.id, self.section)
                && !places
                    .roots(&self.owner)
                    .iter()
                    .any(|(id, _)| *id == entry.id)
            {
                self.enter(entry.id.clone());
            }
            return Some(entry);
        }
    }
}

/// One bounded step through Files, one folder at a time, then through the index for files that
/// left. An idle instance answers at once: only a file event or `full` starts another pass.
pub fn scan(ctx: &ReducerContext, p: &Doc) -> Res<Value> {
    keys(p, &["jobs", "full"])?;
    let max = p
        .get("jobs")
        .and_then(Value::as_u64)
        .unwrap_or(50)
        .clamp(1, 200) as usize;
    let on = sections_on(ctx);
    let mut cursor = mark(ctx, "cursor");
    let mut sweep = mark(ctx, "sweep");
    if !on.contains(&true) {
        return Ok(json!({ "jobs": [], "done": true }));
    }
    let full = p.get("full").and_then(Value::as_bool).unwrap_or(false);
    if cursor.is_empty() && sweep.is_empty() {
        if !full && mark(ctx, "dirty").is_empty() {
            // The jobs of the last pass are done, or this would not be asked again.
            if mark(ctx, "scan") == "busy" {
                put_mark(ctx, "scan", "idle");
            }
            return Ok(json!({ "jobs": [], "done": true }));
        }
        // A change made from here on asks for another pass.
        put_mark(ctx, "dirty", "");
    } else if full {
        // This pass may be past what changed.
        put_mark(ctx, "dirty", "1");
    }
    let places = Places::new(ctx, "");
    let mut sidecars = Sidecars {
        ctx,
        folders: HashMap::new(),
    };
    let mut jobs: Vec<Value> = Vec::new();
    let mut steps = 0;
    if sweep.is_empty() {
        let mut walk: Walk = serde_json::from_str(&cursor).unwrap_or_default();
        while steps < 6000 && jobs.len() < max {
            let Some(entry) = walk.next(ctx, &places, &on) else {
                sweep = " ".into();
                break;
            };
            steps += 1;
            let Some(place) = places.of(&entry) else {
                continue;
            };
            let near = sidecars.of(&entry, &place);
            let (signature, doc) = job(&entry, &place, &near);
            match ctx.db.media_items().file_id().find(entry.id.clone()) {
                Some(item)
                    if item.owner_id == entry.owner_id
                        && item.signature == signature
                        && item.index_version >= INDEX_VERSION =>
                {
                    if !item.present {
                        let title_id = item.title_id.clone();
                        ctx.db.media_items().file_id().update(MediaItem {
                            present: true,
                            ..item
                        });
                        refresh_title(ctx, &title_id);
                    }
                }
                _ => jobs.push(doc),
            }
        }
        cursor = if sweep.is_empty() {
            serde_json::to_string(&walk).unwrap_or_default()
        } else {
            String::new()
        };
    }
    let mut done = false;
    if !sweep.is_empty() && jobs.len() < max {
        let range = (
            std::ops::Bound::Excluded(sweep.clone()),
            std::ops::Bound::Unbounded,
        );
        let batch: Vec<MediaItem> = ctx
            .db
            .media_items()
            .list_key()
            .filter(crate::bounds(&range))
            .take(2000)
            .collect();
        done = batch.len() < 2000;
        if let Some(last) = batch.last() {
            sweep = last.list_key.clone();
        }
        for item in batch {
            let entry = ctx.db.file_entries().id().find(item.file_id.clone());
            match entry {
                Some(e) if e.owner_id == item.owner_id && e.kind == "file" => {
                    let here = places
                        .of(&e)
                        .and_then(|p| p.section)
                        .is_some_and(|s| SECTIONS[s].name == item.section);
                    if item.present && !here {
                        let title_id = item.title_id.clone();
                        ctx.db.media_items().file_id().update(MediaItem {
                            present: false,
                            ..item
                        });
                        refresh_title(ctx, &title_id);
                    }
                }
                _ => forget(ctx, &item),
            }
        }
        if done {
            sweep.clear();
        }
    }
    put_mark(ctx, "cursor", &cursor);
    put_mark(ctx, "sweep", &sweep);
    put_mark(
        ctx,
        "scan",
        if done && jobs.is_empty() {
            "idle"
        } else {
            "busy"
        },
    );
    Ok(json!({ "jobs": jobs, "done": done }))
}

/// Removes everything about a file that is gone.
pub fn forget(ctx: &ReducerContext, item: &MediaItem) {
    ctx.db
        .media_details()
        .file_id()
        .delete(item.file_id.clone());
    for s in ctx
        .db
        .media_states()
        .file_id()
        .filter(item.file_id.as_str())
        .collect::<Vec<_>>()
    {
        ctx.db.media_states().id().delete(s.id);
    }
    unlist(ctx, &item.file_id);
    ctx.db.media_items().file_id().delete(item.file_id.clone());
    refresh_title(ctx, &item.title_id);
}

/// Takes a file or title out of every list.
fn unlist(ctx: &ReducerContext, id: &str) {
    for i in ctx
        .db
        .media_list_items()
        .item_id()
        .filter(id)
        .collect::<Vec<_>>()
    {
        ctx.db.media_list_items().id().delete(i.id);
    }
}

/// Counts a title's files again. A title that no file belongs to goes.
pub fn refresh_title(ctx: &ReducerContext, id: &str) {
    if id.is_empty() {
        return;
    }
    let Some(title) = ctx.db.media_titles().id().find(id.to_owned()) else {
        return;
    };
    let (mut any, mut items, mut duration, mut added) = (false, 0, 0.0, 0.0_f64);
    let mut first = String::new();
    let mut art = false;
    let embedded = title.poster.strip_prefix("embedded:").map(str::to_owned);
    for item in ctx.db.media_items().title_id().filter(id) {
        any = true;
        if item.present {
            items += 1;
            duration += item.duration;
            added = added.max(item.added_at);
            art |= embedded.as_deref() == Some(item.file_id.as_str());
            if first.is_empty() {
                first = item.file_id;
            }
        }
    }
    if !any {
        unlist(ctx, id);
        ctx.db.media_titles().id().delete(id.to_owned());
        return;
    }
    let poster = if embedded.is_some() && !art && !first.is_empty() {
        format!("embedded:{first}")
    } else {
        title.poster.clone()
    };
    if title.items == items
        && title.duration == duration
        && title.added_at == added
        && title.poster == poster
    {
        return;
    }
    ctx.db.media_titles().id().update(MediaTitle {
        items,
        duration,
        added_at: if items == 0 { title.added_at } else { added },
        poster,
        ..title
    });
}

fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
}

fn cut(value: &str, max: usize) -> String {
    value.chars().take(max).collect()
}

fn whole(v: &Value, key: &str) -> u32 {
    v.get(key)
        .and_then(Value::as_f64)
        .filter(|f| (0.0..4_000_000_000.0).contains(f))
        .map_or(0, |f| f as u32)
}

fn object(text: &str) -> Map<String, Value> {
    match serde_json::from_str(text) {
        Ok(Value::Object(m)) => m,
        _ => Map::new(),
    }
}

/// The identity with the owner's corrections over it; `group` merges by field.
pub fn corrected(identity: &str, overrides: &str) -> Value {
    let mut base = object(identity);
    for (key, value) in object(overrides) {
        match (key.as_str(), base.get_mut(&key), &value) {
            ("group", Some(Value::Object(group)), Value::Object(own)) => {
                for (k, v) in own {
                    group.insert(k.clone(), v.clone());
                }
            }
            _ => {
                base.insert(key, value);
            }
        }
    }
    Value::Object(base)
}

pub fn title_key(owner_id: &str, kind: &str, name: &str, artist: &str, year: u32) -> String {
    let last = if kind == "movie" || kind == "series" {
        if year == 0 {
            String::new()
        } else {
            year.to_string()
        }
    } else {
        plain(artist)
    };
    format!("{owner_id}/{kind}/{}/{last}", plain(name))
}

/// Fields a title keeps in `details`.
pub const DETAILS: [&str; 14] = [
    "overview",
    "tagline",
    "genres",
    "cast",
    "director",
    "studio",
    "certification",
    "rating",
    "released",
    "ids",
    "seasons",
    "narrator",
    "publisher",
    "originalName",
];

pub fn is_locked(title: &MediaTitle, field: &str) -> bool {
    title.locked.split(',').any(|f| f == field)
}

fn empty(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::String(s) => s.trim().is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::Object(o) => o.is_empty(),
        Value::Number(n) => n.as_f64() == Some(0.0),
        Value::Bool(_) => false,
    }
}

/// Fills a title from one source. Locked fields stay, and a weaker source only fills gaps.
pub fn fill_title(ctx: &ReducerContext, id: &str, info: &Value, source: &str) {
    let Some(title) = ctx.db.media_titles().id().find(id.to_owned()) else {
        return;
    };
    let stronger = rank(source) >= rank(&title.matched);
    let mut next = title.clone();
    let mut details = object(&title.details);
    for field in DETAILS {
        let Some(value) = info.get(field).filter(|v| !empty(v)) else {
            continue;
        };
        if is_locked(&title, field) || !stronger && details.get(field).is_some_and(|v| !empty(v)) {
            continue;
        }
        if field == "seasons"
            && let (Some(Value::Object(old)), Value::Object(new)) = (details.get_mut(field), value)
        {
            for (k, v) in new {
                // A poster beside the files stays before one from the internet.
                let mut next = v.clone();
                if let Some(own) = old.get(k).and_then(|o| o["poster"].as_str())
                    && own.starts_with("file:")
                    && next.is_object()
                {
                    next["poster"] = json!(own);
                }
                old.insert(k.clone(), next);
            }
            continue;
        }
        details.insert(field.into(), value.clone());
    }
    if source == "online" || info.get("online") == Some(&json!(true)) {
        let mut fields: Vec<Value> = details
            .get("onlineFields")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for field in DETAILS {
            if info
                .get(field)
                .is_some_and(|v| !empty(v) && details.get(field) == Some(v))
                && !fields.contains(&json!(field))
            {
                fields.push(json!(field));
            }
        }
        details.insert("onlineFields".into(), Value::Array(fields));
    }
    let text_of = stringify(&Value::Object(details));
    if text_of.len() <= IDENTITY {
        next.details = text_of;
    }
    let name = text(info, "name");
    if !name.is_empty() && !is_locked(&title, "name") && rank(source) > rank(&title.matched) {
        next.name = cut(name, 300);
        next.sort_name = sort_text(name);
    }
    let year = whole(info, "year");
    if year > 0
        && !is_locked(&title, "year")
        && (next.year == 0 || rank(source) > rank(&title.matched))
    {
        next.year = year;
    }
    for (field, slot) in [
        ("poster", &mut next.poster),
        ("backdrop", &mut next.backdrop),
    ] {
        let art = text(info, field);
        if art.is_empty() || is_locked(&title, field) {
            continue;
        }
        let order = |a: &str| match a.split(':').next() {
            Some("file") => 3,
            Some("embedded") => 2,
            Some("remote") => 1,
            _ => 0,
        };
        if order(art) > order(slot) || order(art) == order(slot) && order(art) != 2 {
            *slot = cut(art, 500);
        }
    }
    if rank(source) > rank(&title.matched) {
        next.matched = source.into();
    }
    if crate::row(&next) != crate::row(&title) {
        next.updated_at = now(ctx);
        next.revision += 1;
        ctx.db.media_titles().id().update(next);
    }
}

/// Puts an item in the title its identity names, creating it when it is the first.
fn join_title(ctx: &ReducerContext, item: &MediaItem, identity: &Value, source: &str) -> String {
    let group = &identity["group"];
    let (kind, name) = (text(group, "kind"), text(group, "name"));
    if name.is_empty() || !["movie", "series", "album", "audiobook", "podcast"].contains(&kind) {
        return String::new();
    }
    let (artist, year) = (text(group, "artist"), whole(group, "year"));
    let key = title_key(&item.owner_id, kind, name, artist, year);
    let id = match ctx.db.media_titles().key().find(key.clone()) {
        Some(title) => title.id,
        None => {
            // The only file of a title that now goes by another name takes the title with it.
            let old = ctx
                .db
                .media_titles()
                .id()
                .find(item.title_id.clone())
                .filter(|t| {
                    t.kind == kind
                        && ctx
                            .db
                            .media_items()
                            .title_id()
                            .filter(t.id.as_str())
                            .all(|i| i.file_id == item.file_id)
                });
            match old {
                Some(old) => {
                    rename_title(ctx, old, &key, name, artist, year);
                    item.title_id.clone()
                }
                None => {
                    let id = super::new_id(ctx);
                    ctx.db.media_titles().insert(MediaTitle {
                        id: id.clone(),
                        owner_id: item.owner_id.clone(),
                        key,
                        kind: kind.into(),
                        name: cut(name, 300),
                        sort_name: sort_text(name),
                        artist: cut(artist, 300),
                        year,
                        details: "{}".into(),
                        poster: String::new(),
                        backdrop: String::new(),
                        matched: source.into(),
                        locked: String::new(),
                        online: String::new(),
                        checked_at: 0.0,
                        items: 0,
                        duration: 0.0,
                        added_at: item.added_at,
                        updated_at: now(ctx),
                        revision: 1,
                    });
                    id
                }
            }
        }
    };
    let mut info = identity.get("info").cloned().unwrap_or_else(|| json!({}));
    if let Value::Object(info) = &mut info {
        for field in ["poster", "backdrop"] {
            if let Some(v) = identity.get(field) {
                info.insert(field.into(), v.clone());
            }
        }
        if year > 0 {
            info.insert("year".into(), json!(year));
        }
        info.insert("name".into(), json!(name));
    }
    fill_title(ctx, &id, &info, source);
    id
}

pub fn rename_title(
    ctx: &ReducerContext,
    title: MediaTitle,
    key: &str,
    name: &str,
    artist: &str,
    year: u32,
) {
    let named = !is_locked(&title, "name");
    ctx.db.media_titles().id().update(MediaTitle {
        key: key.into(),
        name: if named { cut(name, 300) } else { title.name },
        sort_name: if named {
            sort_text(name)
        } else {
            title.sort_name
        },
        artist: cut(artist, 300),
        year: if year > 0 { year } else { title.year },
        // Another name is another online match.
        online: String::new(),
        checked_at: 0.0,
        updated_at: now(ctx),
        revision: title.revision + 1,
        ..title
    });
}

/// Writes an item's columns from its details, and moves it to the title they name.
pub fn apply(ctx: &ReducerContext, item: MediaItem, detail: &MediaDetail) {
    let identity = corrected(&detail.identity, &detail.overrides);
    let facts: Value = serde_json::from_str(&detail.facts).unwrap_or(Value::Null);
    let manual = object(&detail.overrides).contains_key("group");
    let matched = if manual {
        "manual"
    } else {
        text(&identity, "matched")
    };
    let group = &identity["group"];
    let title = text(&identity, "title");
    let number = |own: &str, other: &str| match whole(&identity, own) {
        0 => whole(group, other),
        n => n,
    };
    let old_title = item.title_id.clone();
    let mut next = MediaItem {
        title: cut(title, 300),
        artist: cut(text(&identity, "artist"), 300),
        album: if ["album", "podcast", "audiobook"].contains(&text(group, "kind")) {
            cut(text(group, "name"), 300)
        } else {
            String::new()
        },
        genre: cut(text(&identity, "genre"), 100),
        year: number("year", "year"),
        season: whole(&identity, "season"),
        number: whole(&identity, "number"),
        duration: facts["duration"].as_f64().unwrap_or(0.0).max(0.0),
        width: whole(&facts, "width"),
        height: whole(&facts, "height"),
        container: cut(text(&facts, "container"), 40),
        video: cut(text(&facts["video"], "codec"), 40),
        audio: cut(text(&facts["audio"][0], "codec"), 40),
        matched: matched.into(),
        list_key: format!(
            "{}/{}/{}/{}",
            item.owner_id,
            item.section,
            sort_text(title),
            item.file_id
        ),
        revision: item.revision + 1,
        ..item
    };
    next.title_id = join_title(ctx, &next, &identity, matched);
    let title_id = next.title_id.clone();
    if ctx
        .db
        .media_items()
        .file_id()
        .find(next.file_id.clone())
        .is_some()
    {
        ctx.db.media_items().file_id().update(next);
    } else {
        ctx.db.media_items().insert(next);
    }
    refresh_title(ctx, &title_id);
    if old_title != title_id {
        refresh_title(ctx, &old_title);
    }
}

/// Stores one indexed file, unless it changed or moved since the job was made.
pub fn store(ctx: &ReducerContext, p: &Doc) -> Res<Value> {
    keys(
        p,
        &[
            "fileId",
            "blobId",
            "signature",
            "facts",
            "identity",
            "error",
        ],
    )?;
    let file_id = opaque(p.get("fileId"))?;
    let skipped = Ok(json!({ "stored": false }));
    let Some(entry) = ctx.db.file_entries().id().find(file_id) else {
        return skipped;
    };
    let places = Places::new(ctx, "");
    let Some(place) = places.of(&entry) else {
        return skipped;
    };
    let near = Sidecars {
        ctx,
        folders: HashMap::new(),
    }
    .of(&entry, &place);
    let (signature, _) = job(&entry, &place, &near);
    if p.get("signature").and_then(Value::as_str) != Some(signature.as_str())
        || p.get("blobId").and_then(Value::as_str) != Some(entry.blob_id.as_str())
    {
        return skipped;
    }
    let part = |key: &str, max: usize| -> Res<String> {
        match p.get(key) {
            Some(v @ Value::Object(_)) => {
                let text = stringify(v);
                if text.len() > max {
                    return fail("operationTooLarge");
                }
                Ok(text)
            }
            _ => fail("invalidInput"),
        }
    };
    let (facts, identity) = (part("facts", FACTS)?, part("identity", IDENTITY)?);
    let error: String = p
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .chars()
        .take(200)
        .collect();
    let at = now(ctx);
    let old = ctx.db.media_items().file_id().find(entry.id.clone());
    if let Some(old) = &old
        && old.owner_id != entry.owner_id
    {
        forget(ctx, old);
    }
    let old = old.filter(|o| o.owner_id == entry.owner_id);
    let overrides = ctx
        .db
        .media_details()
        .file_id()
        .find(entry.id.clone())
        .map(|d| d.overrides)
        .unwrap_or_else(|| "{}".into());
    let detail = MediaDetail {
        file_id: entry.id.clone(),
        facts,
        identity,
        overrides,
    };
    if ctx
        .db
        .media_details()
        .file_id()
        .find(entry.id.clone())
        .is_some()
    {
        ctx.db.media_details().file_id().update(detail.clone());
    } else {
        ctx.db.media_details().insert(detail.clone());
    }
    let first = old.is_none();
    let base = old.unwrap_or_else(|| MediaItem {
        file_id: entry.id.clone(),
        owner_id: entry.owner_id.clone(),
        title_id: String::new(),
        list_key: String::new(),
        blob_id: String::new(),
        section: String::new(),
        folder: String::new(),
        title: String::new(),
        artist: String::new(),
        album: String::new(),
        genre: String::new(),
        year: 0,
        season: 0,
        number: 0,
        duration: 0.0,
        width: 0,
        height: 0,
        container: String::new(),
        video: String::new(),
        audio: String::new(),
        matched: String::new(),
        error: String::new(),
        present: true,
        added_at: at,
        indexed_at: at,
        index_version: INDEX_VERSION,
        signature: String::new(),
        revision: 0,
    });
    let section = &SECTIONS[place.section.unwrap_or(0)];
    apply(
        ctx,
        MediaItem {
            blob_id: entry.blob_id.clone(),
            section: section.name.into(),
            folder: place.folders.join("/"),
            error,
            present: true,
            indexed_at: at,
            index_version: INDEX_VERSION,
            signature,
            ..base
        },
        &detail,
    );
    // A new episode of a series that was found online is looked up at the next round.
    if first
        && let Some(item) = ctx.db.media_items().file_id().find(entry.id.clone())
        && let Some(title) = ctx.db.media_titles().id().find(item.title_id)
        && title.kind == "series"
        && title.online == "found"
    {
        ctx.db.media_titles().id().update(MediaTitle {
            checked_at: 0.0,
            ..title
        });
    }
    // Phones that saw this video in Photos learn that it left.
    if first && section.app == "videos" {
        crate::photo_sync::touch_asset(ctx, &entry.id);
    }
    Ok(json!({ "stored": true }))
}

/// Titles to look up online, oldest check first; found ones are refreshed after `older`.
pub fn unchecked(ctx: &ReducerContext, p: &Doc) -> Res<Value> {
    keys(p, &["kinds", "before", "limit"])?;
    let before = p.get("before").and_then(Value::as_f64).unwrap_or(0.0);
    let limit = p
        .get("limit")
        .and_then(Value::as_u64)
        .unwrap_or(20)
        .clamp(1, 100) as usize;
    let kinds: Vec<&str> = p
        .get("kinds")
        .and_then(Value::as_array)
        .map(|l| l.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let mut found: Vec<MediaTitle> = ctx
        .db
        .media_titles()
        .iter()
        .filter(|t| t.items > 0 && kinds.contains(&t.kind.as_str()) && t.checked_at < before)
        .collect();
    found.sort_by(|a, b| a.checked_at.total_cmp(&b.checked_at));
    found.truncate(limit);
    let titles: Vec<Value> = found
        .iter()
        .map(|t| {
            let seasons: BTreeSet<u32> = ctx.db.media_items().title_id().filter(t.id.as_str()).filter(|i| i.present).map(|i| i.season).collect();
            json!({ "id": t.id, "kind": t.kind, "name": t.name, "artist": t.artist, "year": t.year, "revision": t.revision, "matched": t.matched, "seasons": seasons, "ids": object(&t.details).get("ids").cloned().unwrap_or(json!({})) })
        })
        .collect();
    Ok(json!({ "titles": titles }))
}

/// Stores an online answer: `info` for the title and `episodes` for its files.
pub fn enrich(ctx: &ReducerContext, p: &Doc) -> Res<Value> {
    keys(p, &["id", "result", "info", "episodes"])?;
    let id = opaque(p.get("id"))?;
    let result = p.get("result").and_then(Value::as_str).unwrap_or_default();
    if !["found", "missing", "failed"].contains(&result) {
        return fail("invalidInput");
    }
    if ctx.db.media_titles().id().find(id.clone()).is_none() {
        return Ok(json!({ "stored": false }));
    }
    if result == "found"
        && let Some(info) = p.get("info")
    {
        if stringify(info).len() > IDENTITY {
            return fail("operationTooLarge");
        }
        fill_title(ctx, &id, info, "online");
        for e in p
            .get("episodes")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let (season, number) = (whole(e, "season"), whole(e, "number"));
            for item in ctx
                .db
                .media_items()
                .title_id()
                .filter(id.as_str())
                .collect::<Vec<_>>()
            {
                if item.season != season || item.number != number || number == 0 {
                    continue;
                }
                let Some(detail) = ctx.db.media_details().file_id().find(item.file_id.clone())
                else {
                    continue;
                };
                let mut identity = object(&detail.identity);
                for field in ["overview", "released", "still"] {
                    if let Some(v) = e.get(field).filter(|v| !empty(v))
                        && identity.get(field).is_none_or(|old| {
                            empty(old) || identity.get("matched") != Some(&json!("nfo"))
                        })
                    {
                        identity.insert(field.into(), v.clone());
                    }
                }
                if identity.get("matched") != Some(&json!("nfo")) && !text(e, "title").is_empty() {
                    identity.insert("title".into(), e["title"].clone());
                }
                let detail = MediaDetail {
                    identity: stringify(&Value::Object(identity)),
                    ..detail
                };
                ctx.db.media_details().file_id().update(detail.clone());
                apply(ctx, item, &detail);
            }
        }
    }
    if let Some(title) = ctx.db.media_titles().id().find(id) {
        ctx.db.media_titles().id().update(MediaTitle {
            online: result.into(),
            checked_at: now(ctx),
            ..title
        });
    }
    Ok(json!({ "stored": true }))
}

/// Drops online descriptions not confirmed since `before`: the provider allows keeping them for
/// a limited time only. The titles and files keep what the files themselves say.
pub fn expire(ctx: &ReducerContext, p: &Doc) -> Res<Value> {
    keys(p, &["before"])?;
    let before = p.get("before").and_then(Value::as_f64).unwrap_or(0.0);
    let old: Vec<MediaTitle> = ctx
        .db
        .media_titles()
        .iter()
        .filter(|t| t.checked_at > 0.0 && t.checked_at < before)
        .filter(|t| object(&t.details).contains_key("onlineFields"))
        .take(200)
        .collect();
    let count = old.len();
    for title in old {
        let mut details = object(&title.details);
        if let Some(Value::Array(fields)) = details.remove("onlineFields") {
            for field in fields.iter().filter_map(Value::as_str) {
                if !is_locked(&title, field) {
                    details.remove(field);
                }
            }
        }
        let own = |art: &str| {
            if art.starts_with("remote:") {
                String::new()
            } else {
                art.to_owned()
            }
        };
        let items: Vec<MediaItem> = ctx
            .db
            .media_items()
            .title_id()
            .filter(title.id.as_str())
            .collect();
        for item in items {
            // Read the file again for its own title and text.
            ctx.db.media_items().file_id().update(MediaItem {
                index_version: 0,
                ..item
            });
        }
        ctx.db.media_titles().id().update(MediaTitle {
            details: stringify(&Value::Object(details)),
            poster: own(&title.poster),
            backdrop: own(&title.backdrop),
            matched: if title.matched == "online" {
                "name".into()
            } else {
                title.matched.clone()
            },
            online: String::new(),
            checked_at: 0.0,
            updated_at: now(ctx),
            revision: title.revision + 1,
            ..title
        });
    }
    if count > 0 {
        touched(ctx);
    }
    Ok(json!({ "expired": count }))
}
