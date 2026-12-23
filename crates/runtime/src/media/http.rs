//! `/api/v1/videos` and `/api/v1/audio`. Every request for bytes asks the module again whether
//! this viewer may see the file, so a revoked grant ends playback at the next segment.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::Response;
use serde_json::{Map, Value, json};

use super::MediaRuntime;
use super::assets::Source;
use super::cache::touch;
use super::play::{self, Browser, Route, Wish};
use super::stream::{Variant, Viewer};
use crate::auth::is_uuid;
use crate::blobs::{media_source, send_local_file};
use crate::error::{AppError, Result};
use crate::http::{Runtime, body_object, json_response, ok};
use crate::root::uuid;

/// Module operations that change nothing.
const READS: [&str; 17] = [
    "overview", "titles", "title", "files", "item", "file", "art", "tracks", "artists", "artist",
    "genres", "list", "lists", "queue", "mixes", "tags", "season",
];
/// Addresses carry the version of what they show, but permission is checked every time.
const PRIVATE: &str = "private, no-cache";

fn query_document(query: &HashMap<String, String>) -> Value {
    let mut out = Map::new();
    for (k, v) in query {
        let value = match k.as_str() {
            "offset" | "limit" => v.parse::<f64>().map_or(json!(v), |n| json!(n)),
            _ => json!(v),
        };
        out.insert(k.clone(), value);
    }
    Value::Object(out)
}

fn preparing() -> Response {
    let mut r = json_response(&json!({ "state": "preparing" }), StatusCode::ACCEPTED);
    r.headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from_static("3"));
    r
}

pub(super) struct Request<'a> {
    pub(super) media: &'a MediaRuntime,
    pub(super) app: &'static str,
    pub(super) method: &'a Method,
    pub(super) query: &'a HashMap<String, String>,
    pub(super) headers: &'a HeaderMap,
    pub(super) session: &'a str,
    pub(super) account: &'a str,
}

impl MediaRuntime {
    pub(super) async fn call(
        &self,
        session: &str,
        app: &str,
        operation: &str,
        document: Value,
    ) -> Result<Value> {
        self.inner
            .db
            .operation(
                "service_media",
                operation,
                &READS,
                json!([session, app, operation, document.to_string()]),
            )
            .await
    }

    /// A file this viewer may play, with its facts and where its bytes are.
    pub(super) async fn file(&self, session: &str, app: &str, id: &str) -> Result<Value> {
        self.call(session, app, "file", json!({ "id": id })).await
    }

    fn blob(&self, value: &Value) -> Result<PathBuf> {
        media_source(
            &self.inner.root,
            value["blobId"].as_str().unwrap_or_default(),
        )
    }
}

impl Request<'_> {
    async fn call(&self, operation: &str, document: Value) -> Result<Value> {
        self.media
            .call(self.session, self.app, operation, document)
            .await
    }

    async fn read(&self, operation: &str) -> Result<Response> {
        ok(self.call(operation, query_document(self.query)).await?)
    }

    async fn send(&self, file: &Path, kind: &str, tag: &str) -> Result<Response> {
        send_local_file(
            self.method,
            self.headers,
            file,
            kind,
            &format!("\"{tag}\""),
            PRIVATE,
        )
        .await
        .map_err(|_| AppError::not_found())
    }

    /// A title's or file's picture in the size asked for.
    pub(super) async fn picture(&self, id: &str, kind: &str) -> Result<Response> {
        let art = self.call("art", json!({ "id": id, "kind": kind })).await?;
        let width = match self.query.get("size").map(String::as_str) {
            Some("small") => 200,
            Some("large") => 1600,
            _ if kind == "backdrop" => 1600,
            _ => 480,
        };
        let blob = art["blobId"].as_str().unwrap_or_default().to_owned();
        let (source, name) = match art["source"].as_str().unwrap_or_default() {
            "blob" => (Source::Image(self.media.blob(&art)?), "picture"),
            "embedded" => (Source::Embedded(self.media.blob(&art)?), "embedded"),
            "frame" => (
                Source::Frame {
                    file: self.media.blob(&art)?,
                    duration: art["duration"].as_f64().unwrap_or(0.0),
                },
                "frame",
            ),
            "remote" => {
                let (provider, path) = (
                    art["provider"].as_str().unwrap_or_default(),
                    art["path"].as_str().unwrap_or_default(),
                );
                let file = self.media.inner.remote_picture(provider, path, width).await;
                let file = file.ok_or_else(AppError::not_found)?;
                let name = file.file_name().unwrap_or_default().to_string_lossy();
                return self.send(&file, "image/jpeg", &name).await;
            }
            _ => return Err(AppError::not_found()),
        };
        let file = self
            .media
            .inner
            .assets
            .picture(&blob, source, name, width)
            .await
            .ok_or_else(AppError::not_found)?;
        self.send(&file, "image/webp", &format!("{blob}-{name}-{width}"))
            .await
    }

    /// Plans a playback: how to play the file here, and what the menus offer.
    async fn play(&self, id: &str, body: &Map<String, Value>) -> Result<Response> {
        let file = self.media.file(self.session, self.app, id).await?;
        let facts = &file["facts"];
        if facts["video"].is_null() {
            return Err(AppError::with(
                "unsupportedFormat",
                415,
                "Dar cannot read a picture in this file.",
            ));
        }
        let gpu = self.media.inner.streams.gpu();
        let index = |v: Option<&Value>| v.and_then(Value::as_u64).map(|v| v as u32);
        let burn = body
            .get("subtitle")
            .and_then(Value::as_str)
            .and_then(|s| s.strip_prefix('e'))
            .and_then(|s| s.parse::<u32>().ok());
        let wish = Wish {
            audio: index(body.get("audio")),
            height: body
                .get("quality")
                .and_then(Value::as_str)
                .and_then(|q| q.parse().ok()),
            burn: burn.filter(|_| body.get("burn") == Some(&json!(true))),
        };
        let browser = Browser::read(body.get("browser").unwrap_or(&Value::Null));
        let base = format!("/api/v1/videos/items/{id}");
        let playback = body
            .get("playback")
            .and_then(Value::as_str)
            .filter(|p| is_uuid(p))
            .map_or_else(uuid, str::to_owned);
        let position = body.get("position").and_then(Value::as_f64).unwrap_or(0.0);
        let mut route = play::choose(facts, &browser, &wish, gpu, true);
        let source = self.media.blob(&file)?;
        let blob = file["blobId"].as_str().unwrap_or_default();
        // A picture that is copied needs a keyframe list. Without one, convert.
        if let Route::Stream(v) = &route {
            match self.media.inner.streams.open(&source, blob, facts, v).await {
                Ok(_) => {}
                Err(e) if e.code == "notSeekable" => {
                    route = play::choose(facts, &browser, &wish, gpu, false);
                }
                Err(e) => return Err(e),
            }
        }
        let mut answer = match &route {
            Route::File(kind) => json!({
                "mode": "direct", "type": "file", "url": format!("{base}/file"), "mime": kind,
            }),
            Route::Stream(v) => {
                let key = self
                    .media
                    .inner
                    .streams
                    .open(&source, blob, facts, v)
                    .await?;
                let starts = self.media.inner.streams.starts(&key);
                json!({
                    "mode": if v.picture == super::stream::Picture::Copy { "remux" } else { "transcode" },
                    "type": "hls", "url": format!("{base}/hls/{v}/index.m3u8?p={playback}"),
                    "base": format!("{base}/hls/{v}/"), "segments": starts, "variant": v.to_string(),
                    "burned": v.burn.map(|b| format!("e{b}")),
                })
            }
        };
        let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
        let mut subtitles: Vec<Value> = Vec::new();
        for s in file["identity"]["subtitles"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let side = s["fileId"].as_str().unwrap_or_default();
            if file["sidecars"].get(side).is_some() {
                subtitles.push(json!({
                    "id": format!("s{side}"), "label": text(&s["label"]), "language": text(&s["language"]),
                    "forced": s["forced"] == true, "kind": "text", "source": "file", "format": text(&s["format"]),
                    "url": format!("{base}/subtitles/s{side}.vtt"),
                }));
            }
        }
        for s in facts["subtitles"].as_array().into_iter().flatten() {
            let i = &s["index"];
            let label = s["label"].as_str().filter(|l| !l.is_empty());
            subtitles.push(json!({
                "id": format!("e{i}"), "label": label.unwrap_or("Subtitles"), "language": text(&s["language"]),
                "forced": s["forced"] == true, "default": s["default"] == true, "kind": s["kind"], "source": "embedded", "format": s["codec"],
                "url": if s["kind"] == "image" { Value::Null } else { json!(format!("{base}/subtitles/e{i}.vtt")) },
            }));
        }
        let rest = json!({
            "playback": playback, "duration": facts["duration"], "position": position,
            "audio": facts["audio"], "audioIndex": wish.audio.or_else(|| play::default_audio(facts)),
            "subtitles": subtitles, "qualities": play::qualities(facts, gpu), "chapters": facts["chapters"],
            "width": facts["width"], "height": facts["height"], "previews": format!("{base}/previews"),
            "gpu": gpu,
        });
        if let (Value::Object(a), Value::Object(b)) = (&mut answer, rest) {
            a.extend(b);
        }
        ok(answer)
    }

    async fn stream(&self, id: &str, variant: &str, part: &str) -> Result<Response> {
        let file = self.media.file(self.session, self.app, id).await?;
        let facts = &file["facts"];
        let variant = Variant::parse(variant, facts).ok_or_else(AppError::not_found)?;
        let playback = self
            .query
            .get("p")
            .filter(|p| is_uuid(p))
            .ok_or_else(AppError::invalid)?;
        let viewer = Viewer {
            account: self.account.to_owned(),
            playback: playback.clone(),
        };
        let streams = &self.media.inner.streams;
        let source = self.media.blob(&file)?;
        let blob = file["blobId"].as_str().unwrap_or_default();
        let key = streams.open(&source, blob, facts, &variant).await?;
        let near = self
            .query
            .get("near")
            .and_then(|n| n.parse().ok())
            .unwrap_or(0);
        match part {
            "index.m3u8" => {
                let text = streams.playlist(&key, playback)?;
                Ok(Response::builder()
                    .header(header::CONTENT_TYPE, "application/vnd.apple.mpegurl")
                    .header(header::CACHE_CONTROL, "no-store")
                    .body(Body::from(text))
                    .expect("playlist"))
            }
            // For Media Source Extensions, which must know the codecs before the first bytes.
            "codecs" => {
                let (_, codecs) = streams.init(&key, &viewer, near).await?;
                ok(json!({ "mime": format!("video/mp4; codecs=\"{codecs}\"") }))
            }
            "init.mp4" => {
                let (path, _) = streams.init(&key, &viewer, near).await?;
                self.send(&path, "video/mp4", &format!("{key}-init")).await
            }
            _ => {
                let n = part
                    .strip_suffix(".m4s")
                    .and_then(|n| n.parse().ok())
                    .ok_or_else(AppError::not_found)?;
                let path = streams.segment(&key, n, &viewer).await?;
                if let Some(dir) = path.parent() {
                    touch(dir);
                }
                self.send(&path, "video/mp4", &format!("{key}-{n}")).await
            }
        }
    }

    async fn subtitle(&self, id: &str, name: &str) -> Result<Response> {
        let file = self.media.file(self.session, self.app, id).await?;
        let name = name.strip_suffix(".vtt").ok_or_else(AppError::not_found)?;
        let assets = &self.media.inner.assets;
        let path = if let Some(side) = name.strip_prefix('s') {
            let entry = file["sidecars"].get(side).ok_or_else(AppError::not_found)?;
            let language = file["identity"]["subtitles"]
                .as_array()
                .and_then(|l| l.iter().find(|s| s["fileId"] == side))
                .and_then(|s| s["language"].as_str())
                .unwrap_or_default();
            let blob = entry["blobId"].as_str().unwrap_or_default();
            assets
                .sidecar_subtitle(blob, &self.media.blob(entry)?, language)
                .await
        } else {
            let index = name
                .strip_prefix('e')
                .and_then(|i| i.parse().ok())
                .ok_or_else(AppError::not_found)?;
            let known = file["facts"]["subtitles"].as_array().is_some_and(|l| {
                l.iter()
                    .any(|s| s["index"] == index && s["kind"] != "image")
            });
            if !known {
                return Err(AppError::not_found());
            }
            let blob = file["blobId"].as_str().unwrap_or_default();
            match assets
                .embedded_subtitle(blob, &self.media.blob(&file)?, &file["facts"], index)
                .await
            {
                None => return Ok(preparing()),
                Some(path) => path,
            }
        };
        let path = path.ok_or_else(|| {
            AppError::with(
                "conversionFailed",
                502,
                "These subtitles could not be read.",
            )
        })?;
        let tag = format!("{}-{name}", file["blobId"].as_str().unwrap_or_default());
        self.send(&path, "text/vtt; charset=utf-8", &tag).await
    }

    async fn previews(&self, id: &str, sheet: Option<&str>) -> Result<Response> {
        let file = self.media.file(self.session, self.app, id).await?;
        let blob = file["blobId"].as_str().unwrap_or_default();
        let assets = &self.media.inner.assets;
        match sheet {
            None => {
                let source = self.media.blob(&file)?;
                match assets.previews(blob, &source, &file["facts"]).await {
                    Some(index) => ok(index),
                    None => Ok(preparing()),
                }
            }
            Some(name) => {
                let n = name
                    .strip_suffix(".jpg")
                    .and_then(|n| n.parse().ok())
                    .ok_or_else(AppError::not_found)?;
                let path = assets
                    .preview_sheet(blob, n)
                    .await
                    .ok_or_else(AppError::not_found)?;
                self.send(&path, "image/jpeg", &format!("{blob}-previews-{n}"))
                    .await
            }
        }
    }

    /// Where the intro and the credits are.
    async fn markers(&self, id: &str) -> Result<Response> {
        let file = self.media.file(self.session, self.app, id).await?;
        let near = self.call("season", json!({ "id": id })).await?;
        let mut others = Vec::new();
        for e in near["episodes"].as_array().into_iter().flatten() {
            let blob = e["blobId"].as_str().unwrap_or_default().to_owned();
            others.push((
                blob,
                self.media.blob(e)?,
                e["duration"].as_f64().unwrap_or(0.0),
            ));
        }
        let blob = file["blobId"].as_str().unwrap_or_default();
        let source = self.media.blob(&file)?;
        let assets = &self.media.inner.assets;
        match assets.markers(blob, &source, &file["facts"], others).await {
            Some(markers) => ok(json!({ "markers": markers })),
            None => Ok(preparing()),
        }
    }

    /// An audio file in a form browsers play: itself, or AAC made from it.
    async fn sound(&self, id: &str) -> Result<Response> {
        let file = self.media.file(self.session, self.app, id).await?;
        let facts = &file["facts"];
        let blob = file["blobId"].as_str().unwrap_or_default();
        let codec = facts["audio"][0]["codec"].as_str().unwrap_or_default();
        let kind = match (facts["container"].as_str().unwrap_or_default(), codec) {
            ("mp3", _) => Some("audio/mpeg"),
            ("mp4" | "mov", "aac") => Some("audio/mp4"),
            ("aac", _) => Some("audio/aac"),
            ("flac", _) => Some("audio/flac"),
            ("wav", c) if c.starts_with("pcm_") => Some("audio/wav"),
            // Safari plays neither in Ogg; it asks for the converted form.
            ("ogg", "opus" | "vorbis" | "flac") => Some("audio/ogg"),
            ("webm" | "matroska", "opus" | "vorbis") => Some("audio/webm"),
            _ => None,
        };
        let source = self.media.blob(&file)?;
        if let Some(kind) = kind.filter(|_| !self.query.contains_key("aac")) {
            return self.send(&source, kind, blob).await;
        }
        match self
            .media
            .inner
            .assets
            .sound(blob, &source, "m4a", 256)
            .await
        {
            None => Ok(preparing()),
            Some(None) => Err(AppError::with(
                "conversionFailed",
                502,
                "This file could not be converted for playback.",
            )),
            Some(Some(path)) => self.send(&path, "audio/mp4", &format!("{blob}-aac")).await,
        }
    }

    /// An audio file for an app that plays most formats: the file, or `format` when it asks for
    /// one or for less than the file has.
    pub(super) async fn sound_for_app(
        &self,
        id: &str,
        format: Option<&str>,
        most: u32,
    ) -> Result<Response> {
        let file = self.media.file(self.session, self.app, id).await?;
        let (facts, blob) = (&file["facts"], file["blobId"].as_str().unwrap_or_default());
        let source = self.media.blob(&file)?;
        let own = facts["bitrate"].as_f64().unwrap_or(0.0) / 1000.0;
        let held = match facts["container"].as_str().unwrap_or_default() {
            "mp4" | "mov" | "aac" => "m4a",
            "ogg" => "opus",
            other => other,
        };
        let less = most > 0 && own > f64::from(most) * 1.05;
        if !less && format.is_none_or(|f| f == held) {
            let kind = play::mime(facts, file["name"].as_str().unwrap_or_default());
            return self.send(&source, kind, blob).await;
        }
        let format = format.unwrap_or("mp3");
        let kbps = [64, 96, 128, 160, 192, 256, 320]
            .into_iter()
            .rfind(|k| most == 0 && *k <= 256 || *k <= most)
            .unwrap_or(64);
        let mime = match format {
            "mp3" => "audio/mpeg",
            "opus" => "audio/ogg",
            _ => "audio/mp4",
        };
        // Apps wait for sound rather than ask again. An audiobook can take minutes.
        for _ in 0..15 {
            let assets = &self.media.inner.assets;
            match assets.sound(blob, &source, format, kbps).await {
                None => {}
                Some(None) => break,
                Some(Some(path)) => {
                    let tag = format!("{blob}-{kbps}-{format}");
                    return self.send(&path, mime, &tag).await;
                }
            }
        }
        Err(AppError::with(
            "conversionFailed",
            502,
            "This file could not be converted for playback.",
        ))
    }

    async fn lyrics(&self, id: &str) -> Result<Response> {
        ok(self.lyrics_of(id).await?)
    }

    pub(super) async fn lyrics_of(&self, id: &str) -> Result<Value> {
        let file = self.media.file(self.session, self.app, id).await?;
        let mut text = String::new();
        if let Some(side) = file["identity"]["lyrics"][0]["fileId"].as_str()
            && let Some(entry) = file["sidecars"].get(side)
            && entry["size"].as_f64().unwrap_or(0.0) < 1e6
        {
            let data = tokio::fs::read(self.media.blob(entry)?)
                .await
                .unwrap_or_default();
            text = String::from_utf8_lossy(&data).into_owned();
        }
        if text.trim().is_empty() {
            text = file["facts"]["lyrics"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
        }
        Ok(read_lyrics(&text))
    }
}

/// Lyrics as lines, with their times where the text has them.
fn read_lyrics(text: &str) -> Value {
    let mut lines: Vec<(Option<f64>, String)> = Vec::new();
    let mut offset = 0.0;
    for raw in text.trim_start_matches('\u{feff}').lines().take(5000) {
        let mut rest = raw.trim();
        let mut times = Vec::new();
        while let Some((tag, after)) = rest.strip_prefix('[').and_then(|r| r.split_once(']')) {
            let time = tag.split_once(':').and_then(|(m, s)| {
                Some(
                    m.trim().parse::<f64>().ok()? * 60.0
                        + s.trim().replace(':', ".").parse::<f64>().ok()?,
                )
            });
            match time {
                Some(t) => times.push(t),
                None if tag.to_lowercase().starts_with("offset:") => {
                    offset = tag[7..].trim().parse::<f64>().unwrap_or(0.0) / 1000.0;
                }
                // [ar:…] and the like describe the file. Anything else is a line of its own.
                None if tag.contains(':') => {}
                None => break,
            }
            rest = after.trim();
        }
        // Word-by-word times are left out.
        let mut line = String::new();
        let mut inside = false;
        for c in rest.chars() {
            match c {
                '<' if rest.contains(':') => inside = true,
                '>' if inside => inside = false,
                c if !inside => line.push(c),
                _ => {}
            }
        }
        if times.is_empty() {
            if !raw.trim().starts_with('[') || !line.is_empty() {
                lines.push((None, line));
            }
        } else {
            lines.extend(
                times
                    .iter()
                    .map(|t| (Some((t - offset).max(0.0)), line.clone())),
            );
        }
    }
    let synced = lines.iter().any(|l| l.0.is_some());
    if synced {
        lines.retain(|l| l.0.is_some());
        lines.sort_by(|a, b| a.0.unwrap_or(0.0).total_cmp(&b.0.unwrap_or(0.0)));
    }
    while lines.last().is_some_and(|l| l.1.trim().is_empty()) {
        lines.pop();
    }
    json!({ "synced": synced, "lines": lines.iter().map(|(t, l)| json!({ "time": t, "text": l.trim() })).collect::<Vec<_>>() })
}

#[allow(clippy::too_many_arguments)]
pub async fn handle_http(
    runtime: &Runtime,
    media: &MediaRuntime,
    method: &Method,
    path: &str,
    query: &HashMap<String, String>,
    headers: &HeaderMap,
    session: &str,
    account: &str,
    body: Body,
) -> Result<Response> {
    let path = path.strip_prefix("/api/v1/").unwrap_or_default();
    let (app, route) = path.split_once('/').unwrap_or((path, ""));
    let r = Request {
        media,
        app: if app == "audio" { "audio" } else { "videos" },
        method,
        query,
        headers,
        session,
        account,
    };
    let parts: Vec<&str> = route.split('/').collect();
    let reading = *method == Method::GET || *method == Method::HEAD;
    if reading {
        return match parts[..] {
            ["overview"] => {
                media.kick(false);
                let mut v = r.call("overview", query_document(query)).await?;
                let online = &media.inner.online;
                v["online"] = json!({ "video": online.video(), "music": online.music() });
                ok(v)
            }
            [
                op @ ("titles" | "files" | "tracks" | "artists" | "artist" | "genres" | "lists"
                | "queue" | "mixes"),
            ] => r.read(op).await,
            ["titles", id] => ok(r.call("title", json!({ "id": id })).await?),
            ["titles", id, "art"] => r.picture(id, "poster").await,
            ["titles", id, "backdrop"] => r.picture(id, "backdrop").await,
            ["titles", id, "seasons", n] => r.picture(id, &format!("season{n}")).await,
            ["search"] if r.app == "videos" => {
                let q = |k: &str| query.get(k).map(String::as_str).unwrap_or_default();
                let year = q("year").parse().unwrap_or(0);
                ok(media
                    .inner
                    .online_search(q("kind"), q("query"), year)
                    .await?)
            }
            // The posters of search answers. The browser never talks to the service itself.
            ["online", name] if r.app == "videos" => {
                let file = media
                    .inner
                    .remote_picture("tmdb", &format!("/{name}"), 200)
                    .await;
                let file = file.ok_or_else(AppError::not_found)?;
                r.send(&file, "image/jpeg", name).await
            }
            ["lists", id] => ok(r.call("list", json!({ "id": id })).await?),
            ["items", id] => ok(r.call("item", json!({ "id": id })).await?),
            ["items", id, "art"] => r.picture(id, "item").await,
            ["items", id, "file"] => {
                let file = media.file(session, r.app, id).await?;
                let kind = play::mime(&file["facts"], file["name"].as_str().unwrap_or_default());
                let blob = file["blobId"].as_str().unwrap_or_default();
                r.send(&media.blob(&file)?, kind, blob).await
            }
            ["items", id, "hls", variant, part] if r.app == "videos" => {
                r.stream(id, variant, part).await
            }
            ["items", id, "subtitles", name] => r.subtitle(id, name).await,
            ["items", id, "previews"] => r.previews(id, None).await,
            ["items", id, "previews", n] => r.previews(id, Some(n)).await,
            ["items", id, "markers"] if r.app == "videos" => r.markers(id).await,
            ["items", id, "sound"] => r.sound(id).await,
            ["items", id, "lyrics"] => r.lyrics(id).await,
            _ => Err(AppError::not_found()),
        };
    }
    let mut p = body_object(body, 1024 * 1024, headers).await?;
    let with = |mut p: Map<String, Value>, key: &str, id: &str| {
        p.insert(key.into(), json!(id));
        Value::Object(p)
    };
    let (operation, document) = match (method.as_str(), &parts[..]) {
        ("POST", ["items", id, "play"]) if r.app == "videos" => return r.play(id, &p).await,
        ("POST", ["playback", id, "stop"]) => {
            media.inner.streams.stop(id);
            return ok(json!({ "stopped": true }));
        }
        ("POST", ["items", id, "writeTags"]) if r.app == "audio" => {
            return ok(media.write_tags(&runtime.blobs, session, id).await?);
        }
        ("PUT", ["items", id, "state"]) => ("saveState", with(p, "id", id)),
        ("POST", ["watched"]) => ("setWatched", Value::Object(p)),
        ("PATCH", ["titles", id]) => ("editTitle", with(p, "id", id)),
        ("POST", ["identify"]) => {
            let kind = p
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            // A search answer is short; the detail page has the cast and the rest.
            if let Some(info) = p.get("info").filter(|i| i.is_object())
                && let Some(full) = media.inner.online_details(&kind, info).await
            {
                p.insert("info".into(), full);
            }
            ("identify", Value::Object(p))
        }
        ("POST", ["watchlist"]) => ("watchlist", Value::Object(p)),
        // Several IDs do not fit in an address.
        ("POST", ["tags"]) => ("tags", Value::Object(p)),
        ("PATCH", ["tags"]) => ("editTags", Value::Object(p)),
        ("POST", ["resetEdits"]) => ("resetEdits", Value::Object(p)),
        ("POST", ["queue"]) => ("queue", Value::Object(p)),
        ("POST", ["lists"]) => {
            p.remove("id");
            ("saveList", Value::Object(p))
        }
        ("PUT", ["lists", id]) => ("saveList", with(p, "id", id)),
        ("DELETE", ["lists", id]) => ("deleteList", with(p, "id", id)),
        ("POST", ["lists", id, "add"]) => ("addToList", with(p, "id", id)),
        ("POST", ["lists", id, "remove"]) => ("removeFromList", with(p, "id", id)),
        ("POST", ["lists", id, "move"]) => ("moveInList", with(p, "id", id)),
        _ => return Err(AppError::not_found()),
    };
    let done = r.call(operation, document).await?;
    if operation == "identify" {
        media.inner.look_up.notify_one();
    }
    ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lyrics_with_and_without_times() {
        let v = read_lyrics(
            "[ar:Nadia]\n[offset:500]\n[00:42.50]Low fog\n[01:10.00][00:56.00]Every halyard\n[02:00.00]\n",
        );
        assert_eq!(v["synced"], true);
        assert_eq!(v["lines"][0], json!({ "time": 42.0, "text": "Low fog" }));
        assert_eq!(
            (&v["lines"][1]["time"], &v["lines"][2]["time"]),
            (&json!(55.5), &json!(69.5))
        );
        let v = read_lyrics("[Chorus]\nWarm light\n\nNo hurry\n");
        assert_eq!(v["synced"], false);
        assert_eq!(v["lines"][0]["text"], "[Chorus]");
        assert_eq!(v["lines"].as_array().unwrap().len(), 4);
        assert_eq!(read_lyrics("")["lines"], json!([]));
        assert_eq!(
            read_lyrics("[00:01.00]<00:01.00>Low <00:01.50>fog")["lines"][0]["text"],
            "Low fog"
        );
    }
}
