//! Descriptions and pictures from the internet: TMDB for videos, MusicBrainz with the Cover Art
//! Archive for music. Off unless the operator set them up. Only names and years are sent.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use reqwest::StatusCode;
use serde_json::{Map, Value, json};
use tokio::sync::Mutex;
use tokio::time::Instant;

use super::Inner;
use super::cache::write_atomic;
use crate::error::{AppError, Result};
use crate::git::encode_component as encode;

/// TMDB allows keeping its data for six months.
const KEEP: Duration = Duration::from_secs(170 * 86_400);
/// Found titles are asked about again after this.
const AGAIN: Duration = Duration::from_secs(120 * 86_400);
const PICTURE: usize = 15 * 1024 * 1024;

pub struct Online {
    client: reqwest::Client,
    tmdb: Option<String>,
    /// The operator's address, which MusicBrainz asks programs to name.
    contact: Option<String>,
    /// One server standing in for all of them, for the acceptance tests.
    base: Option<String>,
    /// MusicBrainz takes one request a second from an instance.
    pace: Mutex<Option<Instant>>,
}

pub enum Failure {
    /// Nothing there by that name.
    Missing,
    /// Offline, refused or busy: worth asking again later.
    Later,
}

type Found<T> = std::result::Result<T, Failure>;

fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_default()
}

fn year(v: &Value, key: &str) -> u32 {
    text(v, key)
        .get(..4)
        .and_then(|y| y.parse().ok())
        .unwrap_or(0)
}

/// A name without what people write differently.
fn plain(name: &str) -> String {
    let lower = name.to_lowercase().replace('&', "and");
    let words: Vec<String> = lower
        .split(|c: char| c.is_whitespace() || "-–—:/,._".contains(c))
        .map(|w| {
            w.chars()
                .filter(|c| c.is_alphanumeric())
                .collect::<String>()
        })
        .filter(|w: &String| !w.is_empty())
        .collect();
    match words.split_first() {
        Some((first, rest)) if !rest.is_empty() && ["the", "a", "an"].contains(&first.as_str()) => {
            rest.join(" ")
        }
        _ => words.join(" "),
    }
}

fn remote(path: &Value) -> Value {
    match path.as_str().filter(|p| tmdb_path(p)) {
        Some(p) => json!(format!("remote:tmdb:{p}")),
        None => json!(""),
    }
}

fn tmdb_path(p: &str) -> bool {
    p.strip_prefix('/')
        .and_then(|p| p.rsplit_once('.'))
        .is_some_and(|(name, ext)| {
            !name.is_empty()
                && name.len() < 100
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                && ["jpg", "png"].contains(&ext)
        })
}

/// What a search answer or a detail page says, in the fields titles have.
fn described(kind: &str, v: &Value) -> Value {
    let (name, original, date) = if kind == "movie" {
        ("title", "original_title", "release_date")
    } else {
        ("name", "original_name", "first_air_date")
    };
    let names = |v: &Value, key: &str| -> Vec<String> {
        v.as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| p[key].as_str().map(str::to_owned))
            .collect()
    };
    let crew: Vec<String> = v["credits"]["crew"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["job"] == "Director")
        .filter_map(|c| c["name"].as_str().map(str::to_owned))
        .take(3)
        .collect();
    let makers = if kind == "movie" {
        crew
    } else {
        names(&v["created_by"], "name")
    };
    let cast: Vec<Value> = v["credits"]["cast"]
        .as_array()
        .into_iter()
        .flatten()
        .take(20)
        .map(|c| json!({ "name": text(c, "name"), "role": text(c, "character") }))
        .collect();
    let studio = names(
        &v[if kind == "movie" {
            "production_companies"
        } else {
            "networks"
        }],
        "name",
    );
    let american = |list: &Value| {
        list["results"]
            .as_array()
            .and_then(|l| l.iter().find(|c| c["iso_3166_1"] == "US"))
            .cloned()
            .unwrap_or_default()
    };
    let certification = if kind == "movie" {
        american(&v["release_dates"])["release_dates"]
            .as_array()
            .and_then(|l| {
                l.iter()
                    .map(|r| text(r, "certification"))
                    .find(|c| !c.is_empty())
            })
            .unwrap_or_default()
            .to_owned()
    } else {
        text(&american(&v["content_ratings"]), "rating").to_owned()
    };
    let mut seasons = Map::new();
    for s in v["seasons"].as_array().into_iter().flatten() {
        if let Some(n) = s["season_number"].as_u64() {
            seasons.insert(n.to_string(), json!({ "name": text(s, "name"), "overview": text(s, "overview"), "poster": remote(&s["poster_path"]) }));
        }
    }
    let mut ids = json!({ "tmdb": v["id"].to_string() });
    if let Some(imdb) = v["imdb_id"].as_str().filter(|i| !i.is_empty()) {
        ids["imdb"] = json!(imdb);
    }
    json!({
        "name": text(v, name), "originalName": text(v, original), "year": year(v, date), "released": text(v, date),
        "overview": text(v, "overview"), "tagline": text(v, "tagline"), "genres": names(&v["genres"], "name"),
        "cast": cast, "director": makers.join(", "), "studio": studio.first().cloned().unwrap_or_default(),
        "certification": certification,
        "rating": v["vote_average"].as_f64().filter(|r| *r > 0.0).map(|r| (r * 10.0).round() / 10.0),
        "ids": ids, "seasons": seasons, "poster": remote(&v["poster_path"]), "backdrop": remote(&v["backdrop_path"]),
    })
}

/// The search answer that is surely meant: the same name, and the year if one is known.
fn pick<'a>(kind: &str, answers: &'a [Value], name: &str, wanted: u32) -> Option<&'a Value> {
    let (own, original, date) = if kind == "movie" {
        ("title", "original_title", "release_date")
    } else {
        ("name", "original_name", "first_air_date")
    };
    let key = plain(name);
    let same = |v: &&Value| plain(text(v, own)) == key || plain(text(v, original)) == key;
    let near = |v: &&Value| wanted == 0 || year(v, date).abs_diff(wanted) <= 1;
    answers
        .iter()
        .find(|v| same(v) && (wanted == 0 || year(v, date) == wanted))
        .or_else(|| answers.iter().find(|v| same(v) && near(v)))
        // Names in another language: the provider knows them, so its first answer from that year.
        .or_else(|| {
            answers
                .first()
                .filter(|v| wanted > 0 && year(v, date) == wanted)
        })
}

impl Online {
    pub fn new(tmdb: Option<String>, contact: Option<String>, base: Option<String>) -> Self {
        Self {
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(20))
                .build()
                .expect("HTTP client"),
            tmdb,
            contact,
            base,
            pace: Mutex::new(None),
        }
    }

    pub fn video(&self) -> bool {
        self.tmdb.is_some()
    }

    pub fn music(&self) -> bool {
        self.contact.is_some()
    }

    fn at(&self, host: &str) -> String {
        self.base
            .clone()
            .unwrap_or_else(|| format!("https://{host}"))
    }

    fn agent(&self) -> String {
        match &self.contact {
            Some(c) => format!("Dar/{} ( {c} )", env!("CARGO_PKG_VERSION")),
            None => format!("Dar/{}", env!("CARGO_PKG_VERSION")),
        }
    }

    async fn json(&self, request: reqwest::RequestBuilder) -> Found<Value> {
        let answer = request
            .header("user-agent", self.agent())
            .header("accept", "application/json")
            .send()
            .await
            .map_err(|_| Failure::Later)?;
        match answer.status() {
            StatusCode::NOT_FOUND | StatusCode::BAD_REQUEST => return Err(Failure::Missing),
            s if !s.is_success() => return Err(Failure::Later),
            _ => {}
        }
        answer.json().await.map_err(|_| Failure::Later)
    }

    async fn tmdb(&self, path: &str, query: &str) -> Found<Value> {
        let key = self.tmdb.as_deref().ok_or(Failure::Missing)?;
        let url = format!(
            "{}/3/{path}?language=en-US{query}",
            self.at("api.themoviedb.org")
        );
        // Both kinds of credential work: the long read token, and the older short key.
        let request = if key.len() > 40 {
            self.client.get(url).bearer_auth(key)
        } else {
            self.client.get(format!("{url}&api_key={}", encode(key)))
        };
        self.json(request).await
    }

    async fn musicbrainz(&self, query: &str) -> Found<Value> {
        let mut last = self.pace.lock().await;
        if let Some(at) = *last {
            tokio::time::sleep_until(at + Duration::from_millis(1100)).await;
        }
        let url = format!(
            "{}/ws/2/release-group/?fmt=json&limit=10&query={}",
            self.at("musicbrainz.org"),
            encode(query)
        );
        let answer = self.json(self.client.get(url)).await;
        *last = Some(Instant::now());
        answer
    }

    /// Everything about one movie or series.
    pub async fn details(&self, kind: &str, id: &str) -> Found<Value> {
        if id.is_empty() || !id.bytes().all(|b| b.is_ascii_digit()) {
            return Err(Failure::Missing);
        }
        let (path, more) = if kind == "movie" {
            ("movie", "credits,release_dates")
        } else {
            ("tv", "credits,content_ratings")
        };
        let v = self
            .tmdb(
                &format!("{path}/{id}"),
                &format!("&append_to_response={more}"),
            )
            .await?;
        Ok(described(kind, &v))
    }

    pub async fn search(&self, kind: &str, name: &str, year: u32) -> Found<Vec<Value>> {
        let (path, field) = if kind == "movie" {
            ("movie", "year")
        } else {
            ("tv", "first_air_date_year")
        };
        let year = if year > 0 {
            format!("&{field}={year}")
        } else {
            String::new()
        };
        let v = self
            .tmdb(
                &format!("search/{path}"),
                &format!("&query={}{year}", encode(name)),
            )
            .await?;
        Ok(v["results"].as_array().cloned().unwrap_or_default())
    }

    /// The titles and texts of some seasons' episodes.
    pub async fn episodes(&self, id: &str, seasons: &[u32]) -> Found<Vec<Value>> {
        let mut out = Vec::new();
        for season in seasons {
            let v = match self.tmdb(&format!("tv/{id}/season/{season}"), "").await {
                Err(Failure::Missing) => continue,
                other => other?,
            };
            for e in v["episodes"].as_array().into_iter().flatten() {
                out.push(json!({
                    "season": season, "number": e["episode_number"], "title": text(e, "name"),
                    "overview": text(e, "overview"), "released": text(e, "air_date"), "still": remote(&e["still_path"]),
                }));
            }
        }
        Ok(out)
    }

    /// What is known about a title: its description, and the episodes of a series.
    async fn look_up(&self, title: &Value) -> Found<(Value, Vec<Value>)> {
        let (kind, name) = (text(title, "kind"), text(title, "name"));
        let year = title["year"].as_u64().unwrap_or(0) as u32;
        if kind == "album" {
            return Ok((
                self.album(name, text(title, "artist"), year).await?,
                Vec::new(),
            ));
        }
        let mut id = text(&title["ids"], "tmdb").to_owned();
        let imdb = text(&title["ids"], "imdb");
        if id.is_empty() && imdb.starts_with("tt") && imdb[2..].bytes().all(|b| b.is_ascii_digit())
        {
            let found = self
                .tmdb(&format!("find/{imdb}"), "&external_source=imdb_id")
                .await?;
            let list = if kind == "movie" {
                "movie_results"
            } else {
                "tv_results"
            };
            if let Some(n) = found[list][0]["id"].as_u64() {
                id = n.to_string();
            }
        }
        if id.is_empty() {
            let mut answers = self.search(kind, name, year).await?;
            if answers.is_empty() && year > 0 {
                // Release years differ between countries.
                answers = self.search(kind, name, 0).await?;
            }
            let found = pick(kind, &answers, name, year).ok_or(Failure::Missing)?;
            id = found["id"].as_u64().ok_or(Failure::Missing)?.to_string();
        }
        let info = self.details(kind, &id).await?;
        let seasons: Vec<u32> = title["seasons"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| s.as_u64().map(|s| s as u32))
            .collect();
        let episodes = if kind == "series" {
            self.episodes(&id, &seasons).await?
        } else {
            Vec::new()
        };
        Ok((info, episodes))
    }

    async fn album(&self, name: &str, artist: &str, year: u32) -> Found<Value> {
        let quoted = |s: &str| s.replace(['"', '\\'], " ");
        if artist.is_empty() {
            return Err(Failure::Missing);
        }
        let query = format!(
            "releasegroup:\"{}\" AND artist:\"{}\"",
            quoted(name),
            quoted(artist)
        );
        let v = self.musicbrainz(&query).await?;
        let credit = |g: &Value| -> String {
            g["artist-credit"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|a| format!("{}{}", text(a, "name"), text(a, "joinphrase")))
                .collect()
        };
        let groups = v["release-groups"].as_array().cloned().unwrap_or_default();
        let same: Vec<&Value> = groups
            .iter()
            .filter(|g| {
                plain(text(g, "title")) == plain(name) && plain(&credit(g)) == plain(artist)
            })
            .collect();
        let found = same
            .iter()
            .find(|g| year > 0 && self::year(g, "first-release-date") == year)
            .or(same.first())
            .ok_or(Failure::Missing)?;
        let id = text(found, "id");
        if !crate::auth::is_uuid(id) {
            return Err(Failure::Missing);
        }
        let date = text(found, "first-release-date");
        Ok(json!({
            "year": self::year(found, "first-release-date"), "released": date, "ids": { "musicbrainz": id },
            "poster": format!("remote:caa:{id}"),
        }))
    }

    /// Where a remote picture is fetched from, near a width.
    fn picture_url(&self, provider: &str, path: &str, width: u32) -> Option<(String, String)> {
        match provider {
            "tmdb" if tmdb_path(path) && self.video() => {
                let size = match width {
                    0..=200 => "w185",
                    201..=500 => "w500",
                    _ => "w1280",
                };
                Some((
                    format!("{}/t/p/{size}{path}", self.at("image.tmdb.org")),
                    format!("tmdb-{size}-{}", &path[1..]),
                ))
            }
            "caa" if crate::auth::is_uuid(path) && self.music() => {
                let size = match width {
                    0..=250 => 250,
                    251..=500 => 500,
                    _ => 1200,
                };
                Some((
                    format!(
                        "{}/release-group/{path}/front-{size}",
                        self.at("coverartarchive.org")
                    ),
                    format!("caa-{size}-{path}"),
                ))
            }
            _ => None,
        }
    }
}

impl Inner {
    /// A remote picture from the cache, fetched if it is not there.
    pub async fn remote_picture(&self, provider: &str, path: &str, width: u32) -> Option<PathBuf> {
        let (url, name) = self.online.picture_url(provider, path, width)?;
        let file = self.cache.remote(&name);
        let none = self.cache.remote(&format!("{name}.none"));
        if fresh(&file, KEEP).await {
            return Some(file);
        }
        if fresh(&none, Duration::from_secs(7 * 86_400)).await {
            return None;
        }
        let answer = self
            .online
            .client
            .get(url)
            .header("user-agent", self.online.agent())
            .send()
            .await
            .ok()?;
        if answer.status() == StatusCode::NOT_FOUND {
            let _ = write_atomic(&none, b"").await;
            return None;
        }
        let kind = answer.headers().get("content-type")?.to_str().ok()?;
        if !answer.status().is_success() || !kind.starts_with("image/") || kind.contains("svg") {
            return None;
        }
        let mut data = Vec::new();
        let mut body = answer.bytes_stream();
        while let Some(part) = body.next().await {
            data.extend_from_slice(&part.ok()?);
            if data.len() > PICTURE {
                return None;
            }
        }
        write_atomic(&file, &data).await.ok()?;
        Some(file)
    }

    /// Looks up titles nobody asked about yet, or not for a long time. Returns whether to go on
    /// soon.
    async fn enrich(&self) -> Result<bool> {
        let mut kinds = Vec::new();
        if self.online.video() {
            kinds.extend(["movie", "series"]);
        }
        if self.online.music() {
            kinds.push("album");
        }
        if kinds.is_empty() {
            return Ok(false);
        }
        let now = crate::media::now_ms();
        let before = now - AGAIN.as_millis() as f64;
        let worker = |operation: &'static str, document: Value| async move {
            self.db
                .call(
                    "service_media_worker",
                    json!([operation, document.to_string()]),
                )
                .await
        };
        worker("expire", json!({ "before": now - KEEP.as_millis() as f64 })).await?;
        let list = worker(
            "unchecked",
            json!({ "kinds": kinds, "before": before, "limit": 20 }),
        )
        .await?;
        let titles = list["titles"].as_array().cloned().unwrap_or_default();
        for title in &titles {
            let mut document = json!({ "id": title["id"], "result": "missing" });
            match self.online.look_up(title).await {
                Ok((info, episodes)) => {
                    document["result"] = json!("found");
                    document["info"] = info;
                    document["episodes"] = json!(episodes);
                }
                Err(Failure::Missing) => {}
                Err(Failure::Later) => return Ok(false),
            }
            if let Err(e) = worker("enrich", document).await {
                if e.code != "operationTooLarge" {
                    return Err(e);
                }
                worker("enrich", json!({ "id": title["id"], "result": "missing" })).await?;
            }
        }
        Ok(titles.len() == 20)
    }

    /// Fix match: what the providers know under a name.
    pub async fn online_search(&self, kind: &str, name: &str, year: u32) -> Result<Value> {
        if !["movie", "series"].contains(&kind) || name.trim().is_empty() || name.len() > 300 {
            return Err(AppError::invalid());
        }
        if !self.online.video() {
            return Ok(json!({ "items": [] }));
        }
        let answers = match self.online.search(kind, name, year).await {
            Ok(a) => a,
            Err(Failure::Missing) => Vec::new(),
            Err(Failure::Later) => {
                return Err(AppError::with(
                    "onlineUnavailable",
                    502,
                    "The online service did not answer. Try again later.",
                ));
            }
        };
        let items: Vec<Value> = answers
            .iter()
            .take(12)
            .map(|v| {
                let info = described(kind, v);
                let art = info["poster"]
                    .as_str()
                    .and_then(|p| p.strip_prefix("remote:tmdb:/"));
                json!({
                    "name": info["name"], "year": info["year"], "overview": info["overview"],
                    "art": art.map(|p| format!("/api/v1/videos/online/{p}")), "info": info,
                })
            })
            .collect();
        Ok(json!({ "items": items }))
    }

    /// A chosen search answer with everything a detail page adds.
    pub async fn online_details(&self, kind: &str, info: &Value) -> Option<Value> {
        self.online
            .details(kind, text(&info["ids"], "tmdb"))
            .await
            .ok()
    }
}

async fn fresh(file: &std::path::Path, age: Duration) -> bool {
    tokio::fs::metadata(file)
        .await
        .ok()
        .and_then(|m| m.modified().ok())
        .is_some_and(|at| at.elapsed().is_ok_and(|e| e < age))
}

/// Works through new titles, and rests when there are none or a service is not answering.
pub async fn online_loop(inner: Arc<Inner>) {
    if !inner.online.video() && !inner.online.music() {
        return;
    }
    loop {
        let more = inner.enrich().await.unwrap_or(false);
        let rest = Duration::from_secs(if more { 1 } else { 300 });
        tokio::select! {
            () = inner.look_up.notified() => {}
            () = tokio::time::sleep(rest) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_only_what_is_surely_meant() {
        let answers = [
            json!({ "id": 1, "title": "Tidewater Blues", "release_date": "2019-03-01" }),
            json!({ "id": 2, "title": "The Tidewater", "release_date": "2004-03-01" }),
            json!({ "id": 3, "title": "Tidewater", "release_date": "2018-12-30" }),
        ];
        let id =
            |name, year| pick("movie", &answers, name, year).map(|v| v["id"].as_u64().unwrap());
        assert_eq!(id("Tidewater", 2018), Some(3));
        assert_eq!(
            id("Tide-Water", 2019),
            Some(1),
            "the first answer from that year"
        );
        assert_eq!(id("tidewater", 2017), Some(3), "one year off");
        assert_eq!(id("Tidewater", 0), Some(2));
        assert_eq!(id("Another Name", 0), None);
        assert_eq!(plain("The Low-Tides & Co."), "low tides and co");
        assert_eq!(plain("The"), "the");
    }

    #[test]
    fn reads_a_detail_page() {
        let v = described(
            "movie",
            &json!({
                "id": 7, "title": "Tidewater", "release_date": "2019-03-01", "overview": "A pilot.", "imdb_id": "tt123",
                "genres": [{ "name": "Drama" }], "vote_average": 7.123, "poster_path": "/abC1.jpg", "backdrop_path": "/../x.jpg",
                "production_companies": [{ "name": "Fixture Films" }],
                "credits": { "cast": [{ "name": "Nadia", "character": "Maren" }], "crew": [{ "job": "Director", "name": "Ada" }, { "job": "Editor", "name": "Bo" }] },
                "release_dates": { "results": [{ "iso_3166_1": "US", "release_dates": [{ "certification": "" }, { "certification": "PG" }] }] },
            }),
        );
        assert_eq!(
            (&v["year"], &v["rating"], &v["certification"]),
            (&json!(2019), &json!(7.1), &json!("PG"))
        );
        assert_eq!(
            (&v["director"], &v["studio"]),
            (&json!("Ada"), &json!("Fixture Films"))
        );
        assert_eq!(v["ids"], json!({ "tmdb": "7", "imdb": "tt123" }));
        assert_eq!(
            (&v["poster"], &v["backdrop"]),
            (&json!("remote:tmdb:/abC1.jpg"), &json!(""))
        );
    }

    #[test]
    fn remote_pictures_come_from_known_places_only() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let o = Online::new(Some("k".into()), None, None);
        assert_eq!(
            o.picture_url("tmdb", "/a.jpg", 480).unwrap().0,
            "https://image.tmdb.org/t/p/w500/a.jpg"
        );
        for (provider, path) in [
            ("tmdb", "/../a.jpg"),
            ("tmdb", "a.jpg"),
            ("tmdb", "/a.svg"),
            ("caa", "x"),
            ("http", "/a.jpg"),
        ] {
            assert!(
                o.picture_url(provider, path, 480).is_none(),
                "{provider} {path}"
            );
        }
    }
}
