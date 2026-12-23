//! Where a file sits among the media folders, and whether a viewer may see it there.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use spacetimedb::ReducerContext;

use crate::files::{find_key, is_locked_root, key};
use crate::folders::{media_folder_parts, name_parts};
use crate::tables::*;

pub struct Section {
    pub app: &'static str,
    pub name: &'static str,
    /// The preference naming its folder, and the default.
    pub preference: &'static str,
    pub folder: &'static str,
}

const fn section(
    app: &'static str,
    name: &'static str,
    preference: &'static str,
    folder: &'static str,
) -> Section {
    Section {
        app,
        name,
        preference,
        folder,
    }
}

pub const SECTIONS: [Section; 7] = [
    section("videos", "movies", "videosMoviesFolder", "videos/movies"),
    section("videos", "series", "videosSeriesFolder", "videos/series"),
    section("videos", "home", "videosHomeFolder", "videos/home"),
    section("audio", "music", "audioMusicFolder", "audio/music"),
    section(
        "audio",
        "audiobooks",
        "audioBooksFolder",
        "audio/audiobooks",
    ),
    section(
        "audio",
        "recordings",
        "audioRecordingsFolder",
        "audio/recordings",
    ),
    section("audio", "podcasts", "audioPodcastsFolder", "audio/podcasts"),
];

const VIDEO: [&str; 20] = [
    "mp4", "m4v", "mov", "mkv", "webm", "avi", "ts", "m2ts", "mts", "mpg", "mpeg", "wmv", "flv",
    "ogv", "3gp", "vob", "asf", "divx", "m2v", "f4v",
];
const AUDIO: [&str; 24] = [
    "mp3", "m4a", "m4b", "aac", "flac", "ogg", "oga", "opus", "wav", "aif", "aiff", "wma", "ape",
    "mka", "dsf", "dff", "wv", "mpc", "tta", "amr", "ac3", "dts", "caf", "weba",
];

/// Folders whose videos belong to a movie or series but are not one.
const EXTRAS: [&str; 9] = [
    "extras",
    "featurettes",
    "trailers",
    "behind the scenes",
    "deleted scenes",
    "interviews",
    "sample",
    "samples",
    "shorts",
];

/// True for a file a section can play.
pub fn playable(section: &Section, name: &str) -> bool {
    let (stem, ext) = name_parts(name);
    let list: &[&str] = if section.app == "videos" {
        &VIDEO
    } else {
        &AUDIO
    };
    if name.starts_with('.') || !list.contains(&ext.as_str()) {
        return false;
    }
    let stem = stem.to_lowercase();
    section.app == "audio"
        || !(stem == "sample" || stem.ends_with("-sample") || stem.ends_with("-trailer"))
}

/// A folder inside a section: the section's index and the folder names below it.
#[derive(Clone, Default)]
pub struct Place {
    pub section: Option<usize>,
    pub folders: Rc<Vec<String>>,
    /// The viewer holds a grant on this folder or one above it.
    pub granted: bool,
}

pub struct Places<'a> {
    pub ctx: &'a ReducerContext,
    viewer: String,
    roots: RefCell<HashMap<String, Rc<Vec<(String, usize)>>>>,
    folders: RefCell<HashMap<String, Place>>,
    granted: RefCell<Option<Rc<Vec<String>>>>,
}

impl<'a> Places<'a> {
    pub fn new(ctx: &'a ReducerContext, viewer: &str) -> Self {
        Self {
            ctx,
            viewer: viewer.into(),
            roots: RefCell::new(HashMap::new()),
            folders: RefCell::new(HashMap::new()),
            granted: RefCell::new(None),
        }
    }

    /// An owner's section folders that exist: (folder ID, section index).
    pub fn roots(&self, owner_id: &str) -> Rc<Vec<(String, usize)>> {
        if let Some(found) = self.roots.borrow().get(owner_id) {
            return found.clone();
        }
        let mut found = Vec::new();
        for (index, section) in SECTIONS.iter().enumerate() {
            let mut parent = String::new();
            let parts = media_folder_parts(self.ctx, owner_id, section.preference, section.folder);
            let complete =
                parts.iter().all(
                    |name| match find_key(self.ctx, &key(owner_id, &parent, name)) {
                        Some(f) if f.kind == "folder" && !f.trashed && !is_locked_root(&f) => {
                            parent = f.id;
                            true
                        }
                        _ => false,
                    },
                );
            // Two sections naming one folder: the first keeps it.
            if complete && !found.iter().any(|(id, _)| *id == parent) {
                found.push((parent, index));
            }
        }
        let found = Rc::new(found);
        self.roots
            .borrow_mut()
            .insert(owner_id.into(), found.clone());
        found
    }

    /// Everything shared with the viewer.
    pub fn grants(&self) -> Rc<Vec<String>> {
        self.granted
            .borrow_mut()
            .get_or_insert_with(|| {
                Rc::new(if self.viewer.is_empty() {
                    Vec::new()
                } else {
                    self.ctx
                        .db
                        .grants()
                        .user_id()
                        .filter(self.viewer.as_str())
                        .map(|g| g.file_id)
                        .collect()
                })
            })
            .clone()
    }

    /// The place of a live folder. Trashed and locked folders are in no section.
    pub fn folder(&self, id: &str) -> Place {
        let mut chain: Vec<FileEntry> = Vec::new();
        let mut place = Place::default();
        let mut current = id.to_owned();
        for _ in 0..128 {
            if current.is_empty() {
                break;
            }
            if let Some(known) = self.folders.borrow().get(&current) {
                place = known.clone();
                break;
            }
            match self.ctx.db.file_entries().id().find(current.clone()) {
                Some(f) if f.kind == "folder" && !f.trashed && !is_locked_root(&f) => {
                    current = f.parent_id.clone();
                    chain.push(f);
                }
                _ => {
                    // Nothing below a missing, trashed or locked folder is in a section.
                    let mut cache = self.folders.borrow_mut();
                    cache.insert(current, Place::default());
                    for f in chain {
                        cache.insert(f.id, Place::default());
                    }
                    return Place::default();
                }
            }
        }
        for folder in chain.into_iter().rev() {
            let granted = place.granted || self.grants().contains(&folder.id);
            let root = self
                .roots(&folder.owner_id)
                .iter()
                .find(|(root, _)| *root == folder.id)
                .map(|(_, index)| *index);
            place = match root {
                Some(index) => Place {
                    section: Some(index),
                    folders: Rc::default(),
                    granted,
                },
                None if place.section.is_some() => {
                    let mut folders = (*place.folders).clone();
                    folders.push(folder.name.clone());
                    Place {
                        section: place.section,
                        folders: Rc::new(folders),
                        granted,
                    }
                }
                None => Place {
                    granted,
                    ..Place::default()
                },
            };
            self.folders
                .borrow_mut()
                .insert(folder.id.clone(), place.clone());
        }
        place
    }

    /// The place of a live file in a section that can play it.
    pub fn of(&self, entry: &FileEntry) -> Option<Place> {
        if entry.kind != "file" || entry.trashed || entry.blob_id.is_empty() {
            return None;
        }
        let place = self.folder(&entry.parent_id);
        let section = &SECTIONS[place.section?];
        if !playable(section, &entry.name)
            || section.app == "videos"
                && place
                    .folders
                    .iter()
                    .skip(1)
                    .any(|f| EXTRAS.contains(&f.to_lowercase().as_str()))
        {
            return None;
        }
        Some(place)
    }

    /// Whether the viewer may see a file that is in a section.
    pub fn sees(&self, entry: &FileEntry, place: &Place) -> bool {
        entry.owner_id == self.viewer || place.granted || self.grants().contains(&entry.id)
    }

    /// The file behind an indexed item, while the viewer may see it in the item's section.
    pub fn visible(&self, item: &MediaItem) -> Option<FileEntry> {
        if !item.present {
            return None;
        }
        let entry = self
            .ctx
            .db
            .file_entries()
            .id()
            .find(item.file_id.clone())
            .filter(|e| e.owner_id == item.owner_id)?;
        let place = self.of(&entry)?;
        (SECTIONS[place.section?].name == item.section && self.sees(&entry, &place))
            .then_some(entry)
    }
}

/// True for a video in one of the Videos folders, which Photos leaves alone.
pub fn in_videos_folder(places: &Places, entry: &FileEntry) -> bool {
    places
        .folder(&entry.parent_id)
        .section
        .is_some_and(|s| SECTIONS[s].app == "videos")
}

pub fn section_app(name: &str) -> &'static str {
    SECTIONS
        .iter()
        .find(|s| s.name == name)
        .map_or("", |s| s.app)
}
