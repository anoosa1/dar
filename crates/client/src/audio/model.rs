//! Data shapes, URL routing helpers, and formatting utilities for Dar Audio.

use std::collections::HashMap;

use serde::Deserialize;

use crate::ui::window;

pub const API: &str = "/api/v1/audio";

pub const DEFAULT_MUSIC_FOLDER: &str = "audio/music";
pub const DEFAULT_BOOKS_FOLDER: &str = "audio/audiobooks";
pub const DEFAULT_RECORDINGS_FOLDER: &str = "audio/recordings";
pub const DEFAULT_PODCASTS_FOLDER: &str = "audio/podcasts";

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AudioState {
    pub position: f64,
    pub duration: f64,
    pub finished: bool,
    pub plays: u32,
    pub played_at: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AudioItem {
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
    pub duration: f64,
    pub container: String,
    pub audio: String,
    pub matched: String,
    pub error: String,
    pub folder: String,
    pub added_at: f64,
    pub shared: bool,
    pub revision: u64,
    pub state: Option<AudioState>,
    pub art: String,
    pub size: f64,
    pub name: String,
    pub modified_at: f64,
    pub row_id: String,
}

impl AudioItem {
    pub fn unreadable(&self) -> bool {
        !self.error.is_empty()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AudioTitle {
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
    pub watched: bool,
    pub finished: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AudioTitleDetail {
    #[serde(flatten)]
    pub title: AudioTitle,
    pub overview: String,
    pub narrator: String,
    pub publisher: String,
    pub released: String,
    pub locked: Vec<String>,
    pub lists: Vec<String>,
    pub files: Vec<AudioItem>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Chapter {
    pub start: f64,
    pub end: f64,
    pub title: String,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ItemFacts {
    pub container: String,
    pub duration: f64,
    pub bitrate: f64,
    pub chapters: Vec<Chapter>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AudioItemDetail {
    #[serde(flatten)]
    pub item: AudioItem,
    pub path: String,
    pub parent_id: String,
    pub facts: ItemFacts,
    pub edited: bool,
    pub parent: Option<AudioTitle>,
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
pub struct PlaylistSummary {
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
pub struct PlaylistDetail {
    pub id: String,
    pub kind: String,
    pub name: String,
    pub description: String,
    pub updated_at: f64,
    pub revision: u64,
    pub duration: f64,
    pub items: Vec<AudioItem>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ResumeEntry {
    pub item: AudioItem,
    pub title: Option<AudioTitle>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct AudioOverview {
    pub files: u64,
    pub counts: HashMap<String, u64>,
    pub titles: HashMap<String, u64>,
    pub unmatched: u64,
    pub folders: Vec<FolderInfo>,
    pub libraries: Vec<SharedLibrary>,
    pub lists: Vec<PlaylistSummary>,
    pub indexing: bool,
    pub recent: Vec<AudioTitle>,
    #[serde(rename = "continue")]
    pub continue_list: Vec<ResumeEntry>,
    pub next: Vec<ResumeEntry>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PagedTitles {
    pub total: usize,
    pub offset: usize,
    pub items: Vec<AudioTitle>,
    pub genres: HashMap<String, u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PagedItems {
    pub total: usize,
    pub offset: usize,
    pub items: Vec<AudioItem>,
    pub folders: HashMap<String, u64>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ArtistRow {
    pub name: String,
    pub albums: u32,
    pub tracks: u32,
    pub art: String,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PagedArtists {
    pub total: usize,
    pub offset: usize,
    pub items: Vec<ArtistRow>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ArtistDetail {
    pub name: String,
    pub albums: Vec<AudioTitle>,
    pub appears_on: Vec<AudioItem>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GenreRow {
    pub name: String,
    pub tracks: u64,
    pub duration: f64,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GenresResponse {
    pub genres: Vec<GenreRow>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MixRow {
    pub id: String,
    pub name: String,
    pub tracks: u64,
    pub duration: f64,
    pub art: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct MixesResponse {
    pub mixes: Vec<MixRow>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TagsResponse {
    pub tags: serde_json::Map<String, serde_json::Value>,
    pub edited: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AudioView {
    Home,
    Albums,
    Artists,
    Songs { genre: String },
    Genres,
    Playlists,
    Audiobooks,
    Recordings,
    Podcasts,
    Title(String),
    Artist(String),
    Playlist(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioLocation {
    pub view: AudioView,
    pub library: String,
}

impl Default for AudioLocation {
    fn default() -> Self {
        Self {
            view: AudioView::Home,
            library: String::new(),
        }
    }
}

impl AudioLocation {
    pub fn href(&self) -> String {
        let mut params: Vec<(String, String)> = Vec::new();
        if !self.library.is_empty() {
            params.push(("library".into(), self.library.clone()));
        }
        match &self.view {
            AudioView::Home => {}
            AudioView::Albums => params.push(("view".into(), "albums".into())),
            AudioView::Artists => params.push(("view".into(), "artists".into())),
            AudioView::Songs { genre } => {
                params.push(("view".into(), "songs".into()));
                if !genre.is_empty() {
                    params.push(("genre".into(), genre.clone()));
                }
            }
            AudioView::Genres => params.push(("view".into(), "genres".into())),
            AudioView::Playlists => params.push(("view".into(), "playlists".into())),
            AudioView::Audiobooks => params.push(("view".into(), "audiobooks".into())),
            AudioView::Recordings => params.push(("view".into(), "recordings".into())),
            AudioView::Podcasts => params.push(("view".into(), "podcasts".into())),
            AudioView::Title(id) => params.push(("title".into(), id.clone())),
            AudioView::Artist(name) => params.push(("artist".into(), name.clone())),
            AudioView::Playlist(id) => params.push(("playlist".into(), id.clone())),
        }
        if params.is_empty() {
            "/audio".into()
        } else {
            let qs = params
                .into_iter()
                .map(|(k, v)| format!("{}={}", encode_uri_component(&k), encode_uri_component(&v)))
                .collect::<Vec<_>>()
                .join("&");
            format!("/audio?{qs}")
        }
    }
}

/// Reads the current `/audio?...` query parameters. Returns `(location, optional_track_id)`.
pub fn read_location() -> (AudioLocation, Option<String>) {
    let Ok(href) = window().location().href() else {
        return (AudioLocation::default(), None);
    };
    let Ok(url) = web_sys::Url::new(&href) else {
        return (AudioLocation::default(), None);
    };
    let params = url.search_params();
    let library = params.get("library").unwrap_or_default();
    let track = params.get("track").filter(|s| !s.is_empty());

    let view = if let Some(id) = params.get("title").filter(|s| !s.is_empty()) {
        AudioView::Title(id)
    } else if let Some(name) = params.get("artist").filter(|s| !s.is_empty()) {
        AudioView::Artist(name)
    } else if let Some(id) = params.get("playlist").filter(|s| !s.is_empty()) {
        AudioView::Playlist(id)
    } else {
        match params.get("view").as_deref() {
            Some("albums") => AudioView::Albums,
            Some("artists") => AudioView::Artists,
            Some("songs") | Some("tracks") => AudioView::Songs {
                genre: params.get("genre").unwrap_or_default(),
            },
            Some("genres") => AudioView::Genres,
            Some("playlists") => AudioView::Playlists,
            Some("audiobooks") => AudioView::Audiobooks,
            Some("recordings") => AudioView::Recordings,
            Some("podcasts") => AudioView::Podcasts,
            _ => AudioView::Home,
        }
    };
    (AudioLocation { view, library }, track)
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
    let s = seconds.round() as u64;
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
        return "0m".into();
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

pub fn format_codec(container: &str, audio: &str) -> String {
    let raw = if !audio.is_empty() { audio } else { container };
    match raw.to_lowercase().as_str() {
        "flac" => "FLAC".into(),
        "mp3" => "MP3".into(),
        "aac" => "AAC".into(),
        "opus" => "Opus".into(),
        "vorbis" => "Vorbis".into(),
        "alac" => "ALAC".into(),
        c if c.starts_with("pcm_") || c == "wav" => "WAV".into(),
        other if !other.is_empty() => other.to_uppercase(),
        _ => String::new(),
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
        0 => "audio-tone-0",
        1 => "audio-tone-1",
        2 => "audio-tone-2",
        3 => "audio-tone-3",
        4 => "audio-tone-4",
        _ => "audio-tone-5",
    }
}

/// Validates a Files folder path like `audio/music`: 1 to 8 path segments, no `.`/`..` or control chars.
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
    overview: &'a AudioOverview,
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
