//! Changes: progress, lists, and the owner's corrections to titles and tags.

use std::collections::{HashMap, HashSet};

use serde_json::{Map, Value, json};
use spacetimedb::Table;

use super::index::{
    DETAILS, apply, corrected, fill_title, is_locked, refresh_title, rename_title, sort_text,
    title_key,
};
use super::read::View;
use super::{Doc, ids, keys, new_id, number, opaque, text};
use crate::tables::*;
use crate::{Res, fail, now, stringify};

const LISTS: usize = 500;
const LIST_ITEMS: usize = 10_000;
/// The share of a file after which it counts as watched.
const WATCHED: f64 = 0.9;

pub fn change(view: &View, operation: &str, p: &Doc) -> Res<Value> {
    match operation {
        "saveState" => save_state(view, p),
        "setWatched" => set_watched(view, p),
        "saveList" => save_list(view, p),
        "deleteList" => delete_list(view, p),
        "addToList" => add_to_list(view, p),
        "removeFromList" => remove_from_list(view, p),
        "moveInList" => move_in_list(view, p),
        "watchlist" => watchlist(view, p),
        "editTitle" => edit_title(view, p),
        "identify" => identify(view, p),
        "editTags" => edit_tags(view, p),
        "resetEdits" => reset_edits(view, p),
        _ => fail("notFound"),
    }
}

fn put_state(view: &View, next: MediaState) {
    let table = view.ctx.db.media_states();
    if table.id().find(next.id.clone()).is_some() {
        table.id().update(next);
    } else {
        table.insert(next);
    }
}

fn state_of(view: &View, file_id: &str) -> Option<MediaState> {
    view.ctx
        .db
        .media_states()
        .id()
        .find(format!("{}/{file_id}", view.user_id))
}

/// Saves where playback is. The most recent playback wins: an older report changes nothing.
fn save_state(view: &View, p: &Doc) -> Res<Value> {
    keys(
        p,
        &["id", "position", "duration", "at", "startedAt", "device"],
    )?;
    let (item, _) = view.item(&opaque(p.get("id"))?)?;
    let position = number(p.get("position"), 1e7)?;
    let duration = match number(p.get("duration"), 1e7)? {
        0.0 => item.duration,
        d => d,
    };
    let at = match number(p.get("at"), 1e16)? {
        0.0 => now(view.ctx),
        at => at.min(now(view.ctx)),
    };
    let started = number(p.get("startedAt"), 1e16)?;
    let old = state_of(view, &item.file_id);
    if old.as_ref().is_some_and(|o| o.played_at > at) {
        return Ok(json!({ "saved": false, "state": View::expose_state(old.as_ref()) }));
    }
    let ended = duration > 0.0 && position >= duration * WATCHED;
    let finished = old.as_ref().is_some_and(|o| o.finished);
    // One playback counts once, however often it reports after the mark.
    let counted = old
        .as_ref()
        .is_some_and(|o| o.finished && o.position == 0.0 && o.played_at >= started);
    let spoken = item.section != "music";
    let next = MediaState {
        id: format!("{}/{}", view.user_id, item.file_id),
        user_id: view.user_id.clone(),
        file_id: item.file_id.clone(),
        // The first seconds are not worth resuming, and a song starts from the beginning.
        position: if ended || !spoken || position < 5.0 {
            0.0
        } else {
            position
        },
        duration,
        finished: finished || ended,
        plays: old.as_ref().map_or(0, |o| o.plays) + u32::from(ended && !counted),
        played_at: at,
        device: text(p.get("device"), 100)?,
        revision: old.as_ref().map_or(0, |o| o.revision) + 1,
    };
    put_state(view, next.clone());
    Ok(json!({ "saved": true, "state": View::expose_state(Some(&next)) }))
}

fn set_watched(view: &View, p: &Doc) -> Res<Value> {
    keys(p, &["ids", "titleId", "season", "watched"])?;
    let Some(watched) = p.get("watched").and_then(Value::as_bool) else {
        return fail("invalidInput");
    };
    let items: Vec<MediaItem> = if p.contains_key("titleId") {
        let title = view.title(&opaque(p.get("titleId"))?)?;
        let season = p.get("season").and_then(Value::as_u64).map(|s| s as u32);
        view.title_items(&title)
            .into_iter()
            .map(|i| i.0)
            .filter(|i| season.is_none_or(|s| i.season == s))
            .collect()
    } else {
        ids(p.get("ids"), 1000)?
            .iter()
            .map(|id| view.item(id).map(|i| i.0))
            .collect::<Res<_>>()?
    };
    let at = now(view.ctx);
    for item in &items {
        let old = state_of(view, &item.file_id);
        if !watched {
            if let Some(old) = old {
                view.ctx.db.media_states().id().delete(old.id);
            }
            continue;
        }
        put_state(
            view,
            MediaState {
                id: format!("{}/{}", view.user_id, item.file_id),
                user_id: view.user_id.clone(),
                file_id: item.file_id.clone(),
                position: 0.0,
                duration: item.duration,
                finished: true,
                plays: old.as_ref().map_or(0, |o| o.plays).max(1),
                played_at: old.as_ref().map_or(at, |o| o.played_at),
                device: old.as_ref().map_or(String::new(), |o| o.device.clone()),
                revision: old.as_ref().map_or(0, |o| o.revision) + 1,
            },
        );
    }
    Ok(json!({ "changed": items.len() }))
}

// ---------- Lists ----------

fn own_lists(view: &View) -> Vec<MediaList> {
    view.ctx
        .db
        .media_lists()
        .owner_id()
        .filter(view.user_id.as_str())
        .collect()
}

fn insert_list(view: &View, kind: &str, name: &str, description: String) -> Res<MediaList> {
    if own_lists(view).len() >= LISTS {
        return fail("operationTooLarge");
    }
    let at = now(view.ctx);
    Ok(view.ctx.db.media_lists().insert(MediaList {
        id: new_id(view.ctx),
        owner_id: view.user_id.clone(),
        kind: kind.into(),
        name: name.into(),
        description,
        created_at: at,
        updated_at: at,
        revision: 1,
    }))
}

fn list_name(value: Option<&Value>) -> Res<String> {
    let name = text(value, 200)?;
    if name.is_empty() || name.contains('\n') {
        return fail("invalidName");
    }
    Ok(name)
}

fn save_list(view: &View, p: &Doc) -> Res<Value> {
    keys(p, &["id", "name", "description", "revision", "ids"])?;
    let name = list_name(p.get("name"))?;
    let description = text(p.get("description"), 2000)?;
    let list = if p.contains_key("id") {
        let list = view.list(&opaque(p.get("id"))?)?;
        if list.kind == "watchlist" {
            return fail("forbidden");
        }
        if p.get("revision").and_then(Value::as_u64) != Some(u64::from(list.revision)) {
            return fail("conflict");
        }
        view.ctx.db.media_lists().id().update(MediaList {
            name,
            description,
            updated_at: now(view.ctx),
            revision: list.revision + 1,
            ..list
        })
    } else {
        let kind = if view.app == "audio" {
            "playlist"
        } else {
            "collection"
        };
        insert_list(view, kind, &name, description)?
    };
    if p.contains_key("ids") {
        add(view, &list, &ids(p.get("ids"), 5000)?)?;
    }
    view.read(
        "list",
        &json!({ "id": list.id })
            .as_object()
            .cloned()
            .unwrap_or_default(),
    )
}

fn delete_list(view: &View, p: &Doc) -> Res<Value> {
    keys(p, &["id", "revision"])?;
    let list = view.list(&opaque(p.get("id"))?)?;
    if list.kind == "watchlist" {
        return fail("forbidden");
    }
    if p.get("revision").and_then(Value::as_u64) != Some(u64::from(list.revision)) {
        return fail("conflict");
    }
    for row in view.list_rows(&list) {
        view.ctx.db.media_list_items().id().delete(row.id);
    }
    view.ctx.db.media_lists().id().delete(list.id);
    Ok(json!({ "deleted": true }))
}

fn changed(view: &View, list: &MediaList) -> Value {
    let list = view.ctx.db.media_lists().id().update(MediaList {
        updated_at: now(view.ctx),
        revision: list.revision + 1,
        ..list.clone()
    });
    json!({ "id": list.id, "revision": list.revision, "count": view.list_rows(&list).len() })
}

/// Appends files to a playlist, or titles to a collection (a title is in it once).
fn add(view: &View, list: &MediaList, wanted: &[String]) -> Res<()> {
    let rows = view.list_rows(list);
    if rows.len() + wanted.len() > LIST_ITEMS {
        return fail("operationTooLarge");
    }
    let held: HashSet<&str> = rows.iter().map(|r| r.item_id.as_str()).collect();
    let mut position = rows.last().map_or(0.0, |r| r.position);
    for id in wanted {
        if list.kind == "playlist" {
            view.item(id)?;
        } else {
            view.title(id)?;
            if held.contains(id.as_str()) {
                continue;
            }
        }
        position += 1024.0;
        view.ctx.db.media_list_items().insert(MediaListItem {
            id: new_id(view.ctx),
            list_id: list.id.clone(),
            item_id: id.clone(),
            position,
            added_at: now(view.ctx),
        });
    }
    Ok(())
}

fn add_to_list(view: &View, p: &Doc) -> Res<Value> {
    keys(p, &["id", "ids"])?;
    let list = view.list(&opaque(p.get("id"))?)?;
    add(view, &list, &ids(p.get("ids"), 5000)?)?;
    Ok(changed(view, &list))
}

fn remove_from_list(view: &View, p: &Doc) -> Res<Value> {
    keys(p, &["id", "rowIds"])?;
    let list = view.list(&opaque(p.get("id"))?)?;
    let gone = ids(p.get("rowIds"), 5000)?;
    for row in view.list_rows(&list) {
        if gone.contains(&row.id) {
            view.ctx.db.media_list_items().id().delete(row.id);
        }
    }
    Ok(changed(view, &list))
}

/// Puts a row before another one, or last.
fn move_in_list(view: &View, p: &Doc) -> Res<Value> {
    keys(p, &["id", "rowId", "before"])?;
    let list = view.list(&opaque(p.get("id"))?)?;
    let mut rows = view.list_rows(&list);
    let id = opaque(p.get("rowId"))?;
    let Some(from) = rows.iter().position(|r| r.id == id) else {
        return fail("notFound");
    };
    let row = rows.remove(from);
    let to = match p.get("before") {
        None | Some(Value::Null) => rows.len(),
        v => {
            let before = opaque(v)?;
            rows.iter().position(|r| r.id == before).ok_or("notFound")?
        }
    };
    let low = to.checked_sub(1).map_or(0.0, |i| rows[i].position);
    let high = rows.get(to).map_or(low + 2048.0, |r| r.position);
    let middle = (low + high) / 2.0;
    if middle > low && middle < high {
        view.ctx.db.media_list_items().id().update(MediaListItem {
            position: middle,
            ..row
        });
    } else {
        // No room left between the two: number them all again.
        rows.insert(to, row);
        for (i, r) in rows.into_iter().enumerate() {
            view.ctx.db.media_list_items().id().update(MediaListItem {
                position: (i + 1) as f64 * 1024.0,
                ..r
            });
        }
    }
    Ok(changed(view, &list))
}

/// Adds a title to the viewer's one watchlist, or takes it out.
fn watchlist(view: &View, p: &Doc) -> Res<Value> {
    keys(p, &["titleId", "listed"])?;
    if view.app != "videos" {
        return fail("notFound");
    }
    let title = view.title(&opaque(p.get("titleId"))?)?;
    let listed = p.get("listed").and_then(Value::as_bool) == Some(true);
    let list = match own_lists(view).into_iter().find(|l| l.kind == "watchlist") {
        Some(list) => list,
        None if !listed => return Ok(json!({ "listed": false })),
        None => insert_list(view, "watchlist", "Watchlist", String::new())?,
    };
    if listed {
        add(view, &list, &[title.id])?;
    } else {
        for row in view.list_rows(&list) {
            if row.item_id == title.id {
                view.ctx.db.media_list_items().id().delete(row.id);
            }
        }
    }
    let mut v = changed(view, &list);
    v["listed"] = json!(listed);
    Ok(v)
}

// ---------- Corrections ----------

fn own_title(view: &View, id: Option<&Value>) -> Res<MediaTitle> {
    let title = view.title(&opaque(id)?)?;
    if title.owner_id != view.user_id {
        return fail("forbidden");
    }
    Ok(title)
}

fn own_item(view: &View, id: &str) -> Res<MediaItem> {
    let (item, _) = view.item(id)?;
    if item.owner_id != view.user_id {
        return fail("forbidden");
    }
    Ok(item)
}

/// Edits how a title is described. An edited field keeps its value whatever is found later;
/// `unlock` lists fields to give back.
fn edit_title(view: &View, p: &Doc) -> Res<Value> {
    keys(p, &["id", "revision", "fields", "unlock"])?;
    let title = own_title(view, p.get("id"))?;
    if p.get("revision").and_then(Value::as_u64) != Some(u64::from(title.revision)) {
        return fail("conflict");
    }
    let empty = Map::new();
    let fields = p.get("fields").and_then(Value::as_object).unwrap_or(&empty);
    let mut details: Map<String, Value> = serde_json::from_str(&title.details).unwrap_or_default();
    let mut locked: Vec<String> = title
        .locked
        .split(',')
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    let mut next = title.clone();
    for (field, value) in fields {
        match field.as_str() {
            "name" => {
                next.name = list_name(Some(value))?;
                next.sort_name = sort_text(&next.name);
            }
            "year" => next.year = number(Some(value), 9999.0)? as u32,
            "poster" | "backdrop" => {
                let id = text(Some(value), 60)?;
                let art = if id.is_empty() {
                    String::new()
                } else {
                    crate::opaque_id(&id)?;
                    let e = view
                        .ctx
                        .db
                        .file_entries()
                        .id()
                        .find(id)
                        .filter(|e| {
                            e.owner_id == view.user_id
                                && e.kind == "file"
                                && crate::folders::photo_kind(&e.media_type, &e.name)
                                    == Some("image")
                                && crate::files::access(
                                    view.ctx,
                                    e,
                                    &view.user_id,
                                    crate::files::Unlock::Nobody,
                                )
                                .is_some()
                        })
                        .ok_or("notFound")?;
                    format!("file:{}", e.id)
                };
                if field == "poster" {
                    next.poster = art;
                } else {
                    next.backdrop = art;
                }
            }
            "genres" => {
                let list = value
                    .as_array()
                    .filter(|l| l.len() <= 20)
                    .ok_or("invalidInput")?;
                let list: Vec<String> = list
                    .iter()
                    .map(|g| text(Some(g), 100))
                    .collect::<Res<_>>()?;
                details.insert(field.clone(), json!(list));
            }
            "overview" => {
                details.insert(field.clone(), json!(text(Some(value), 10_000)?));
            }
            "tagline" | "director" | "studio" | "certification" | "narrator" | "publisher"
            | "released" => {
                details.insert(field.clone(), json!(text(Some(value), 500)?));
            }
            _ => return fail("invalidInput"),
        }
        if !locked.contains(field) {
            locked.push(field.clone());
        }
    }
    let freed: Vec<&str> = p
        .get("unlock")
        .and_then(Value::as_array)
        .map(|l| l.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    locked.retain(|l| !freed.contains(&l.as_str()));
    next.locked = locked.join(",");
    next.details = stringify(&Value::Object(details));
    next.updated_at = now(view.ctx);
    next.revision += 1;
    let id = next.id.clone();
    view.ctx.db.media_titles().id().update(next);
    view.read(
        "title",
        &json!({ "id": id }).as_object().cloned().unwrap_or_default(),
    )
}

/// Applies `edit` to the corrections of some files, then puts them in the titles they now name.
/// A title whose files all move together keeps its ID, and with it lists and edits.
fn correct(
    view: &View,
    items: Vec<MediaItem>,
    edit: impl Fn(&MediaItem, &mut Map<String, Value>),
) -> Res<Vec<String>> {
    let ctx = view.ctx;
    let mut changed: Vec<(MediaItem, MediaDetail)> = Vec::new();
    for item in items {
        let Some(detail) = ctx.db.media_details().file_id().find(item.file_id.clone()) else {
            return fail("conflict");
        };
        let mut overrides: Map<String, Value> =
            serde_json::from_str(&detail.overrides).unwrap_or_default();
        edit(&item, &mut overrides);
        let text = stringify(&Value::Object(overrides));
        if text.len() > 32 * 1024 {
            return fail("operationTooLarge");
        }
        let detail = MediaDetail {
            overrides: text,
            ..detail
        };
        ctx.db.media_details().file_id().update(detail.clone());
        changed.push((item, detail));
    }
    let mut by_title: HashMap<&str, Vec<(&MediaItem, Value)>> = HashMap::new();
    for (item, detail) in &changed {
        by_title.entry(&item.title_id).or_default().push((
            item,
            corrected(&detail.identity, &detail.overrides)["group"].clone(),
        ));
    }
    for (title_id, group) in by_title {
        let Some(title) = ctx.db.media_titles().id().find(title_id.to_owned()) else {
            continue;
        };
        let part = |g: &Value, k: &str| g[k].as_str().unwrap_or_default().trim().to_owned();
        let key_of = |g: &Value| {
            title_key(
                &title.owner_id,
                &part(g, "kind"),
                &part(g, "name"),
                &part(g, "artist"),
                g["year"].as_f64().unwrap_or(0.0) as u32,
            )
        };
        let first = &group[0].1;
        let key = key_of(first);
        let whole = ctx
            .db
            .media_items()
            .title_id()
            .filter(title_id)
            .all(|i| group.iter().any(|(g, _)| g.file_id == i.file_id));
        if whole
            && key != title.key
            && part(first, "kind") == title.kind
            && !part(first, "name").is_empty()
            && group.iter().all(|(_, g)| key_of(g) == key)
            && ctx.db.media_titles().key().find(key.clone()).is_none()
        {
            let year = first["year"].as_f64().unwrap_or(0.0) as u32;
            rename_title(
                ctx,
                title,
                &key,
                &part(first, "name"),
                &part(first, "artist"),
                year,
            );
        }
    }
    let mut titles: Vec<String> = Vec::new();
    for (item, detail) in changed {
        let id = item.file_id.clone();
        apply(ctx, item, &detail);
        if let Some(i) = ctx.db.media_items().file_id().find(id)
            && !titles.contains(&i.title_id)
        {
            titles.push(i.title_id);
        }
    }
    Ok(titles)
}

/// Fix match: says what some files (or a whole title) are. `info` is the chosen online answer.
fn identify(view: &View, p: &Doc) -> Res<Value> {
    keys(
        p,
        &[
            "ids", "titleId", "kind", "name", "year", "season", "number", "title", "info",
        ],
    )?;
    if view.app != "videos" {
        return fail("notFound");
    }
    let kind = text(p.get("kind"), 20)?;
    if kind != "movie" && kind != "series" {
        return fail("invalidInput");
    }
    let name = list_name(p.get("name"))?;
    let year = number(p.get("year"), 9999.0)? as u32;
    let items: Vec<MediaItem> = if p.contains_key("titleId") {
        let title = own_title(view, p.get("titleId"))?;
        view.title_items(&title).into_iter().map(|i| i.0).collect()
    } else {
        ids(p.get("ids"), 500)?
            .iter()
            .map(|id| own_item(view, id))
            .collect::<Res<_>>()?
    };
    let episode = [("season", p.get("season")), ("number", p.get("number"))];
    for (_, v) in &episode {
        number(*v, 100_000.0)?;
    }
    let title = text(p.get("title"), 300)?;
    let titles = correct(view, items, |_, overrides| {
        overrides.insert(
            "group".into(),
            json!({ "kind": kind, "name": name, "year": year, "artist": "" }),
        );
        for (field, value) in &episode {
            if let Some(v) = value {
                overrides.insert((*field).into(), (*v).clone());
            }
        }
        if !title.is_empty() {
            overrides.insert("title".into(), json!(title));
        }
    })?;
    let info = p.get("info").filter(|i| i.is_object());
    if info.is_some_and(|i| stringify(i).len() > 32 * 1024) {
        return fail("operationTooLarge");
    }
    for id in &titles {
        let Some(t) = view.ctx.db.media_titles().id().find(id.clone()) else {
            continue;
        };
        // What an earlier match said is wrong now; edited fields and own pictures stay.
        let mut details: Map<String, Value> = serde_json::from_str(&t.details).unwrap_or_default();
        details.retain(|k, _| is_locked(&t, k) || !DETAILS.contains(&k.as_str()));
        let keep = |art: &str, field: &str| {
            if art.starts_with("remote:") && !is_locked(&t, field) {
                String::new()
            } else {
                art.to_owned()
            }
        };
        view.ctx.db.media_titles().id().update(MediaTitle {
            details: stringify(&Value::Object(details)),
            poster: keep(&t.poster, "poster"),
            backdrop: keep(&t.backdrop, "backdrop"),
            online: if info.is_some() { "found" } else { "" }.into(),
            // A series is looked up again for its episodes.
            checked_at: if info.is_some() && kind == "movie" {
                now(view.ctx)
            } else {
                0.0
            },
            matched: "manual".into(),
            revision: t.revision + 1,
            ..t
        });
        if let Some(info) = info {
            fill_title(view.ctx, id, info, "manual");
        }
    }
    Ok(json!({ "titles": titles }))
}

/// Corrects tags in Dar. The files stay as they are until their owner writes the tags to them.
fn edit_tags(view: &View, p: &Doc) -> Res<Value> {
    keys(p, &["ids", "tags"])?;
    if view.app != "audio" {
        return fail("notFound");
    }
    let tags = p
        .get("tags")
        .and_then(Value::as_object)
        .filter(|t| !t.is_empty())
        .ok_or("invalidInput")?;
    for (field, value) in tags {
        match field.as_str() {
            "title" | "artist" | "albumArtist" | "album" | "genre" => {
                text(Some(value), 300)?;
            }
            "year" | "disc" | "number" => {
                number(Some(value), 100_000.0)?;
            }
            _ => return fail("invalidInput"),
        }
    }
    let items: Vec<MediaItem> = ids(p.get("ids"), 500)?
        .iter()
        .map(|id| own_item(view, id))
        .collect::<Res<_>>()?;
    let titles = correct(view, items, |item, overrides| {
        let kind = match item.section.as_str() {
            "music" => "album",
            "audiobooks" => "audiobook",
            "podcasts" => "podcast",
            _ => "",
        };
        for (field, value) in tags {
            let own = match field.as_str() {
                "title" => "title",
                "artist" => "artist",
                "genre" => "genre",
                "disc" => "season",
                "number" => "number",
                _ => "",
            };
            if !own.is_empty() {
                overrides.insert(own.into(), value.clone());
            }
            if field == "year" {
                overrides.insert("year".into(), value.clone());
            }
            let group = match field.as_str() {
                "album" => "name",
                "albumArtist" => "artist",
                "year" => "year",
                _ => continue,
            };
            if kind.is_empty() {
                continue;
            }
            let slot = overrides.entry("group").or_insert_with(|| json!({}));
            slot[group] = value.clone();
            slot["kind"] = json!(kind);
        }
    })?;
    Ok(json!({ "titles": titles }))
}

/// Drops the corrections of some files.
fn reset_edits(view: &View, p: &Doc) -> Res<Value> {
    keys(p, &["ids"])?;
    let items: Vec<MediaItem> = ids(p.get("ids"), 500)?
        .iter()
        .map(|id| own_item(view, id))
        .collect::<Res<_>>()?;
    let titles = correct(view, items, |_, overrides| overrides.clear())?;
    for id in &titles {
        refresh_title(view.ctx, id);
    }
    Ok(json!({ "titles": titles }))
}
