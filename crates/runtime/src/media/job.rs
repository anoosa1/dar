//! Indexing jobs from the module.

use serde::Deserialize;

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Sidecar {
    pub id: String,
    pub name: String,
    pub blob_id: String,
    pub size: f64,
    /// Folders up from the media file, or -1 for a subtitles folder beside it.
    pub at: i32,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Job {
    pub file_id: String,
    pub blob_id: String,
    pub name: String,
    pub app: String,
    pub section: String,
    /// Folders below the section folder.
    pub folders: Vec<String>,
    pub signature: String,
    pub sidecars: Vec<Sidecar>,
}
