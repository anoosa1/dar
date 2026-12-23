//! Data shapes, URL routing helpers, and formatting utilities for Dar Videos.

use std::collections::HashMap;

use serde::Deserialize;
use serde_json::Value;

use crate::ui::window;

pub const API: &str = "/api/v1/videos";

pub const DEFAULT_MOVIES_FOLDER: &str = "videos/movies";
pub const DEFAULT_SERIES_FOLDER: &str = "videos/series";
pub const DEFAULT_HOME_FOLDER: &str = "videos/home";

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct VideoState {
    pub position: f64,
    pub duration: f64,
    pub finished: bool,
    pub plays: u32,
    pub played_at: f64,
}

impl VideoState {
    pub fn progress_pct(&self, fallback_duration: f64) -> f64 {
        if self.finished {
            return 100.0;
        }
        let dur = if self.duration > 0.0 {
            self.duration
        } else {
            fallback_duration
        };
        if dur <= 0.0 || self.position <= 0.0 {
            0.0
        } else {
            (self.position / dur * 100.0).clamp(0.0, 100.0)
        }
    }

    pub fn resumable(&self, fallback_duration: f64) -> bool {
        !self.finished && self.position > 1.0 && self.progress_pct(fallback_duration) < 95.0
    }
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct VideoItem {
    pub id: String,
    pub section: String,
    pub title_id: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub genre: String,
    pub year: u32,
    pub season: u32,
    pub number: u32,
    pub number_end: u32,
    pub duration: f64,
    pub width: f64,
    pub height: f64,
    pub container: String,
    pub video: String,
    pub audio: String,
    pub matched: String,
    pub error: String,
    pub folder: String,
    pub added_at: f64,
    pub shared: bool,
    pub revision: u64,
    pub state: Option<VideoState>,
    pub art: String,
    pub name: String,
    pub size: f64,
    pub modified_at: f64,
    pub edition: String,
    pub hdr: String,
    pub overview: String,
    pub released: String,
}

impl VideoItem {
    pub fn unreadable(&self) -> bool {
        !self.error.is_empty()
    }

    pub fn watched(&self) -> bool {
        self.state.as_ref().is_some_and(|s| s.finished)
    }

    pub fn progress_pct(&self) -> f64 {
        self.state
            .as_ref()
            .map_or(0.0, |s| s.progress_pct(self.duration))
    }

    pub fn display_title(&self) -> String {
        if !self.title.is_empty() {
            self.title.clone()
        } else if !self.name.is_empty() {
            self.name.clone()
        } else {
            "Untitled video".into()
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct VideoTitle {
    pub id: String,
    pub kind: String,
    pub name: String,
    pub artist: String,
    pub year: u32,
    pub genres: Vec<String>,
    pub items: u32,
    pub duration: f64,
    pub added_at: f64,
    pub matched: String,
    pub shared: bool,
    pub revision: u64,
    pub art: String,
    pub backdrop: String,
    pub watched: bool,
    pub state: Option<VideoState>,
    pub height: f64,
    pub file_id: String,
    pub finished: u32,
    pub seasons: u32,
    pub row_id: String,
}

impl VideoTitle {
    pub fn progress_pct(&self) -> f64 {
        if self.watched {
            return 100.0;
        }
        if self.kind == "series" {
            if self.items == 0 {
                0.0
            } else {
                (f64::from(self.finished) / f64::from(self.items) * 100.0).clamp(0.0, 100.0)
            }
        } else {
            self.state
                .as_ref()
                .map_or(0.0, |s| s.progress_pct(self.duration))
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CastMember {
    pub name: String,
    pub role: String,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SeasonMeta {
    pub name: String,
    pub overview: String,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct VideoTitleDetail {
    #[serde(flatten)]
    pub title: VideoTitle,
    pub overview: String,
    pub tagline: String,
    pub director: String,
    pub studio: String,
    pub certification: String,
    pub rating: Option<f64>,
    pub released: String,
    pub cast: Vec<CastMember>,
    pub season_info: HashMap<String, SeasonMeta>,
    pub locked: Vec<String>,
    pub online: String,
    pub lists: Vec<String>,
    pub files: Vec<VideoItem>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct VideoFacts {
    pub container: String,
    pub duration: f64,
    pub bitrate: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct VideoItemDetail {
    #[serde(flatten)]
    pub item: VideoItem,
    pub path: String,
    pub parent_id: String,
    pub facts: VideoFacts,
    pub edited: bool,
    pub parent: Option<VideoTitle>,
    pub previous: Option<VideoItem>,
    pub next: Option<VideoItem>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct FolderInfo {
    pub section: String,
    pub path: String,
    pub id: String,
    pub preference: String,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SharedLibrary {
    pub id: String,
    pub name: String,
    pub sections: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ListSummary {
    pub id: String,
    pub kind: String,
    pub name: String,
    pub description: String,
    pub count: u64,
    pub updated_at: f64,
    pub revision: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ListDetail {
    pub id: String,
    pub kind: String,
    pub name: String,
    pub description: String,
    pub updated_at: f64,
    pub revision: u64,
    pub duration: f64,
    pub items: Vec<VideoTitle>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ResumeEntry {
    pub item: VideoItem,
    pub title: Option<VideoTitle>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OnlineSupport {
    pub video: bool,
    pub music: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct VideoOverview {
    pub files: u64,
    pub counts: HashMap<String, u64>,
    pub titles: HashMap<String, u64>,
    pub unmatched: u64,
    pub folders: Vec<FolderInfo>,
    pub libraries: Vec<SharedLibrary>,
    pub lists: Vec<ListSummary>,
    pub indexing: bool,
    pub recent: Vec<VideoTitle>,
    #[serde(rename = "continue")]
    pub continue_list: Vec<ResumeEntry>,
    pub next: Vec<ResumeEntry>,
    pub online: OnlineSupport,
}

impl VideoOverview {
    pub fn watchlist(&self) -> Option<&ListSummary> {
        self.lists.iter().find(|l| l.kind == "watchlist")
    }

    pub fn collections(&self) -> Vec<ListSummary> {
        self.lists
            .iter()
            .filter(|l| l.kind == "collection")
            .cloned()
            .collect()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PagedTitles {
    pub total: usize,
    pub offset: usize,
    pub items: Vec<VideoTitle>,
    pub genres: HashMap<String, u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PagedItems {
    pub total: usize,
    pub offset: usize,
    pub items: Vec<VideoItem>,
    pub folders: HashMap<String, u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OnlineSearchItem {
    pub name: String,
    pub year: u32,
    pub overview: String,
    pub art: Option<String>,
    pub info: Value,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OnlineSearchResponse {
    pub items: Vec<OnlineSearchItem>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PreviewIndex {
    pub step: f64,
    pub width: u32,
    pub height: u32,
    pub columns: u32,
    pub rows: u32,
    pub count: u32,
    pub sheets: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct IdentifyResponse {
    pub titles: Vec<String>,
}

/// Active player launch target.
#[derive(Clone, Debug, PartialEq)]
pub struct PlayRequest {
    pub item_id: String,
    pub start_over: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VideosView {
    Home,
    Movies,
    Series,
    HomeVideos,
    Collections,
    Watchlist,
    Unmatched,
    Title(String),
    List(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VideosLocation {
    pub view: VideosView,
    pub library: String,
}

impl Default for VideosLocation {
    fn default() -> Self {
        Self {
            view: VideosView::Home,
            library: String::new(),
        }
    }
}

impl VideosLocation {
    pub fn href(&self, play: Option<&str>) -> String {
        let mut params: Vec<(String, String)> = Vec::new();
        if !self.library.is_empty() {
            params.push(("library".into(), self.library.clone()));
        }
        match &self.view {
            VideosView::Home => {}
            VideosView::Movies => params.push(("view".into(), "movies".into())),
            VideosView::Series => params.push(("view".into(), "series".into())),
            VideosView::HomeVideos => params.push(("view".into(), "home".into())),
            VideosView::Collections => params.push(("view".into(), "collections".into())),
            VideosView::Watchlist => params.push(("view".into(), "watchlist".into())),
            VideosView::Unmatched => params.push(("view".into(), "unmatched".into())),
            VideosView::Title(id) => params.push(("title".into(), id.clone())),
            VideosView::List(id) => params.push(("list".into(), id.clone())),
        }
        if let Some(file) = play.filter(|s| !s.is_empty()) {
            params.push(("play".into(), file.to_owned()));
        }
        if params.is_empty() {
            "/videos".into()
        } else {
            let qs = params
                .into_iter()
                .map(|(k, v)| format!("{}={}", encode_uri_component(&k), encode_uri_component(&v)))
                .collect::<Vec<_>>()
                .join("&");
            format!("/videos?{qs}")
        }
    }
}

/// Reads the current `/videos?...` query parameters. Returns `(location, optional_play_file_id)`.
pub fn read_location() -> (VideosLocation, Option<String>) {
    let Ok(href) = window().location().href() else {
        return (VideosLocation::default(), None);
    };
    let Ok(url) = web_sys::Url::new(&href) else {
        return (VideosLocation::default(), None);
    };
    let params = url.search_params();
    let library = params.get("library").unwrap_or_default();
    let play = params.get("play").filter(|s| !s.is_empty());

    let view = if let Some(id) = params.get("title").filter(|s| !s.is_empty()) {
        VideosView::Title(id)
    } else if let Some(id) = params.get("list").filter(|s| !s.is_empty()) {
        VideosView::List(id)
    } else {
        match params.get("view").as_deref() {
            Some("movies") => VideosView::Movies,
            Some("series") => VideosView::Series,
            Some("home") | Some("home-videos") => VideosView::HomeVideos,
            Some("collections") => VideosView::Collections,
            Some("watchlist") => VideosView::Watchlist,
            Some("unmatched") => VideosView::Unmatched,
            _ => VideosView::Home,
        }
    };
    (VideosLocation { view, library }, play)
}

pub fn encode_uri_component(value: &str) -> String {
    js_sys::encode_uri_component(value)
        .as_string()
        .unwrap_or_else(|| value.to_owned())
}

pub fn format_duration(seconds: f64) -> String {
    if !seconds.is_finite() || seconds <= 0.0 {
        return "0:00".into();
    }
    let s = seconds.floor() as u64;
    let h = s / 3600;
    let m = (s % 3600) / 60;
    let r = s % 60;
    if h > 0 {
        format!("{h}:{m:02}:{r:02}")
    } else {
        format!("{m}:{r:02}")
    }
}

pub fn format_long_duration(seconds: f64) -> String {
    if !seconds.is_finite() || seconds <= 0.0 {
        return String::new();
    }
    let mins = (seconds / 60.0).round() as u64;
    let h = mins / 60;
    let m = mins % 60;
    if h > 0 && m > 0 {
        format!("{h}h {m}m")
    } else if h > 0 {
        format!("{h}h")
    } else if mins > 0 {
        format!("{mins}m")
    } else {
        format!("{}s", seconds.round().max(1.0) as u64)
    }
}

pub fn format_remaining(position: f64, duration: f64) -> String {
    let left = (duration - position).max(0.0);
    if left <= 0.0 {
        return String::new();
    }
    let mins = (left / 60.0).ceil() as u64;
    if mins >= 60 {
        let h = mins / 60;
        let m = mins % 60;
        if m > 0 {
            format!("{h}h {m}m left")
        } else {
            format!("{h}h left")
        }
    } else if left < 60.0 {
        format!("{}s left", left.ceil().max(1.0) as u64)
    } else {
        format!("{mins}m left")
    }
}

pub fn format_bytes(bytes: f64) -> String {
    if !bytes.is_finite() || bytes <= 0.0 {
        return String::new();
    }
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut size = bytes;
    let mut unit = 0;
    while size >= 1024.0 && unit + 1 < UNITS.len() {
        size /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{:.0} {}", size, UNITS[unit])
    } else if size >= 10.0 {
        format!("{:.1} {}", size, UNITS[unit])
    } else {
        format!("{:.2} {}", size, UNITS[unit])
    }
}

pub fn format_resolution(height: f64) -> String {
    let h = height.round() as u32;
    if h >= 2000 {
        "4K".into()
    } else if h >= 1400 {
        "1440p".into()
    } else if h >= 1000 {
        "1080p".into()
    } else if h >= 700 {
        "720p".into()
    } else if h >= 460 {
        "480p".into()
    } else if h > 0 {
        format!("{h}p")
    } else {
        String::new()
    }
}

pub fn format_version_label(item: &VideoItem) -> String {
    let mut parts: Vec<String> = Vec::new();
    if !item.edition.is_empty() {
        parts.push(item.edition.clone());
    }
    let res = format_resolution(item.height);
    if !res.is_empty() {
        parts.push(res);
    }
    if !item.hdr.is_empty() {
        parts.push(item.hdr.to_uppercase());
    }
    let size = format_bytes(item.size);
    if !size.is_empty() {
        parts.push(size);
    }
    if parts.is_empty() {
        item.name.clone()
    } else {
        parts.join(" \u{00b7} ")
    }
}

pub fn episode_code(season: u32, number: u32, number_end: u32) -> String {
    if season == 0 && number == 0 {
        return String::new();
    }
    let ep = if number_end > number {
        format!("E{number:02}\u{2013}E{number_end:02}")
    } else if number > 0 {
        format!("E{number:02}")
    } else {
        String::new()
    };
    if season == 0 {
        if ep.is_empty() {
            "Special".into()
        } else {
            format!("Special {ep}")
        }
    } else if ep.is_empty() {
        format!("S{season:02}")
    } else {
        format!("S{season:02}{ep}")
    }
}

pub fn art_with_size(art: &str, size: &str) -> String {
    if art.is_empty() || size.is_empty() {
        return art.to_owned();
    }
    if art.contains('?') {
        format!("{art}&size={size}")
    } else {
        format!("{art}?size={size}")
    }
}

pub fn initials(name: &str) -> String {
    let chars: String = name
        .split_whitespace()
        .filter_map(|w| w.chars().next())
        .take(2)
        .collect();
    if chars.is_empty() {
        "?".into()
    } else {
        chars.to_uppercase()
    }
}

pub fn tone_class(seed: &str) -> &'static str {
    let mut hash: u32 = 2166136261;
    for b in seed.bytes() {
        hash ^= u32::from(b);
        hash = hash.wrapping_mul(16777619);
    }
    match hash % 6 {
        0 => "vid-tone-0",
        1 => "vid-tone-1",
        2 => "vid-tone-2",
        3 => "vid-tone-3",
        4 => "vid-tone-4",
        _ => "vid-tone-5",
    }
}

/// Validates a Files folder path like `videos/movies`: 1 to 8 path segments, no `.`/`..` or control chars.
pub fn folder_parts(value: &str) -> Option<Vec<String>> {
    if value.encode_utf16().count() > 500 {
        return None;
    }
    let parts: Vec<String> = value
        .split('/')
        .map(|part| {
            let nfc: String = js_sys::JsString::from(part).normalize("NFC").into();
            nfc.trim().to_owned()
        })
        .filter(|p| !p.is_empty())
        .collect();
    if parts.is_empty()
        || parts.len() > 8
        || parts.iter().any(|part| {
            part.encode_utf16().count() > 255
                || part == "."
                || part == ".."
                || part.chars().any(|c| (c as u32) <= 0x1f || c == '\\')
        })
    {
        return None;
    }
    Some(parts)
}

pub fn section_folder_path<'a>(
    overview: &'a VideoOverview,
    section: &str,
    fallback: &'a str,
) -> &'a str {
    overview
        .folders
        .iter()
        .find(|f| f.section == section && !f.path.is_empty())
        .map(|f| f.path.as_str())
        .unwrap_or(fallback)
}

pub fn files_folder_href(parent_id: &str) -> String {
    if parent_id.is_empty() {
        "/".into()
    } else {
        format!("/?folder={}", encode_uri_component(parent_id))
    }
}
