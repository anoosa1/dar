//! The OpenSubsonic API (`/rest/…`) for music apps on phones and desktops, over the same
//! operations as the Audio app. Sign-in takes an app password with an Audio grant, as `apiKey` or
//! as `u` and `p`. The older `t` and `s` need a password that the server can read back, which Dar
//! does not keep.

use std::collections::HashMap;

use axum::body::Body;
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Map, Value, json};

use super::MediaRuntime;
use super::http::Request;
use crate::auth::digest_token;
use crate::error::{AppError, Result};
use crate::http::Runtime;

pub const BASE: &str = "/rest/";
const VERSION: &str = "1.16.1";
/// The most rows the module gives at once.
const PAGE: usize = 500;
const FAVORITES: &str = "Favorites";
const ARTICLES: [&str; 3] = ["the ", "an ", "a "];

/// A failure as this API reports it: always HTTP 200, with a code of its own.
struct Failure(u32, String);

type Answer<T> = std::result::Result<T, Failure>;

impl From<AppError> for Failure {
    fn from(e: AppError) -> Self {
        match e.code.as_str() {
            "notFound" | "invalidInput" => Self(70, "Not found.".into()),
            "forbidden" => Self(50, "This app password does not allow that.".into()),
            "unauthenticated" => Self(40, "Wrong username or app password.".into()),
            _ => Self(0, e.message.clone()),
        }
    }
}

/// Request parameters. Several have the same name (`songId`).
struct Params(Vec<(String, String)>);

impl Params {
    fn get(&self, name: &str) -> &str {
        self.0
            .iter()
            .find(|(k, _)| k == name)
            .map_or("", |(_, v)| v.as_str())
    }

    fn all(&self, name: &str) -> Vec<&str> {
        self.0
            .iter()
            .filter(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
            .collect()
    }

    fn need(&self, name: &str) -> Answer<&str> {
        match self.get(name) {
            "" => Err(Failure(10, format!("The parameter {name} is missing."))),
            v => Ok(v),
        }
    }

    fn number(&self, name: &str, fallback: usize) -> usize {
        self.get(name).parse().unwrap_or(fallback)
    }
}

/// A library of the viewer, as a "music folder".
#[derive(Clone, Debug, Default)]
struct Shelf {
    owner: String,
    kind: &'static str,
    name: String,
}

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

fn date(ms: &Value) -> Value {
    let at = ms.as_f64().unwrap_or(0.0) as i64;
    chrono::DateTime::from_timestamp_millis(at).map_or(Value::Null, |d| {
        json!(d.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
    })
}

/// Artists have no ID in Dar: theirs is their name, with the library it is in.
fn artist_id(owner: &str, kind: &str, name: &str) -> String {
    format!(
        "ar-{}",
        URL_SAFE_NO_PAD.encode(format!("{owner}\n{kind}\n{name}"))
    )
}

fn read_artist(id: &str) -> Option<(String, String, String)> {
    let data = URL_SAFE_NO_PAD.decode(id.strip_prefix("ar-")?).ok()?;
    let id = String::from_utf8(data).ok()?;
    let mut parts = id.splitn(3, '\n').map(str::to_owned);
    Some((parts.next()?, parts.next()?, parts.next()?))
}

fn media_type(suffix: &str) -> &'static str {
    match suffix {
        "mp3" => "audio/mpeg",
        "flac" => "audio/flac",
        "m4a" | "m4b" | "mp4" => "audio/mp4",
        "ogg" | "oga" | "opus" => "audio/ogg",
        "wav" => "audio/wav",
        "aac" => "audio/aac",
        "webm" => "audio/webm",
        "wma" => "audio/x-ms-wma",
        "aif" | "aiff" => "audio/aiff",
        _ => "application/octet-stream",
    }
}

/// A file of Dar as a song.
fn song(i: &Value) -> Value {
    let name = text(&i["name"]);
    let suffix = name.rsplit_once('.').map_or_else(
        || text(&i["container"]).to_owned(),
        |(_, s)| s.to_lowercase(),
    );
    let (id, album) = (text(&i["id"]), text(&i["titleId"]));
    let artist = text(&i["artist"]);
    let mut v = json!({
        "id": id, "isDir": false, "title": i["title"], "album": i["album"], "artist": artist,
        "duration": i["duration"].as_f64().unwrap_or(0.0).round(), "suffix": suffix,
        "contentType": media_type(&suffix), "coverArt": format!("mf-{id}"), "isVideo": false,
        "type": if i["section"] == "audiobooks" { "audiobook" } else if i["section"] == "podcasts" { "podcast" } else { "music" },
        "mediaType": "song", "created": date(&i["addedAt"]), "path": name,
    });
    if let Some(size) = i["size"].as_f64() {
        v["size"] = json!(size as u64);
        let seconds = i["duration"].as_f64().unwrap_or(0.0);
        if seconds > 0.0 {
            v["bitRate"] = json!((size * 8.0 / seconds / 1000.0).round() as u64);
        }
    }
    if !album.is_empty() {
        v["albumId"] = json!(album);
        v["parent"] = json!(album);
    }
    if !artist.is_empty() {
        let kind = match text(&i["section"]) {
            "audiobooks" => "audiobook",
            "podcasts" => "podcast",
            _ => "album",
        };
        v["artistId"] = json!(artist_id(text(&i["library"]), kind, artist));
    }
    for (from, to) in [
        ("number", "track"),
        ("season", "discNumber"),
        ("year", "year"),
    ] {
        if i[from].as_u64().unwrap_or(0) > 0 {
            v[to] = i[from].clone();
        }
    }
    if !text(&i["genre"]).is_empty() {
        v["genre"] = i["genre"].clone();
        v["genres"] = json!([{ "name": i["genre"] }]);
    }
    let state = &i["state"];
    if state["plays"].as_u64().unwrap_or(0) > 0 {
        v["playCount"] = state["plays"].clone();
        v["played"] = date(&state["playedAt"]);
    }
    if state["position"].as_f64().unwrap_or(0.0) > 0.0 {
        v["bookmarkPosition"] = json!((state["position"].as_f64().unwrap_or(0.0) * 1000.0) as u64);
    }
    v
}

fn album(t: &Value) -> Value {
    let (id, artist) = (text(&t["id"]), text(&t["artist"]));
    let parent = artist_id(text(&t["library"]), text(&t["kind"]), artist);
    let mut v = json!({
        "id": id, "name": t["name"], "title": t["name"], "album": t["name"], "artist": artist,
        "artistId": parent, "parent": parent, "isDir": true, "coverArt": format!("al-{id}"),
        "songCount": t["items"], "duration": t["duration"].as_f64().unwrap_or(0.0).round(),
        "created": date(&t["addedAt"]), "mediaType": "album",
    });
    if t["year"].as_u64().unwrap_or(0) > 0 {
        v["year"] = t["year"].clone();
    }
    if let Some(genres) = t["genres"].as_array().filter(|g| !g.is_empty()) {
        v["genre"] = genres[0].clone();
        v["genres"] = genres.iter().map(|g| json!({ "name": g })).collect();
    }
    if t["plays"].as_u64().unwrap_or(0) > 0 {
        v["playCount"] = t["plays"].clone();
    }
    if t["playedAt"].as_f64().unwrap_or(0.0) > 0.0 {
        v["played"] = date(&t["playedAt"]);
    }
    v
}

/// Values in an order of their own each time.
fn shuffle<T>(list: &mut [T]) {
    for i in (1..list.len()).rev() {
        list.swap(i, random(i + 1));
    }
}

fn random(below: usize) -> usize {
    let mut bytes = [0u8; 8];
    let _ = getrandom::fill(&mut bytes);
    (u64::from_le_bytes(bytes) % below.max(1) as u64) as usize
}

struct Api<'a> {
    media: &'a MediaRuntime,
    session: String,
    username: String,
    p: &'a Params,
}

impl Api<'_> {
    async fn call(&self, operation: &str, document: Value) -> Answer<Value> {
        Ok(self
            .media
            .call(&self.session, "audio", operation, document)
            .await?)
    }

    /// The viewer's own music first, then their spoken libraries and what others share.
    async fn shelves(&self) -> Answer<Vec<Shelf>> {
        let v = self.call("overview", json!({})).await?;
        let kinds = [
            ("music", "album", "Music"),
            ("audiobooks", "audiobook", "Audiobooks"),
            ("podcasts", "podcast", "Podcasts"),
        ];
        let mut out = Vec::new();
        for (section, kind, name) in kinds {
            if section == "music" || v["counts"][section].as_u64().unwrap_or(0) > 0 {
                out.push(Shelf {
                    owner: String::new(),
                    kind,
                    name: name.into(),
                });
            }
        }
        for library in v["libraries"].as_array().into_iter().flatten() {
            for (section, kind, name) in kinds {
                if library["sections"]
                    .as_array()
                    .is_some_and(|s| s.contains(&json!(section)))
                {
                    out.push(Shelf {
                        owner: text(&library["id"]).into(),
                        kind,
                        name: format!("{name} ({})", text(&library["name"])),
                    });
                }
            }
        }
        Ok(out)
    }

    /// The music folder asked for. Without one, the viewer's own music.
    async fn shelf(&self) -> Answer<Shelf> {
        let n = self.p.number("musicFolderId", 0);
        if n == 0 {
            return Ok(Shelf {
                kind: "album",
                ..Shelf::default()
            });
        }
        self.shelves()
            .await?
            .into_iter()
            .nth(n)
            .ok_or_else(|| Failure(70, "This music folder does not exist.".into()))
    }

    /// Rows of a paged operation from `offset`, `count` of them or all.
    async fn rows(
        &self,
        operation: &str,
        mut document: Value,
        offset: usize,
        count: usize,
    ) -> Answer<Vec<Value>> {
        let mut out: Vec<Value> = Vec::new();
        while out.len() < count {
            document["offset"] = json!(offset + out.len());
            document["limit"] = json!(PAGE.min(count - out.len()));
            let mut v = self.call(operation, document.clone()).await?;
            let Value::Array(items) = v["items"].take() else {
                break;
            };
            if items.is_empty() {
                break;
            }
            out.extend(items);
            if offset + out.len() >= v["total"].as_u64().unwrap_or(0) as usize {
                break;
            }
        }
        Ok(out)
    }

    fn titles(shelf: &Shelf) -> Value {
        json!({ "kind": shelf.kind, "library": shelf.owner })
    }

    /// Rows from somewhere in the list, mixed.
    async fn some(&self, operation: &str, mut document: Value, count: usize) -> Answer<Vec<Value>> {
        document["limit"] = json!(1);
        let total = self.call(operation, document.clone()).await?["total"]
            .as_u64()
            .unwrap_or(0) as usize;
        let from = random(total.saturating_sub(PAGE) + 1);
        let mut rows = self.rows(operation, document, from, PAGE).await?;
        shuffle(&mut rows);
        rows.truncate(count);
        Ok(rows)
    }

    async fn album_list(&self) -> Answer<Vec<Value>> {
        let shelf = self.shelf().await?;
        let size = self.p.number("size", 10).clamp(1, PAGE);
        let offset = self.p.number("offset", 0);
        let mut q = Self::titles(&shelf);
        let rows = match self.p.need("type")? {
            "random" => self.some("titles", q, size).await?,
            "newest" => {
                q["sort"] = json!("added");
                self.rows("titles", q, offset, size).await?
            }
            kind @ ("recent" | "frequent" | "highest") => {
                q["sort"] = json!("played");
                let mut rows = Vec::new();
                while rows.len().is_multiple_of(PAGE) {
                    let more = self.rows("titles", q.clone(), rows.len(), PAGE).await?;
                    let played = |t: &Value| t["playedAt"].as_f64().unwrap_or(0.0) > 0.0;
                    let last = more.len() < PAGE || !more.last().is_some_and(played);
                    rows.extend(more.into_iter().filter(played));
                    if last {
                        break;
                    }
                }
                if kind != "recent" {
                    rows.sort_by_key(|t| std::cmp::Reverse(t["plays"].as_u64().unwrap_or(0)));
                }
                rows.into_iter().skip(offset).take(size).collect()
            }
            "alphabeticalByArtist" => {
                q["sort"] = json!("artist");
                self.rows("titles", q, offset, size).await?
            }
            "byGenre" => {
                q["genre"] = json!(self.p.need("genre")?);
                self.rows("titles", q, offset, size).await?
            }
            "byYear" => {
                let (from, to) = (self.p.number("fromYear", 0), self.p.number("toYear", 9999));
                q["sort"] = json!("year");
                let mut rows = self.rows("titles", q, 0, usize::MAX).await?;
                rows.retain(|t| {
                    let year = t["year"].as_u64().unwrap_or(0) as usize;
                    (from.min(to)..=from.max(to)).contains(&year)
                });
                if from <= to {
                    rows.reverse();
                }
                rows.into_iter().skip(offset).take(size).collect()
            }
            "starred" => Vec::new(),
            _ => self.rows("titles", q, offset, size).await?,
        };
        Ok(rows.iter().map(album).collect())
    }

    /// Artists with how many albums they have, in order.
    async fn artist_rows(
        &self,
        shelf: &Shelf,
        query: &str,
        offset: usize,
        count: usize,
    ) -> Answer<Vec<Value>> {
        let row = |name: &str, albums: &Value| {
            let id = artist_id(&shelf.owner, shelf.kind, name);
            json!({ "id": id, "name": name, "albumCount": albums, "coverArt": id, "mediaType": "artist" })
        };
        if shelf.kind == "album" {
            let q = json!({ "library": shelf.owner, "query": query });
            let rows = self.rows("artists", q, offset, count).await?;
            return Ok(rows
                .iter()
                .map(|a| row(text(&a["name"]), &a["albums"]))
                .collect());
        }
        let mut q = Self::titles(shelf);
        q["sort"] = json!("artist");
        let mut found: Vec<(String, u32)> = Vec::new();
        for t in self.rows("titles", q, 0, usize::MAX).await? {
            let name = text(&t["artist"]);
            if name.is_empty() || !name.to_lowercase().contains(&query.to_lowercase()) {
                continue;
            }
            match found.last_mut().filter(|f| f.0 == name) {
                Some(f) => f.1 += 1,
                None => found.push((name.to_owned(), 1)),
            }
        }
        Ok(found
            .iter()
            .skip(offset)
            .take(count)
            .map(|(name, albums)| row(name, &json!(albums)))
            .collect())
    }

    async fn index(&self) -> Answer<Vec<Value>> {
        let shelf = self.shelf().await?;
        let mut letters: std::collections::BTreeMap<String, Vec<Value>> = Default::default();
        for artist in self.artist_rows(&shelf, "", 0, usize::MAX).await? {
            let lower = text(&artist["name"]).to_lowercase();
            let sorted = ARTICLES
                .iter()
                .find_map(|a| lower.strip_prefix(a))
                .unwrap_or(&lower);
            let letter = sorted
                .chars()
                .next()
                .filter(|c| c.is_alphabetic())
                .map_or_else(|| "#".to_owned(), |c| c.to_uppercase().collect());
            letters.entry(letter).or_default().push(artist);
        }
        Ok(letters
            .into_iter()
            .map(|(name, artist)| json!({ "name": name, "artist": artist }))
            .collect())
    }

    async fn artist(&self, id: &str) -> Answer<Value> {
        let gone = || Failure(70, "This artist does not exist.".into());
        let (owner, kind, name) = read_artist(id).ok_or_else(gone)?;
        let kind = ["album", "audiobook", "podcast"]
            .into_iter()
            .find(|k| *k == kind)
            .ok_or_else(gone)?;
        let shelf = Shelf {
            owner,
            kind,
            name: String::new(),
        };
        let rows: Vec<Value> = if kind == "album" {
            let q = json!({ "library": shelf.owner, "name": name });
            let mut v = self.call("artist", q).await?;
            serde_json::from_value(v["albums"].take()).unwrap_or_default()
        } else {
            let mut q = Self::titles(&shelf);
            q["query"] = json!(name);
            let mut rows = self.rows("titles", q, 0, usize::MAX).await?;
            rows.retain(|t| t["artist"] == name.as_str());
            rows
        };
        let albums: Vec<Value> = rows.iter().map(album).collect();
        Ok(
            json!({ "id": id, "name": name, "coverArt": id, "albumCount": albums.len(), "album": albums }),
        )
    }

    async fn album(&self, id: &str) -> Answer<Value> {
        let v = self.call("title", json!({ "id": id })).await?;
        let mut out = album(&v);
        out["song"] = v["files"]
            .as_array()
            .into_iter()
            .flatten()
            .map(song)
            .collect();
        Ok(out)
    }

    async fn songs(&self, document: Value) -> Answer<Vec<Value>> {
        let v = self.call("queue", document).await?;
        Ok(v["items"]
            .as_array()
            .into_iter()
            .flatten()
            .map(song)
            .collect())
    }

    async fn search(&self) -> Answer<Value> {
        let shelf = self.shelf().await?;
        // Two quotation marks ask for everything, for apps that keep a copy of the catalog.
        let query = self.p.get("query").trim_matches(['"', '*']).trim();
        let part = |name: &str| {
            (
                self.p.number(&format!("{name}Offset"), 0),
                self.p.number(&format!("{name}Count"), 20).min(PAGE),
            )
        };
        let mut out = json!({ "artist": [], "album": [], "song": [] });
        let (offset, count) = part("artist");
        if count > 0 {
            out["artist"] = json!(self.artist_rows(&shelf, query, offset, count).await?);
        }
        let (offset, count) = part("album");
        if count > 0 {
            let mut q = Self::titles(&shelf);
            q["query"] = json!(query);
            let rows = self.rows("titles", q, offset, count).await?;
            out["album"] = rows.iter().map(album).collect();
        }
        let (offset, count) = part("song");
        if count > 0 && shelf.kind == "album" {
            let q = json!({ "library": shelf.owner, "query": query });
            let rows = self.rows("tracks", q, offset, count).await?;
            out["song"] = rows.iter().map(song).collect();
        }
        Ok(out)
    }

    fn playlist_row(&self, l: &Value) -> Value {
        json!({
            "id": l["id"], "name": l["name"], "comment": l["description"], "owner": self.username,
            "public": false, "songCount": l["count"], "duration": l["duration"].as_f64().unwrap_or(0.0).round(),
            "created": date(&l["updatedAt"]), "changed": date(&l["updatedAt"]),
        })
    }

    async fn playlist(&self, id: &str) -> Answer<Value> {
        let mut l = self.call("list", json!({ "id": id })).await?;
        let entries: Vec<Value> = l["items"]
            .as_array()
            .into_iter()
            .flatten()
            .map(song)
            .collect();
        l["count"] = json!(entries.len());
        let mut v = self.playlist_row(&l);
        if let Some(first) = entries.first() {
            v["coverArt"] = first["coverArt"].clone();
        }
        v["entry"] = json!(entries);
        Ok(v)
    }

    async fn save_playlist(&self) -> Answer<Value> {
        let songs = self.p.all("songId");
        let id = match self.p.get("playlistId") {
            "" => {
                let q = json!({ "name": self.p.need("name")?, "description": "", "ids": songs });
                let q = if songs.is_empty() {
                    json!({ "name": q["name"], "description": "" })
                } else {
                    q
                };
                text(&self.call("saveList", q).await?["id"]).to_owned()
            }
            // With an ID, the songs replace what it holds.
            id => {
                let l = self.call("list", json!({ "id": id })).await?;
                let rows: Vec<&Value> = l["items"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|i| &i["rowId"])
                    .collect();
                if !rows.is_empty() {
                    self.call("removeFromList", json!({ "id": id, "rowIds": rows }))
                        .await?;
                }
                if !songs.is_empty() {
                    self.call("addToList", json!({ "id": id, "ids": songs }))
                        .await?;
                }
                id.to_owned()
            }
        };
        self.playlist(&id).await
    }

    async fn change_playlist(&self) -> Answer<Value> {
        let id = self.p.need("playlistId")?;
        let l = self.call("list", json!({ "id": id })).await?;
        let gone: Vec<&Value> = self
            .p
            .all("songIndexToRemove")
            .iter()
            .filter_map(|n| n.parse::<usize>().ok())
            .map(|n| &l["items"][n]["rowId"])
            .filter(|r| r.is_string())
            .collect();
        let named = |field: &str, now: &Value| match self.p.get(field) {
            "" => now.clone(),
            v => json!(v),
        };
        let (name, comment) = (
            named("name", &l["name"]),
            named("comment", &l["description"]),
        );
        if name != l["name"] || comment != l["description"] {
            let q = json!({ "id": id, "name": name, "description": comment, "revision": l["revision"] });
            self.call("saveList", q).await?;
        }
        if !gone.is_empty() {
            self.call("removeFromList", json!({ "id": id, "rowIds": gone }))
                .await?;
        }
        let more = self.p.all("songIdToAdd");
        if !more.is_empty() {
            self.call("addToList", json!({ "id": id, "ids": more }))
                .await?;
        }
        Ok(json!({}))
    }

    /// Starred songs are a playlist, so the Audio app shows them too.
    async fn favorites(&self) -> Answer<Option<Value>> {
        let v = self.call("lists", json!({})).await?;
        let id = v["lists"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|l| l["name"] == FAVORITES)
            .map(|l| l["id"].clone());
        Ok(match id {
            Some(id) => Some(self.call("list", json!({ "id": id })).await?),
            None => None,
        })
    }

    async fn star(&self, on: bool) -> Answer<Value> {
        let songs = self.p.all("id");
        if songs.is_empty() {
            return Err(Failure(0, "Only songs can be favorites.".into()));
        }
        let list = self.favorites().await?;
        let held = |id: &str| -> Option<&Value> {
            list.as_ref()?["items"]
                .as_array()?
                .iter()
                .find(|i| i["id"] == id)
        };
        if on {
            let new: Vec<&&str> = songs.iter().filter(|s| held(s).is_none()).collect();
            match &list {
                _ if new.is_empty() => {}
                Some(l) => {
                    self.call("addToList", json!({ "id": l["id"], "ids": new }))
                        .await?;
                }
                None => {
                    let q = json!({ "name": FAVORITES, "description": "", "ids": new });
                    self.call("saveList", q).await?;
                }
            }
        } else if let Some(l) = &list {
            let rows: Vec<&Value> = songs
                .iter()
                .filter_map(|s| held(s))
                .map(|i| &i["rowId"])
                .collect();
            if !rows.is_empty() {
                self.call("removeFromList", json!({ "id": l["id"], "rowIds": rows }))
                    .await?;
            }
        }
        Ok(json!({}))
    }

    async fn starred(&self) -> Answer<Value> {
        let songs: Vec<Value> = self
            .favorites()
            .await?
            .iter()
            .flat_map(|l| l["items"].as_array().cloned().unwrap_or_default())
            .map(|i| {
                let mut v = song(&i);
                v["starred"] = v["created"].clone();
                v
            })
            .collect();
        Ok(json!({ "artist": [], "album": [], "song": songs }))
    }

    async fn scrobble(&self) -> Answer<Value> {
        if self.p.get("submission") == "false" {
            return Ok(json!({}));
        }
        let times = self.p.all("time");
        for (n, id) in self.p.all("id").iter().enumerate() {
            let at = times
                .get(n)
                .and_then(|t| t.parse::<f64>().ok())
                .unwrap_or_else(super::now_ms);
            let q = json!({ "id": id, "position": 1e7, "at": at, "startedAt": at, "device": self.device() });
            self.call("saveState", q).await?;
        }
        Ok(json!({}))
    }

    fn device(&self) -> String {
        self.p.get("c").chars().take(100).collect()
    }

    async fn bookmarks(&self) -> Answer<Value> {
        let v = self.call("overview", json!({})).await?;
        let rows: Vec<Value> = v["continue"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|r| {
                let state = &r["item"]["state"];
                let position = state["position"].as_f64().filter(|p| *p > 0.0)?;
                let at = date(&state["playedAt"]);
                Some(json!({ "position": (position * 1000.0) as u64, "username": self.username, "created": at,
                    "changed": at, "entry": song(&r["item"]) }))
            })
            .collect();
        Ok(json!({ "bookmark": rows }))
    }

    async fn directory(&self, id: &str) -> Answer<Value> {
        if id.starts_with("ar-") {
            let a = self.artist(id).await?;
            return Ok(json!({ "id": id, "name": a["name"], "child": a["album"] }));
        }
        let a = self.album(id).await?;
        Ok(json!({ "id": id, "name": a["name"], "parent": a["parent"], "child": a["song"] }))
    }

    /// The answer of an operation and the name it goes by.
    async fn answer(&self, operation: &str) -> Answer<(&'static str, Value)> {
        let p = self.p;
        Ok(match operation {
            "ping" => ("", Value::Null),
            "getLicense" => ("license", json!({ "valid": true })),
            "tokenInfo" => ("tokenInfo", json!({ "username": self.username })),
            "getMusicFolders" => {
                let shelves = self.shelves().await?;
                let list: Vec<Value> = shelves
                    .iter()
                    .enumerate()
                    .map(|(id, s)| json!({ "id": id, "name": s.name }))
                    .collect();
                ("musicFolders", json!({ "musicFolder": list }))
            }
            "getIndexes" => (
                "indexes",
                json!({ "lastModified": super::now_ms() as u64, "ignoredArticles": "The An A", "index": self.index().await? }),
            ),
            "getArtists" => (
                "artists",
                json!({ "ignoredArticles": "The An A", "index": self.index().await? }),
            ),
            "getMusicDirectory" => ("directory", self.directory(p.need("id")?).await?),
            "getArtist" => ("artist", self.artist(p.need("id")?).await?),
            "getAlbum" => ("album", self.album(p.need("id")?).await?),
            "getSong" => {
                let q = json!({ "source": "files", "ids": [p.need("id")?] });
                let found = self.songs(q).await?.into_iter().next();
                (
                    "song",
                    found.ok_or_else(|| Failure(70, "This song does not exist.".into()))?,
                )
            }
            "getGenres" => {
                let shelf = self.shelf().await?;
                let v = self
                    .call("genres", json!({ "library": shelf.owner }))
                    .await?;
                let mut q = Self::titles(&shelf);
                q["limit"] = json!(1);
                let albums = self.call("titles", q).await?;
                let rows: Vec<Value> = v["genres"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|g| {
                        let count = albums["genres"].get(text(&g["name"])).and_then(Value::as_u64);
                        json!({ "value": g["name"], "songCount": g["tracks"], "albumCount": count.unwrap_or(0) })
                    })
                    .collect();
                ("genres", json!({ "genre": rows }))
            }
            "getAlbumList" => ("albumList", json!({ "album": self.album_list().await? })),
            "getAlbumList2" => ("albumList2", json!({ "album": self.album_list().await? })),
            "getRandomSongs" => {
                let shelf = self.shelf().await?;
                let q = json!({ "library": shelf.owner, "genre": p.get("genre") });
                let (from, to) = (p.number("fromYear", 0), p.number("toYear", 9999));
                let mut rows = self.some("tracks", q, PAGE).await?;
                rows.retain(|i| {
                    let year = i["year"].as_u64().unwrap_or(0) as usize;
                    (from..=to).contains(&year)
                });
                rows.truncate(p.number("size", 10).clamp(1, PAGE));
                let songs: Vec<Value> = rows.iter().map(song).collect();
                ("randomSongs", json!({ "song": songs }))
            }
            "getSongsByGenre" => {
                let shelf = self.shelf().await?;
                let q = json!({ "library": shelf.owner, "genre": p.need("genre")? });
                let count = p.number("count", 10).clamp(1, PAGE);
                let rows = self.rows("tracks", q, p.number("offset", 0), count).await?;
                let songs: Vec<Value> = rows.iter().map(song).collect();
                ("songsByGenre", json!({ "song": songs }))
            }
            "getTopSongs" => {
                let name = p.need("artist")?;
                let mut songs = self
                    .songs(json!({ "source": format!("artist:{name}") }))
                    .await?;
                songs.sort_by_key(|s| std::cmp::Reverse(s["playCount"].as_u64().unwrap_or(0)));
                songs.truncate(p.number("count", 50));
                ("topSongs", json!({ "song": songs }))
            }
            "search2" => ("searchResult2", self.search().await?),
            "search3" => ("searchResult3", self.search().await?),
            "getPlaylists" => {
                let v = self.call("lists", json!({})).await?;
                let rows: Vec<Value> = v["lists"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|l| self.playlist_row(l))
                    .collect();
                ("playlists", json!({ "playlist": rows }))
            }
            "getPlaylist" => ("playlist", self.playlist(p.need("id")?).await?),
            "createPlaylist" => ("playlist", self.save_playlist().await?),
            "updatePlaylist" => {
                self.change_playlist().await?;
                ("", Value::Null)
            }
            "deletePlaylist" => {
                let id = p.need("id")?;
                let l = self.call("list", json!({ "id": id })).await?;
                self.call("deleteList", json!({ "id": id, "revision": l["revision"] }))
                    .await?;
                ("", Value::Null)
            }
            "star" | "unstar" => {
                self.star(operation == "star").await?;
                ("", Value::Null)
            }
            "getStarred" => ("starred", self.starred().await?),
            "getStarred2" => ("starred2", self.starred().await?),
            "scrobble" => {
                self.scrobble().await?;
                ("", Value::Null)
            }
            "getBookmarks" => ("bookmarks", self.bookmarks().await?),
            "createBookmark" | "deleteBookmark" => {
                let position = if operation == "createBookmark" {
                    p.need("position")?.parse::<f64>().unwrap_or(0.0) / 1000.0
                } else {
                    0.0
                };
                let q = json!({ "id": p.need("id")?, "position": position, "startedAt": super::now_ms(), "device": self.device() });
                self.call("saveState", q).await?;
                ("", Value::Null)
            }
            "getLyricsBySongId" => {
                let query = HashMap::new();
                let headers = HeaderMap::new();
                let id = p.need("id")?;
                let v = self
                    .request(&Method::GET, &query, &headers)
                    .lyrics_of(id)
                    .await?;
                let synced = v["synced"] == true;
                let lines: Vec<Value> = v["lines"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|l| {
                        let mut line = json!({ "value": l["text"] });
                        if synced {
                            line["start"] =
                                json!((l["time"].as_f64().unwrap_or(0.0) * 1000.0) as u64);
                        }
                        line
                    })
                    .collect();
                let mut list = Vec::new();
                if !lines.is_empty() {
                    list.push(json!({ "lang": "xxx", "synced": synced, "line": lines }));
                }
                ("lyricsList", json!({ "structuredLyrics": list }))
            }
            "getUser" => {
                let folders: Vec<usize> = (0..self.shelves().await?.len()).collect();
                (
                    "user",
                    json!({
                        "username": self.username, "scrobblingEnabled": true, "adminRole": false, "settingsRole": false,
                        "downloadRole": true, "uploadRole": false, "playlistRole": true, "coverArtRole": false,
                        "commentRole": false, "podcastRole": false, "streamRole": true, "jukeboxRole": false,
                        "shareRole": false, "videoConversionRole": false, "folder": folders,
                    }),
                )
            }
            "getScanStatus" | "startScan" => {
                if operation == "startScan" {
                    self.media.kick(true);
                }
                let v = self.call("overview", json!({})).await?;
                (
                    "scanStatus",
                    json!({ "scanning": v["indexing"], "count": v["files"] }),
                )
            }
            // Things that Dar does not have, answered so that apps that ask show nothing.
            "getLyrics" => ("lyrics", json!({})),
            "getArtistInfo" => ("artistInfo", json!({})),
            "getArtistInfo2" => ("artistInfo2", json!({})),
            "getAlbumInfo" | "getAlbumInfo2" => ("albumInfo", json!({})),
            "getSimilarSongs" => ("similarSongs", json!({ "song": [] })),
            "getSimilarSongs2" => ("similarSongs2", json!({ "song": [] })),
            "getNowPlaying" => ("nowPlaying", json!({ "entry": [] })),
            "getPodcasts" => ("podcasts", json!({ "channel": [] })),
            "getNewestPodcasts" => ("newestPodcasts", json!({ "episode": [] })),
            "getInternetRadioStations" => (
                "internetRadioStations",
                json!({ "internetRadioStation": [] }),
            ),
            "getShares" => ("shares", json!({ "share": [] })),
            "getPlayQueue" => ("", Value::Null),
            _ => return Err(Failure(0, format!("Dar does not support {operation}."))),
        })
    }

    fn request<'b>(
        &'b self,
        method: &'b Method,
        query: &'b HashMap<String, String>,
        headers: &'b HeaderMap,
    ) -> Request<'b> {
        Request {
            media: self.media,
            app: "audio",
            method,
            query,
            headers,
            session: &self.session,
            account: "",
        }
    }

    /// Sound and pictures.
    async fn bytes(
        &self,
        operation: &str,
        method: &Method,
        headers: &HeaderMap,
    ) -> Answer<Response> {
        let id = self.p.need("id")?;
        let mut query = HashMap::new();
        if operation == "getCoverArt" {
            let size = match self.p.number("size", 480) {
                0..=200 => "small",
                201..=600 => "medium",
                _ => "large",
            };
            query.insert("size".into(), size.into());
            let r = self.request(method, &query, headers);
            if id.starts_with("ar-") {
                let artist = self.artist(id).await?;
                let first = text(&artist["album"][0]["id"]);
                return Ok(r.picture(first, "poster").await?);
            }
            return Ok(match id.split_once('-') {
                Some(("al", id)) => r.picture(id, "poster").await?,
                Some(("mf", id)) => r.picture(id, "item").await?,
                // Some apps ask with the ID of the album or the song itself.
                _ => match r.picture(id, "poster").await {
                    Ok(found) => found,
                    Err(_) => r.picture(id, "item").await?,
                },
            });
        }
        let r = self.request(method, &query, headers);
        let format = match self.p.get("format") {
            "raw" | "" => None,
            "mp3" => Some("mp3"),
            "opus" | "ogg" | "oga" => Some("opus"),
            _ => Some("m4a"),
        };
        let most = self.p.number("maxBitRate", 0) as u32;
        let convert = operation == "stream" && self.p.get("format") != "raw";
        Ok(r.sound_for_app(
            id,
            format.filter(|_| convert),
            if convert { most } else { 0 },
        )
        .await?)
    }
}

/// One XML element: plain values as attributes, the rest as elements, `value` as its text.
fn xml(name: &str, v: &Value, out: &mut String) {
    fn plain(v: &Value) -> Option<String> {
        let raw = match v {
            Value::String(s) => s.clone(),
            Value::Number(n) => n
                .as_f64()
                .filter(|f| f.fract() == 0.0)
                .map_or_else(|| n.to_string(), |f| format!("{f:.0}")),
            Value::Bool(b) => b.to_string(),
            _ => return None,
        };
        let mut text = String::with_capacity(raw.len());
        for c in raw.chars() {
            match c {
                '&' => text.push_str("&amp;"),
                '<' => text.push_str("&lt;"),
                '>' => text.push_str("&gt;"),
                '"' => text.push_str("&quot;"),
                '\n' => text.push_str("&#10;"),
                '\t' => text.push(c),
                c if c < ' ' || matches!(c, '\u{fffe}' | '\u{ffff}') => {}
                c => text.push(c),
            }
        }
        Some(text)
    }
    let empty = Map::new();
    let fields = v.as_object().unwrap_or(&empty);
    out.push('<');
    out.push_str(name);
    for (key, value) in fields.iter().filter(|(k, _)| *k != "value") {
        if let Some(text) = plain(value) {
            out.push_str(&format!(" {key}=\"{text}\""));
        }
    }
    out.push('>');
    if let Some(text) = plain(fields.get("value").unwrap_or(v)) {
        out.push_str(&text);
    }
    for (key, value) in fields {
        match value {
            Value::Array(list) => list.iter().for_each(|item| xml(key, item, out)),
            Value::Object(_) => xml(key, value, out),
            _ => {}
        }
    }
    out.push_str(&format!("</{name}>"));
}

fn envelope(json: bool, answer: Answer<(&str, Value)>) -> Response {
    let mut body = json!({
        "status": "ok", "version": VERSION, "type": "dar",
        "serverVersion": env!("CARGO_PKG_VERSION"), "openSubsonic": true,
    });
    match answer {
        Ok(("", _)) => {}
        Ok((name, value)) => body[name] = value,
        Err(Failure(code, message)) => {
            body["status"] = json!("failed");
            body["error"] = json!({ "code": code, "message": message });
        }
    }
    let (kind, text) = if json {
        (
            "application/json",
            json!({ "subsonic-response": body }).to_string(),
        )
    } else {
        body["xmlns"] = json!("http://subsonic.org/restapi");
        let mut text = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n".to_owned();
        xml("subsonic-response", &body, &mut text);
        ("text/xml; charset=utf-8", text)
    };
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, kind),
            (header::CACHE_CONTROL, "no-store"),
        ],
        text,
    )
        .into_response()
}

/// The protocol session behind the app password in a request.
async fn sign_in(runtime: &Runtime, p: &Params) -> Answer<(String, String)> {
    let (key, user, secret) = (p.get("apiKey"), p.get("u"), p.get("p"));
    let secret = match (key, user) {
        ("", "") => {
            return Err(Failure(
                10,
                "Send an API key, or a username and app password.".into(),
            ));
        }
        ("", _) if secret.is_empty() => {
            return Err(Failure(
                41,
                "Dar accepts app passwords only as an API key or a plain password.".into(),
            ));
        }
        ("", _) => match secret.strip_prefix("enc:") {
            None => secret.to_owned(),
            Some(hex) => {
                let bytes: Vec<u8> = hex
                    .as_bytes()
                    .chunks(2)
                    .filter_map(|c| u8::from_str_radix(std::str::from_utf8(c).ok()?, 16).ok())
                    .collect();
                String::from_utf8(bytes).unwrap_or_default()
            }
        },
        (_, "") => key.to_owned(),
        _ => return Err(Failure(43, "Send either an API key or a username.".into())),
    };
    let found = runtime
        .db
        .read(
            "service_pim_authenticate",
            json!([user, digest_token(&secret), "audio", false]),
        )
        .await;
    match found {
        Ok(v) => Ok((
            text(&v["sessionId"]).to_owned(),
            text(&v["username"]).to_owned(),
        )),
        Err(e) if e.code == "unauthenticated" && !key.is_empty() => {
            Err(Failure(44, "Wrong API key.".into()))
        }
        Err(e) => Err(e.into()),
    }
}

pub async fn handle_subsonic(
    runtime: &Runtime,
    method: &Method,
    path: &str,
    query: &str,
    headers: &HeaderMap,
    body: Body,
) -> Result<Response> {
    let operation = path.strip_prefix(BASE).unwrap_or_default();
    let operation = operation.strip_suffix(".view").unwrap_or(operation);
    let mut params: Vec<(String, String)> = url::form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect();
    if *method == Method::POST {
        let form = axum::body::to_bytes(body, 1024 * 1024)
            .await
            .map_err(|_| AppError::new("requestTooLarge", 413))?;
        params.extend(url::form_urlencoded::parse(&form).into_owned());
    } else if *method != Method::GET && *method != Method::HEAD {
        return Err(AppError::not_found());
    }
    let p = Params(params);
    let json = matches!(p.get("f"), "json" | "jsonp");
    if operation == "getOpenSubsonicExtensions" {
        let list = ["apiKeyAuthentication", "formPost", "songLyrics"]
            .map(|name| json!({ "name": name, "versions": [1] }));
        return Ok(envelope(json, Ok(("openSubsonicExtensions", json!(list)))));
    }
    let (session, username) = match sign_in(runtime, &p).await {
        Ok(found) => found,
        Err(e) => return Ok(envelope(json, Err(e))),
    };
    let api = Api {
        media: &runtime.media,
        session,
        username,
        p: &p,
    };
    if ["stream", "download", "getCoverArt"].contains(&operation) {
        return Ok(match api.bytes(operation, method, headers).await {
            Ok(response) => response,
            Err(e) => envelope(json, Err(e)),
        });
    }
    Ok(envelope(json, api.answer(operation).await))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_as_xml_and_artists_by_name() {
        let mut out = String::new();
        let v = json!({ "status": "ok", "genres": { "genre": [{ "value": "R&B", "songCount": 2.0 }, { "value": "a\"<b>" }] },
            "versions": [1, 2], "gone": null });
        xml("r", &v, &mut out);
        assert_eq!(
            out,
            "<r status=\"ok\"><genres><genre songCount=\"2\">R&amp;B</genre><genre>a&quot;&lt;b&gt;</genre></genres><versions>1</versions><versions>2</versions></r>"
        );
        let id = artist_id("owner", "album", "فيروز & Co");
        assert_eq!(
            read_artist(&id),
            Some(("owner".into(), "album".into(), "فيروز & Co".into()))
        );
        assert_eq!(read_artist("ar-%%"), None);
        let mut list: Vec<usize> = (0..50).collect();
        shuffle(&mut list);
        list.sort_unstable();
        assert_eq!(list, (0..50).collect::<Vec<_>>());
    }
}
