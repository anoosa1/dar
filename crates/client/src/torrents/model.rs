//! Shared API/WebSocket data models, RLE selection spec codec, and formatting helpers for Dar Torrents.

use serde::{Deserialize, Serialize};

/// Compact summary of one torrent returned by `/api/v1/torrents` and mutations.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TorrentSummary {
    pub id: String,
    pub info_hash: String,
    pub name: String,
    pub source_kind: String,
    pub destination_folder_id: String,
    pub destination_path: String,
    #[serde(default)]
    pub root_entry_id: String,
    #[serde(default)]
    pub create_subfolder: bool,
    pub state: String,
    #[serde(default)]
    pub private: bool,
    #[serde(default)]
    pub total_bytes: f64,
    #[serde(default)]
    pub selected_bytes: f64,
    #[serde(default)]
    pub downloaded_bytes: f64,
    #[serde(default)]
    pub uploaded_bytes: f64,
    #[serde(default)]
    pub file_count: u32,
    #[serde(default)]
    pub selected_count: u32,
    #[serde(default)]
    pub committed_count: u32,
    #[serde(default)]
    pub selected_spec: String,
    #[serde(default)]
    pub high_priority_spec: String,
    #[serde(default)]
    pub ratio_limit: f64,
    #[serde(default)]
    pub seed_minutes_limit: u32,
    #[serde(default)]
    pub sequential: bool,
    #[serde(default)]
    pub error: String,
    #[serde(default)]
    pub revision: u32,
    #[serde(default)]
    pub created_at: f64,
    #[serde(default)]
    pub completed_at: f64,
    #[serde(default)]
    pub down_bps: u64,
    #[serde(default)]
    pub up_bps: u64,
    #[serde(default)]
    pub eta_seconds: Option<u64>,
    #[serde(default)]
    pub peers: u32,
    #[serde(default)]
    pub seeds: u32,
    #[serde(default)]
    pub progress: f64,
    #[serde(default)]
    pub piece_map: Vec<u8>,
}

impl TorrentSummary {
    /// Applies a live WebSocket tick to this summary in place.
    pub fn apply_live_tick(&mut self, tick: &TorrentLiveTick) {
        self.state.clone_from(&tick.state);
        self.downloaded_bytes = tick.downloaded_bytes;
        self.uploaded_bytes = tick.uploaded_bytes;
        self.selected_bytes = tick.selected_bytes;
        self.selected_count = tick.selected_count;
        self.committed_count = tick.committed_count;
        self.down_bps = tick.down_bps;
        self.up_bps = tick.up_bps;
        self.eta_seconds = tick.eta_seconds;
        self.peers = tick.peers;
        self.seeds = tick.seeds;
        self.progress = tick.progress;
        self.piece_map.clone_from(&tick.piece_map);
        self.error.clone_from(&tick.error);
        self.completed_at = tick.completed_at;
        self.revision = tick.revision;
    }

    /// Current upload/download ratio (returns `0.0` when downloaded bytes are zero).
    pub fn ratio(&self) -> f64 {
        let denom = self.downloaded_bytes.max(self.selected_bytes);
        if denom <= 0.0 {
            0.0
        } else {
            self.uploaded_bytes / denom
        }
    }
}

/// Global BitTorrent engine statistics and speed limits.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GlobalStats {
    #[serde(default)]
    pub down_bps: u64,
    #[serde(default)]
    pub up_bps: u64,
    #[serde(default)]
    pub alt_speed: bool,
    #[serde(default)]
    pub down_limit_kib: u64,
    #[serde(default)]
    pub up_limit_kib: u64,
    #[serde(default)]
    pub alt_down_limit_kib: u64,
    #[serde(default)]
    pub alt_up_limit_kib: u64,
    #[serde(default)]
    pub listen_port: u16,
    #[serde(default)]
    pub dht_enabled: bool,
    #[serde(default)]
    pub engine_ready: bool,
}

/// Account storage quota and pending torrent reservation.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaInfo {
    #[serde(default)]
    pub used: f64,
    #[serde(default)]
    pub reserved: f64,
    #[serde(default)]
    pub quota: f64,
}

impl QuotaInfo {
    /// Remaining bytes available, or `None` when account storage is unlimited (`quota <= 0`).
    pub fn remaining(&self) -> Option<f64> {
        if self.quota <= 0.0 {
            None
        } else {
            Some((self.quota - self.used - self.reserved).max(0.0))
        }
    }

    /// Whether adding `additional_bytes` would exceed the configured quota.
    pub fn would_exceed(&self, additional_bytes: f64) -> bool {
        self.quota > 0.0 && (self.used + self.reserved + additional_bytes) > self.quota
    }
}

/// Tracker status entry returned by `GET /api/v1/torrents/:id`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TrackerInfo {
    pub url: String,
    pub tier: u32,
    pub status: String,
    pub peers: u32,
    pub seeds: u32,
    pub leeches: u32,
    pub message: String,
    pub next_announce_seconds: Option<u64>,
}

/// Connected peer entry returned by `GET /api/v1/torrents/:id`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PeerInfo {
    pub addr: String,
    pub client: String,
    pub flags: String,
    pub progress: f64,
    pub down_bps: u64,
    pub up_bps: u64,
    pub downloaded_bytes: u64,
    pub uploaded_bytes: u64,
}

/// `GET /api/v1/torrents`
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListTorrentsResponse {
    pub items: Vec<TorrentSummary>,
    pub global: GlobalStats,
    pub quota: QuotaInfo,
}

/// File tuple returned by `POST /api/v1/torrents/parse`: `(dirIdx, fileName, sizeBytes)`.
pub type ParsedFileTuple = (u32, String, u64);

/// `POST /api/v1/torrents/parse`
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParseTorrentResponse {
    pub name: String,
    pub info_hash: String,
    #[serde(default)]
    pub private: bool,
    pub total_bytes: f64,
    pub file_count: u32,
    pub dirs: Vec<String>,
    pub files: Vec<ParsedFileTuple>,
    pub quota: QuotaInfo,
    pub max_file_bytes: f64,
}

/// Request options for `POST /api/v1/torrents` (sent directly as JSON for magnets, or as the
/// `options` field inside multipart `FormData` alongside `file` for `.torrent` uploads).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddTorrentOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub magnet: Option<String>,
    pub destination_folder_id: String,
    pub create_subfolder: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected_spec: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub high_priority_spec: Option<String>,
    pub sequential: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ratio_limit: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seed_minutes_limit: Option<u32>,
    #[serde(default)]
    pub paused: bool,
}

/// Single-torrent envelope returned by add/patch/pause/resume/recheck endpoints.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TorrentResponse {
    pub torrent: TorrentSummary,
}

/// `GET /api/v1/torrents/:id`
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TorrentDetailResponse {
    pub torrent: TorrentSummary,
    #[serde(default)]
    pub trackers: Vec<TrackerInfo>,
    #[serde(default)]
    pub peers: Vec<PeerInfo>,
}

/// File tuple returned by `GET /api/v1/torrents/:id/files`:
/// `(dirIdx, name, size, downloadedBytes, committedFileEntryIdOrNull)`.
pub type TorrentFileTuple = (u32, String, u64, u64, Option<String>);

/// `GET /api/v1/torrents/:id/files`
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TorrentFilesResponse {
    pub torrent_id: String,
    pub revision: u32,
    pub selected_spec: String,
    #[serde(default)]
    pub high_priority_spec: String,
    pub dirs: Vec<String>,
    pub files: Vec<TorrentFileTuple>,
}

/// `PATCH /api/v1/torrents/:id`
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PatchTorrentRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ratio_limit: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seed_minutes_limit: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sequential: Option<bool>,
}

/// `PATCH /api/v1/torrents/:id/files`
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PatchTorrentFilesRequest {
    pub selected_spec: String,
    pub high_priority_spec: String,
}

/// `DELETE /api/v1/torrents/:id?deleteFiles=true|false`
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteTorrentResponse {
    pub removed: bool,
    #[serde(default)]
    pub trashed_files: u32,
}

/// `POST /api/v1/torrents/bulk`
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BulkTorrentRequest {
    pub action: String,
    pub ids: Vec<String>,
    #[serde(default)]
    pub delete_files: bool,
}

/// `POST /api/v1/torrents/bulk` response.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BulkTorrentResponse {
    #[serde(default)]
    pub updated: Vec<String>,
}

/// `POST /api/v1/torrents/alt-speed`
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AltSpeedRequest {
    pub enabled: bool,
}

/// `POST /api/v1/torrents/alt-speed` response.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AltSpeedResponse {
    pub alt_speed: bool,
}

/// Live torrent delta sent inside `WS /api/v1/torrents/live` snapshot frames.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TorrentLiveTick {
    pub id: String,
    pub state: String,
    #[serde(default)]
    pub downloaded_bytes: f64,
    #[serde(default)]
    pub uploaded_bytes: f64,
    #[serde(default)]
    pub selected_bytes: f64,
    #[serde(default)]
    pub selected_count: u32,
    #[serde(default)]
    pub committed_count: u32,
    #[serde(default)]
    pub down_bps: u64,
    #[serde(default)]
    pub up_bps: u64,
    #[serde(default)]
    pub eta_seconds: Option<u64>,
    #[serde(default)]
    pub peers: u32,
    #[serde(default)]
    pub seeds: u32,
    #[serde(default)]
    pub progress: f64,
    #[serde(default)]
    pub piece_map: Vec<u8>,
    #[serde(default)]
    pub error: String,
    #[serde(default)]
    pub completed_at: f64,
    #[serde(default)]
    pub revision: u32,
}

/// One historical speed point sent in live snapshots (supports object or `[downBps, upBps]` tuple).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum SpeedHistoryPoint {
    Object {
        #[serde(default, rename = "downBps")]
        down_bps: u64,
        #[serde(default, rename = "upBps")]
        up_bps: u64,
        #[serde(default)]
        ts: Option<f64>,
    },
    Pair(u64, u64),
}

impl SpeedHistoryPoint {
    pub fn down_bps(&self) -> u64 {
        match self {
            Self::Object { down_bps, .. } => *down_bps,
            Self::Pair(d, _) => *d,
        }
    }

    pub fn up_bps(&self) -> u64 {
        match self {
            Self::Object { up_bps, .. } => *up_bps,
            Self::Pair(_, u) => *u,
        }
    }
}

/// Sparse per-file delta tuple: `(fileIdx, downloadedBytes, committedFileEntryIdOrNull)`.
pub type FileDeltaTuple = (u32, u64, Option<String>);

/// Server-to-client frames on `WS /api/v1/torrents/live`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum LiveWsFrame {
    Snapshot {
        global: GlobalStats,
        #[serde(default)]
        torrents: Vec<TorrentLiveTick>,
        #[serde(default)]
        history: Vec<SpeedHistoryPoint>,
    },
    FileDeltas {
        #[serde(rename = "torrentId")]
        torrent_id: String,
        #[serde(default)]
        deltas: Vec<FileDeltaTuple>,
    },
}

/// Client-to-server subscription control frame on `WS /api/v1/torrents/live`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscribeFilesMessage {
    pub subscribe_files: Option<String>,
}

/// Encodes a boolean selection slice into a compact RLE spec (`"all"`, `"none"`, or `"0-11,15,20-400"`).
pub fn encode_selection_spec(selected: &[bool]) -> String {
    if selected.is_empty() {
        return "none".to_owned();
    }
    let true_count = selected.iter().filter(|&&v| v).count();
    if true_count == 0 {
        return "none".to_owned();
    }
    if true_count == selected.len() {
        return "all".to_owned();
    }

    let mut out = String::new();
    let mut i = 0;
    while i < selected.len() {
        if !selected[i] {
            i += 1;
            continue;
        }
        let start = i;
        while i + 1 < selected.len() && selected[i + 1] {
            i += 1;
        }
        if !out.is_empty() {
            out.push(',');
        }
        if start == i {
            out.push_str(&start.to_string());
        } else {
            out.push_str(&start.to_string());
            out.push('-');
            out.push_str(&i.to_string());
        }
        i += 1;
    }
    out
}

/// Decodes a compact RLE selection spec (`"all"`, `"none"`, or `"0-11,15,20-400"`) into a `Vec<bool>` of length `len`.
pub fn decode_selection_spec(spec: &str, len: usize) -> Vec<bool> {
    let trimmed = spec.trim();
    if len == 0 || trimmed.is_empty() || trimmed.eq_ignore_ascii_case("none") {
        return vec![false; len];
    }
    if trimmed.eq_ignore_ascii_case("all") {
        return vec![true; len];
    }
    let mut out = vec![false; len];
    for part in trimmed.split(',') {
        let token = part.trim();
        if token.is_empty() {
            continue;
        }
        if let Some((a, b)) = token.split_once('-') {
            if let (Ok(start), Ok(end)) = (a.trim().parse::<usize>(), b.trim().parse::<usize>())
                && start <= end
                && start < len
            {
                let hi = end.min(len - 1);
                for slot in &mut out[start..=hi] {
                    *slot = true;
                }
            }
        } else if let Ok(idx) = token.parse::<usize>()
            && idx < len
        {
            out[idx] = true;
        }
    }
    out
}

/// Formats a byte count using binary IEC units (`B`, `KiB`, `MiB`, `GiB`, `TiB`).
pub fn format_bytes(bytes: f64) -> String {
    if !bytes.is_finite() || bytes <= 0.0 {
        return "0 B".to_owned();
    }
    if bytes < 1024.0 {
        return format!("{} B", bytes.round() as u64);
    }
    const UNITS: [&str; 4] = ["KiB", "MiB", "GiB", "TiB"];
    let mut val = bytes / 1024.0;
    let mut unit = 0;
    while val >= 1024.0 && unit < UNITS.len() - 1 {
        val /= 1024.0;
        unit += 1;
    }
    if val < 10.0 {
        format!("{val:.2} {}", UNITS[unit])
    } else if val < 100.0 {
        format!("{val:.1} {}", UNITS[unit])
    } else {
        format!("{:.0} {}", val, UNITS[unit])
    }
}

/// Formats a transfer rate in bytes per second (`0 B/s`, `42.1 MiB/s`, etc.).
pub fn format_speed(bps: u64) -> String {
    format!("{}/s", format_bytes(bps as f64))
}

/// Formats an estimated remaining duration in seconds (`"∞"`, `"45s"`, `"14m 20s"`, `"2h 15m"`, `"3d 4h"`).
pub fn format_eta(eta_seconds: Option<u64>) -> String {
    let Some(secs) = eta_seconds else {
        return "∞".to_owned();
    };
    if secs < 60 {
        return format!("{secs}s");
    }
    let mins = secs / 60;
    let rem_s = secs % 60;
    if mins < 60 {
        return if rem_s == 0 {
            format!("{mins}m")
        } else {
            format!("{mins}m {rem_s}s")
        };
    }
    let hours = mins / 60;
    let rem_m = mins % 60;
    if hours < 24 {
        return if rem_m == 0 {
            format!("{hours}h")
        } else {
            format!("{hours}h {rem_m}m")
        };
    }
    let days = hours / 24;
    let rem_h = hours % 24;
    if rem_h == 0 {
        format!("{days}d")
    } else {
        format!("{days}d {rem_h}h")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_spec_roundtrips_edge_and_mixed_cases() {
        assert_eq!(encode_selection_spec(&[]), "none");
        assert_eq!(decode_selection_spec("all", 0), Vec::<bool>::new());

        let all = vec![true; 5];
        assert_eq!(encode_selection_spec(&all), "all");
        assert_eq!(decode_selection_spec("all", 5), all);

        let none = vec![false; 5];
        assert_eq!(encode_selection_spec(&none), "none");
        assert_eq!(decode_selection_spec("none", 5), none);

        let mut mixed = vec![false; 25];
        for i in 0..=3 {
            mixed[i] = true;
        }
        mixed[7] = true;
        for i in 12..=15 {
            mixed[i] = true;
        }
        mixed[24] = true;

        let encoded = encode_selection_spec(&mixed);
        assert_eq!(encoded, "0-3,7,12-15,24");
        assert_eq!(decode_selection_spec(&encoded, 25), mixed);

        // Out-of-bounds and malformed tokens are clamped/ignored safely.
        assert_eq!(
            decode_selection_spec("0-1, 99, 5-2, abc, 3-100", 5),
            vec![true, true, false, true, true]
        );
    }

    #[test]
    fn formatting_helpers_cover_bytes_speed_and_eta() {
        assert_eq!(format_bytes(0.0), "0 B");
        assert_eq!(format_bytes(512.0), "512 B");
        assert_eq!(format_bytes(1536.0), "1.50 KiB");
        assert_eq!(format_bytes(42.5 * 1024.0 * 1024.0), "42.5 MiB");
        assert_eq!(format_bytes(256.0 * 1024.0 * 1024.0 * 1024.0), "256 GiB");
        assert_eq!(format_speed(0), "0 B/s");
        assert_eq!(format_speed(2 * 1024 * 1024), "2.00 MiB/s");

        assert_eq!(format_eta(None), "∞");
        assert_eq!(format_eta(Some(42)), "42s");
        assert_eq!(format_eta(Some(120)), "2m");
        assert_eq!(format_eta(Some(860)), "14m 20s");
        assert_eq!(format_eta(Some(8100)), "2h 15m");
        assert_eq!(format_eta(Some(90_000)), "1d 1h");
    }

    #[test]
    fn shared_contract_json_deserializes_camelcase() {
        let json = r#"{
            "type": "snapshot",
            "global": {
                "downBps": 1024,
                "upBps": 512,
                "altSpeed": false,
                "downLimitKib": 0,
                "upLimitKib": 0,
                "altDownLimitKib": 512,
                "altUpLimitKib": 128,
                "listenPort": 51413,
                "dhtEnabled": true,
                "engineReady": true
            },
            "torrents": [{
                "id": "t1",
                "state": "downloading",
                "downloadedBytes": 5000.0,
                "uploadedBytes": 100.0,
                "selectedBytes": 10000.0,
                "selectedCount": 10,
                "committedCount": 2,
                "downBps": 1024,
                "upBps": 512,
                "etaSeconds": 5,
                "peers": 4,
                "seeds": 2,
                "progress": 0.5,
                "pieceMap": [4, 2, 0],
                "error": "",
                "completedAt": 0.0,
                "revision": 3
            }],
            "history": [{"downBps": 1024, "upBps": 512}]
        }"#;
        let frame: LiveWsFrame = serde_json::from_str(json).expect("snapshot frame");
        match frame {
            LiveWsFrame::Snapshot {
                global,
                torrents,
                history,
            } => {
                assert!(global.engine_ready);
                assert_eq!(torrents.len(), 1);
                assert_eq!(torrents[0].revision, 3);
                assert_eq!(history[0].down_bps(), 1024);
            }
            other => panic!("unexpected frame: {other:?}"),
        }

        let delta_json = r#"{
            "type": "fileDeltas",
            "torrentId": "t1",
            "deltas": [[0, 4096, "entry-1"], [3, 1024, null]]
        }"#;
        let delta: LiveWsFrame = serde_json::from_str(delta_json).expect("fileDeltas frame");
        match delta {
            LiveWsFrame::FileDeltas { torrent_id, deltas } => {
                assert_eq!(torrent_id, "t1");
                assert_eq!(deltas.len(), 2);
                assert_eq!(deltas[0], (0, 4096, Some("entry-1".to_owned())));
                assert_eq!(deltas[1], (3, 1024, None));
            }
            other => panic!("unexpected frame: {other:?}"),
        }
    }
}
