//! The torrent worker: one lazily started librqbit session per account (so the same torrent in
//! two accounts never shares state), starting and stopping torrents as their rows ask, the
//! incremental commit of finished files into Files, 1 Hz telemetry and the lifecycle
//! (recovery at startup, `set_enabled`, `close`).
//!
//! The module's row is the source of truth for what the user chose; this worker reports
//! progress with `service_torrents_worker` and never changes the user's options.
//!
//! Listening: the first account session binds `DAR_TORRENTS_LISTEN_PORT`; sessions opened while
//! it is held bind an ephemeral port (announced to trackers as such), and the configured port
//! passes to the next session opened after its holder closes.

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use librqbit::api::TorrentIdOrHash;
use librqbit::limits::LimitsConfig;
use librqbit::storage::StorageFactoryExt;
use librqbit::{
    AddTorrent, AddTorrentOptions, AddTorrentResponse, DhtSessionConfig, ListenerMode,
    ListenerOptions, ManagedTorrent, Session, SessionOptions, TorrentStatsState,
};
use serde_json::{Map, Value, json};
use tokio::sync::{Semaphore, watch};
use tokio::task::JoinHandle;

use super::bencode::{self, Manifest, Metainfo};
use super::storage::{self, DarStagingFactory, Staging};
use super::{MAX_FILE_BYTES, TorrentsConfig, allowed_trackers, magnet_link, spec_flags};
use crate::blobs::Blobs;
use crate::db::Database;
use crate::error::{AppError, Result};

const ACTIVE_STATES: [&str; 4] = ["metadata", "downloading", "committing", "seeding"];
const HISTORY_POINTS: usize = 60;
const CHECKPOINT_EVERY: Duration = Duration::from_secs(10);
const PIECE_MAP_BUCKETS: usize = 64;
const COMMIT_BATCH: usize = 50;
const ENGINE_ERROR: &str = "engineError";

// ---------- Rows ----------

fn text<'a>(row: &'a Value, key: &str) -> &'a str {
    row[key].as_str().unwrap_or_default()
}

fn number(row: &Value, key: &str) -> f64 {
    row[key].as_f64().unwrap_or(0.0)
}

fn count(row: &Value, key: &str) -> u32 {
    row[key].as_u64().unwrap_or(0) as u32
}

fn now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as f64)
        .unwrap_or(0.0)
}

/// The account's Torrents preferences, defaults filled in.
#[derive(Clone, Debug, PartialEq)]
pub struct Prefs {
    pub folder: String,
    pub create_subfolder: bool,
    pub ratio_limit: f64,
    pub seed_minutes: u32,
    pub down_kib: u64,
    pub up_kib: u64,
    pub alt_down_kib: u64,
    pub alt_up_kib: u64,
    pub alt_speed: bool,
    pub dht: bool,
    pub auto_commit: bool,
}

impl Prefs {
    pub fn from_saved(saved: &Map<String, Value>) -> Prefs {
        let merged = crate::preferences::merge(saved, &Map::new())
            .or_else(|_| crate::preferences::merge(&Map::new(), &Map::new()))
            .unwrap_or_default();
        let flag = |k: &str, d: bool| merged.get(k).and_then(Value::as_bool).unwrap_or(d);
        let whole = |k: &str, d: u64| merged.get(k).and_then(Value::as_u64).unwrap_or(d);
        Prefs {
            folder: merged
                .get("torrentsFolder")
                .and_then(Value::as_str)
                .unwrap_or("downloads")
                .to_owned(),
            create_subfolder: flag("torrentsCreateSubfolder", true),
            ratio_limit: merged
                .get("torrentsRatioLimit")
                .and_then(Value::as_f64)
                .unwrap_or(2.0),
            seed_minutes: whole("torrentsSeedMinutes", 0) as u32,
            down_kib: whole("torrentsDownLimitKib", 0),
            up_kib: whole("torrentsUpLimitKib", 0),
            alt_down_kib: whole("torrentsAltDownLimitKib", 2048),
            alt_up_kib: whole("torrentsAltUpLimitKib", 512),
            alt_speed: flag("torrentsAltSpeed", false),
            dht: flag("torrentsDht", true),
            auto_commit: flag("torrentsAutoCommitFiles", true),
        }
    }

    /// The effective (down, up) limits in KiB/s, 0 for none.
    fn limits(&self, config: &TorrentsConfig) -> (u64, u64) {
        let (d, u) = if self.alt_speed {
            (self.alt_down_kib, self.alt_up_kib)
        } else {
            (self.down_kib, self.up_kib)
        };
        let cap = |user: u64, host: u64| match (user, host) {
            (0, h) => h,
            (u, 0) => u,
            (u, h) => u.min(h),
        };
        (cap(d, config.global_down_kib), cap(u, config.global_up_kib))
    }
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs::from_saved(&Map::new())
    }
}

fn bps(kib: u64) -> Option<NonZeroU32> {
    NonZeroU32::new(kib.saturating_mul(1024).min(u32::MAX as u64) as u32)
}

// ---------- State ----------

/// What the worker knows of a torrent's content once its metadata is known.
struct Loaded {
    manifest: Arc<Manifest>,
    /// Manifest index to engine file index.
    engine_index: Vec<usize>,
    trackers: Vec<String>,
}

#[derive(Clone, Default)]
struct Live {
    down_bps: u64,
    up_bps: u64,
    peers: u32,
    seeds: u32,
    eta: Option<u64>,
    piece_map: Vec<u8>,
    /// Downloaded bytes per manifest file.
    file_bytes: Vec<u64>,
}

enum Phase {
    /// Not in the engine.
    Idle,
    /// Waiting for a download slot.
    Queued,
    /// Resolving metadata or being added.
    Starting,
    /// In the engine; `paused` while the user pauses it.
    Running { paused: bool },
}

struct Entry {
    row: Value,
    phase: Phase,
    task: Option<JoinHandle<()>>,
    handle: Option<Arc<ManagedTorrent>>,
    staging: Option<Arc<Staging>>,
    loaded: Option<Arc<Loaded>>,
    /// Manifest file index to its Files entry.
    committed: HashMap<u32, String>,
    committing: bool,
    retry: Option<(u8, Instant)>,
    space: Option<crate::staging::Reservation>,
    live: Live,
    uploaded_base: f64,
    saved: (f64, f64),
    last_checkpoint: Instant,
    seeding_since: Option<Instant>,
    queued_at: Instant,
}

impl Entry {
    fn new(row: Value) -> Entry {
        Entry {
            saved: (
                number(&row, "downloadedBytes"),
                number(&row, "uploadedBytes"),
            ),
            uploaded_base: number(&row, "uploadedBytes"),
            row,
            phase: Phase::Idle,
            task: None,
            handle: None,
            staging: None,
            loaded: None,
            committed: HashMap::new(),
            committing: false,
            retry: None,
            space: None,
            live: Live::default(),
            last_checkpoint: Instant::now(),
            seeding_since: None,
            queued_at: Instant::now(),
        }
    }

    fn owner(&self) -> &str {
        text(&self.row, "ownerId")
    }

    fn state(&self) -> &str {
        text(&self.row, "state")
    }

    fn reserve_remaining(&mut self, root: &Path) -> bool {
        let Some(flags) = spec_flags(text(&self.row, "selectedSpec"), self.live.file_bytes.len())
        else {
            return false;
        };
        let present: u64 = self
            .live
            .file_bytes
            .iter()
            .zip(flags)
            .filter_map(|(size, on)| on.then_some(*size))
            .sum();
        let needed = (number(&self.row, "selectedBytes") as u64).saturating_sub(present);
        self.space
            .as_mut()
            .is_some_and(|s| s.resize(root, needed).is_ok())
    }

    fn counts_toward_limit(&self) -> bool {
        matches!(
            self.phase,
            Phase::Starting | Phase::Running { paused: false }
        ) && self.state() != "seeding"
    }
}

struct OwnerSession {
    session: Arc<Session>,
    port: u16,
    dht: bool,
}

struct Inner {
    db: Database,
    blobs: Blobs,
    root: PathBuf,
    config: TorrentsConfig,
    enabled: AtomicBool,
    closed: AtomicBool,
    torrents: Mutex<HashMap<String, Entry>>,
    sessions: tokio::sync::Mutex<HashMap<String, OwnerSession>>,
    prefs: Mutex<HashMap<String, Prefs>>,
    history: Mutex<HashMap<String, VecDeque<(u64, u64)>>>,
    commits: Arc<Semaphore>,
    stop: watch::Sender<bool>,
    ticker: Mutex<Option<JoinHandle<()>>>,
    /// Starting, stopping and enabling happen one at a time.
    lifecycle: tokio::sync::Mutex<()>,
}

/// The torrent worker; cheap to clone.
#[derive(Clone)]
pub struct TorrentsRuntime {
    inner: Arc<Inner>,
}

impl TorrentsRuntime {
    pub fn new(db: Database, blobs: Blobs, root: &Path, config: TorrentsConfig) -> Self {
        let workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1)
            .clamp(1, 4);
        TorrentsRuntime {
            inner: Arc::new(Inner {
                db,
                blobs,
                root: root.to_owned(),
                config,
                enabled: AtomicBool::new(false),
                closed: AtomicBool::new(false),
                torrents: Mutex::new(HashMap::new()),
                sessions: tokio::sync::Mutex::new(HashMap::new()),
                prefs: Mutex::new(HashMap::new()),
                history: Mutex::new(HashMap::new()),
                commits: Arc::new(Semaphore::new(workers)),
                stop: watch::channel(false).0,
                ticker: Mutex::new(None),
                lifecycle: tokio::sync::Mutex::new(()),
            }),
        }
    }

    pub fn config(&self) -> &TorrentsConfig {
        &self.inner.config
    }

    /// Changes once, when the worker closes (live sockets end then).
    pub fn stopping(&self) -> watch::Receiver<bool> {
        self.inner.stop.subscribe()
    }

    /// Whether the engine may run (the host allows it and the app is on).
    pub fn engine_ready(&self) -> bool {
        self.inner.config.enable && self.inner.enabled.load(Ordering::Acquire)
    }

    /// Startup: loads every torrent and resumes the active ones when the app is on.
    pub async fn start(&self, app_enabled: bool) {
        let ticker = tokio::spawn(tick_loop(self.inner.clone(), self.inner.stop.subscribe()));
        *self.inner.ticker.lock().expect("ticker") = Some(ticker);
        if app_enabled {
            self.set_enabled(true).await;
        }
    }

    /// Off: every torrent is paused and leaves the engine, staging and Files stay. On: torrents
    /// are loaded again (all paused by then; the user resumes them).
    pub async fn set_enabled(&self, enabled: bool) {
        let inner = &self.inner;
        let _turn = inner.lifecycle.lock().await;
        if inner.closed.load(Ordering::Acquire) {
            return;
        }
        inner.enabled.store(enabled, Ordering::Release);
        if !enabled {
            if let Err(e) = inner
                .db
                .call("service_torrents_worker", json!(["pauseAll", "{}"]))
                .await
            {
                eprintln!("Torrents: pausing every torrent failed ({}).", e.code);
            }
            inner.stop_everything().await;
        }
        match inner
            .db
            .read("service_torrents_worker", json!(["listAll", "{}"]))
            .await
        {
            Ok(all) => {
                let items = all["items"].as_array().cloned().unwrap_or_default();
                let ids: Vec<String> = {
                    let mut torrents = inner.torrents.lock().expect("torrents");
                    let mut ids = Vec::new();
                    for row in items {
                        let id = text(&row, "id").to_owned();
                        match torrents.get_mut(&id) {
                            Some(e) => e.row = row,
                            None => {
                                torrents.insert(id.clone(), Entry::new(row));
                            }
                        }
                        ids.push(id);
                    }
                    ids
                };
                for id in ids {
                    inner.load_committed(&id);
                    if enabled {
                        reconcile(inner, &id).await;
                    }
                }
            }
            Err(e) => eprintln!("Torrents: the torrent list could not be read ({}).", e.code),
        }
    }

    /// Stops every torrent and session, checkpointing progress first.
    pub async fn close(&self) {
        let inner = &self.inner;
        let _turn = inner.lifecycle.lock().await;
        inner.closed.store(true, Ordering::Release);
        inner.enabled.store(false, Ordering::Release);
        let _ = inner.stop.send(true);
        let ticker = inner.ticker.lock().expect("ticker").take();
        if let Some(t) = ticker {
            t.abort();
            let _ = t.await;
        }
        let saves: Vec<(String, Value)> = {
            let torrents = inner.torrents.lock().expect("torrents");
            torrents
                .iter()
                .filter(|(_, e)| matches!(e.phase, Phase::Running { .. }))
                .map(|(id, e)| {
                    let uploaded = e.uploaded_base
                        + e.handle
                            .as_ref()
                            .map(|h| h.stats().uploaded_bytes as f64)
                            .unwrap_or(0.0);
                    let downloaded: u64 = e.live.file_bytes.iter().sum();
                    (
                        id.clone(),
                        json!({ "id": id, "downloadedBytes": downloaded.max(e.saved.0 as u64) as f64,
                            "uploadedBytes": uploaded }),
                    )
                })
                .collect()
        };
        for (_, doc) in saves {
            let _ = inner
                .db
                .call(
                    "service_torrents_worker",
                    json!(["checkpoint", doc.to_string()]),
                )
                .await;
        }
        inner.stop_everything().await;
    }

    // ---------- Preferences ----------

    /// The account's preferences, read fresh; applies changed speed limits to its session.
    pub async fn prefs(&self, session_id: &str, owner: &str) -> Prefs {
        let prefs = match self
            .inner
            .db
            .read("service_pim", json!([session_id, "preferences", "{}"]))
            .await
        {
            Ok(v) => {
                let saved: Map<String, Value> =
                    serde_json::from_str(v["value"]["value"].as_str().unwrap_or("{}"))
                        .unwrap_or_default();
                Prefs::from_saved(&saved)
            }
            Err(_) => self.cached_prefs(owner),
        };
        let changed = {
            let mut all = self.inner.prefs.lock().expect("prefs");
            all.insert(owner.to_owned(), prefs.clone()) != Some(prefs.clone())
        };
        if changed {
            self.inner.apply_limits(owner, &prefs).await;
        }
        prefs
    }

    pub fn cached_prefs(&self, owner: &str) -> Prefs {
        self.inner
            .prefs
            .lock()
            .expect("prefs")
            .get(owner)
            .cloned()
            .unwrap_or_default()
    }

    // ---------- Rows from user operations ----------

    /// Records the module's row after a user operation and acts on it.
    pub async fn apply(&self, row: &Value) {
        let id = text(row, "id").to_owned();
        if id.is_empty() {
            return;
        }
        let _turn = self.inner.lifecycle.lock().await;
        {
            let mut torrents = self.inner.torrents.lock().expect("torrents");
            match torrents.get_mut(&id) {
                Some(e) => {
                    if count(row, "revision") < count(&e.row, "revision") {
                        return;
                    }
                    e.retry = None;
                    e.row = row.clone();
                }
                None => {
                    torrents.insert(id.clone(), Entry::new(row.clone()));
                }
            }
        }
        reconcile(&self.inner, &id).await;
    }

    /// After a selection change: the engine downloads the new set, and a finished torrent with
    /// new files goes back to downloading.
    pub async fn selection_changed(&self, row: &Value) {
        let id = text(row, "id").to_owned();
        let turn = self.inner.lifecycle.lock().await;
        let known = {
            let mut torrents = self.inner.torrents.lock().expect("torrents");
            if torrents
                .get(&id)
                .is_some_and(|e| count(row, "revision") < count(&e.row, "revision"))
            {
                return;
            }
            torrents.get_mut(&id).map(|e| {
                e.row = row.clone();
                e.retry = None;
                let only = e.loaded.as_ref().map(|l| only_files(&e.row, l));
                (
                    e.handle.clone(),
                    e.owner().to_owned(),
                    only,
                    e.state().to_owned(),
                )
            })
        };
        let Some((handle, owner, only, state)) = known else {
            drop(turn);
            return self.apply(row).await;
        };
        if let (Some(handle), Some(only)) = (handle, only) {
            let reserved = {
                let mut torrents = self.inner.torrents.lock().expect("torrents");
                let Some(e) = torrents.get_mut(&id) else {
                    return;
                };
                e.state() == "paused" || e.reserve_remaining(&self.inner.root)
            };
            if !reserved {
                self.inner.stop(&id).await;
                self.inner.fail(&id, "storageUnavailable").await;
                return;
            }
            let session = self
                .inner
                .sessions
                .lock()
                .await
                .get(&owner)
                .map(|s| s.session.clone());
            if let Some(session) = session {
                let set: HashSet<usize> = only.into_iter().collect();
                if session.update_only_files(&handle, &set).await.is_err() {
                    // librqbit cannot change the selection while verifying
                    // existing pieces. Requeue it with the new selection.
                    self.inner.stop(&id).await;
                }
            }
        }
        if state == "completed" {
            // Its staging is gone: download the new selection from scratch.
            self.inner
                .checkpoint(&id, json!({ "id": id, "state": "downloading" }))
                .await;
        }
        reconcile(&self.inner, &id).await;
    }

    /// Verifies the staged data again: the torrent leaves the engine and is added anew.
    pub async fn recheck(&self, row: &Value) {
        let id = text(row, "id").to_owned();
        {
            let _turn = self.inner.lifecycle.lock().await;
            self.inner.stop(&id).await;
        }
        self.apply(row).await;
    }

    /// After `remove`: the engine forgets it and its staging is deleted (Files keep theirs).
    pub async fn removed(&self, id: &str) {
        let _turn = self.inner.lifecycle.lock().await;
        let owner = self
            .inner
            .torrents
            .lock()
            .expect("torrents")
            .get(id)
            .map(|e| e.owner().to_owned());
        self.inner.stop(id).await;
        self.inner.torrents.lock().expect("torrents").remove(id);
        if let Some(owner) = owner {
            self.inner.remove_staging(&owner, id).await;
        }
    }

    /// The account's committed files of a torrent, from the module's `get` (authoritative).
    pub fn remember_committed(&self, id: &str, files: &[Value]) {
        let mut torrents = self.inner.torrents.lock().expect("torrents");
        if let Some(e) = torrents.get_mut(id) {
            for f in files {
                if let (Some(i), Some(entry)) = (f["fileIndex"].as_u64(), f["fileEntryId"].as_str())
                {
                    e.committed.insert(i as u32, entry.to_owned());
                }
            }
        }
    }

    // ---------- Views ----------

    /// A row with the live figures the client shows.
    pub fn summary(&self, row: &Value) -> Value {
        let id = text(row, "id");
        let torrents = self.inner.torrents.lock().expect("torrents");
        let live = torrents.get(id).map(|e| e.live.clone()).unwrap_or_default();
        let mut out = row.clone();
        let tick = tick_json(row, &live);
        if let (Some(o), Value::Object(t)) = (out.as_object_mut(), tick) {
            for (k, v) in t {
                if !o.contains_key(&k) || k != "id" {
                    o.insert(k, v);
                }
            }
        }
        out
    }

    /// Engine figures and limits for one account.
    pub fn global(&self, owner: &str) -> Value {
        let prefs = self.cached_prefs(owner);
        let (mut down, mut up) = (0u64, 0u64);
        for e in self.inner.torrents.lock().expect("torrents").values() {
            if e.owner() == owner {
                down += e.live.down_bps;
                up += e.live.up_bps;
            }
        }
        let (port, dht) = self
            .inner
            .sessions
            .try_lock()
            .ok()
            .and_then(|s| s.get(owner).map(|s| (s.port, s.dht)))
            .unwrap_or((
                self.inner.config.listen_port,
                self.inner.config.enable_dht && prefs.dht,
            ));
        json!({
            "downBps": down,
            "upBps": up,
            "altSpeed": prefs.alt_speed,
            "downLimitKib": prefs.down_kib,
            "upLimitKib": prefs.up_kib,
            "altDownLimitKib": prefs.alt_down_kib,
            "altUpLimitKib": prefs.alt_up_kib,
            "listenPort": port,
            "dhtEnabled": dht,
            "engineReady": self.engine_ready(),
        })
    }

    /// The live `snapshot` frame for one account.
    pub fn snapshot(&self, owner: &str) -> Value {
        let ticks: Vec<Value> = {
            let torrents = self.inner.torrents.lock().expect("torrents");
            let mut own: Vec<&Entry> = torrents.values().filter(|e| e.owner() == owner).collect();
            own.sort_by(|a, b| {
                number(&b.row, "createdAt")
                    .total_cmp(&number(&a.row, "createdAt"))
                    .then_with(|| text(&a.row, "id").cmp(text(&b.row, "id")))
            });
            own.iter().map(|e| tick_json(&e.row, &e.live)).collect()
        };
        let history: Vec<Value> = self
            .inner
            .history
            .lock()
            .expect("history")
            .get(owner)
            .map(|h| h.iter().map(|(d, u)| json!([d, u])).collect())
            .unwrap_or_default();
        json!({ "type": "snapshot", "global": self.global(owner), "torrents": ticks, "history": history })
    }

    /// Each manifest file's (downloaded bytes, Files entry): what `fileDeltas` compares.
    pub fn file_states(&self, owner: &str, id: &str) -> Option<Vec<(u64, Option<String>)>> {
        let torrents = self.inner.torrents.lock().expect("torrents");
        let e = torrents.get(id).filter(|e| e.owner() == owner)?;
        let n = count(&e.row, "fileCount") as usize;
        let sizes: Option<Vec<u64>> = e
            .loaded
            .as_ref()
            .map(|l| l.manifest.files.iter().map(|f| f.2).collect());
        Some(
            (0..n)
                .map(|i| {
                    let committed = e.committed.get(&(i as u32)).cloned();
                    let bytes = match (&committed, &sizes) {
                        (Some(_), Some(s)) => s.get(i).copied().unwrap_or(0),
                        _ => e.live.file_bytes.get(i).copied().unwrap_or(0),
                    };
                    (bytes, committed)
                })
                .collect(),
        )
    }

    /// Trackers and connected peers of a running torrent.
    pub fn details(&self, id: &str) -> (Vec<Value>, Vec<Value>) {
        let torrents = self.inner.torrents.lock().expect("torrents");
        let Some(e) = torrents.get(id) else {
            return (Vec::new(), Vec::new());
        };
        let running = matches!(e.phase, Phase::Running { paused: false });
        let trackers = e
            .loaded
            .as_ref()
            .map(|l| {
                l.trackers
                    .iter()
                    .enumerate()
                    .map(|(tier, url)| {
                        json!({ "url": redact_tracker(url), "tier": tier, "status": if running { "working" } else { "idle" },
                            "peers": 0, "seeds": 0, "leeches": 0, "message": "", "nextAnnounceSeconds": null })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let mut peers = Vec::new();
        if let Some(live) = e.handle.as_ref().and_then(|h| h.live()) {
            for (addr, p) in live.per_peer_stats_snapshot(Default::default()).peers {
                if p.state != "live" {
                    continue;
                }
                peers.push(json!({
                    "addr": addr,
                    "client": p.client_name.clone().unwrap_or_default(),
                    "flags": p.conn_kind.map(|k| format!("{k:?}")).unwrap_or_default(),
                    "progress": 0.0,
                    "downBps": 0,
                    "upBps": 0,
                    "downloadedBytes": p.counters.fetched_bytes,
                    "uploadedBytes": p.counters.uploaded_bytes,
                }));
                if peers.len() >= 200 {
                    break;
                }
            }
        }
        (trackers, peers)
    }

    /// A torrent's manifest: from memory, else its blob.
    pub async fn manifest(&self, row: &Value) -> Result<Arc<Manifest>> {
        let id = text(row, "id");
        if let Some(l) = self
            .inner
            .torrents
            .lock()
            .expect("torrents")
            .get(id)
            .and_then(|e| e.loaded.clone())
        {
            return Ok(l.manifest.clone());
        }
        let blob = text(row, "manifestBlobId");
        if blob.is_empty() {
            return Ok(Arc::new(Manifest::default()));
        }
        let bytes = tokio::fs::read(self.inner.blobs.path(blob)?)
            .await
            .map_err(|_| AppError::new("contentUnavailable", 503))?;
        let m: Manifest = serde_json::from_slice(&bytes).map_err(|_| AppError::internal())?;
        Ok(Arc::new(m))
    }

    pub fn blobs(&self) -> &Blobs {
        &self.inner.blobs
    }

    pub fn allow_private_trackers(&self) -> bool {
        self.inner.config.allow_private_trackers
    }
}

/// A tracker URL without its path and query, where passkeys live.
fn redact_tracker(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(u) => format!(
            "{}://{}{}",
            u.scheme(),
            u.host_str().unwrap_or_default(),
            u.port().map(|p| format!(":{p}")).unwrap_or_default()
        ),
        Err(_) => String::new(),
    }
}

fn tick_json(row: &Value, live: &Live) -> Value {
    let selected = number(row, "selectedBytes");
    let downloaded = number(row, "downloadedBytes");
    let progress = if selected > 0.0 {
        (downloaded / selected).clamp(0.0, 1.0)
    } else if count(row, "fileCount") > 0 {
        1.0
    } else {
        0.0
    };
    let state = text(row, "state");
    let moving = state == "downloading" || state == "seeding" || state == "metadata";
    json!({
        "id": text(row, "id"),
        "state": state,
        "downloadedBytes": downloaded,
        "uploadedBytes": number(row, "uploadedBytes"),
        "selectedBytes": selected,
        "selectedCount": count(row, "selectedCount"),
        "committedCount": count(row, "committedCount"),
        "downBps": if moving { live.down_bps } else { 0 },
        "upBps": if moving { live.up_bps } else { 0 },
        "etaSeconds": if state == "downloading" { live.eta } else { None },
        "peers": if moving { live.peers } else { 0 },
        "seeds": if moving { live.seeds } else { 0 },
        "progress": progress,
        "pieceMap": live.piece_map,
        "error": text(row, "error"),
        "completedAt": number(row, "completedAt"),
        "revision": count(row, "revision"),
    })
}

/// The engine file indices to download: selected files that fit in Files.
fn only_files(row: &Value, loaded: &Loaded) -> Vec<usize> {
    let n = loaded.manifest.files.len();
    let flags = spec_flags(text(row, "selectedSpec"), n).unwrap_or_else(|| vec![true; n]);
    flags
        .iter()
        .enumerate()
        .filter(|(i, f)| **f && loaded.manifest.files[*i].2 <= MAX_FILE_BYTES)
        .map(|(i, _)| loaded.engine_index[i])
        .collect()
}

/// Per-bucket completion (0..=4) across the selected files, in torrent order.
fn piece_map(manifest: &Manifest, selected: &[bool], bytes: &[u64]) -> Vec<u8> {
    let total: u64 = manifest
        .files
        .iter()
        .enumerate()
        .filter(|(i, _)| selected.get(*i).copied().unwrap_or(false))
        .map(|(_, f)| f.2)
        .sum();
    if total == 0 {
        return Vec::new();
    }
    let buckets = PIECE_MAP_BUCKETS;
    let mut have = vec![0f64; buckets];
    let mut size = vec![0f64; buckets];
    let mut offset = 0u64;
    for (i, f) in manifest.files.iter().enumerate() {
        if !selected.get(i).copied().unwrap_or(false) || f.2 == 0 {
            continue;
        }
        let done = bytes.get(i).copied().unwrap_or(0).min(f.2) as f64 / f.2 as f64;
        let (start, end) = (offset, offset + f.2);
        offset = end;
        let first = (start as u128 * buckets as u128 / total as u128) as usize;
        let last = (((end - 1) as u128 * buckets as u128) / total as u128) as usize;
        for b in first..=last.min(buckets - 1) {
            let b_start = (b as u128 * total as u128 / buckets as u128) as u64;
            let b_end = ((b + 1) as u128 * total as u128 / buckets as u128) as u64;
            let overlap = end.min(b_end).saturating_sub(start.max(b_start)) as f64;
            size[b] += overlap;
            have[b] += overlap * done;
        }
    }
    have.iter()
        .zip(&size)
        .map(|(h, s)| {
            if *s <= 0.0 {
                0
            } else {
                ((h / s) * 4.0).floor().clamp(0.0, 4.0) as u8
            }
        })
        .collect()
}

// ---------- The worker ----------

impl Inner {
    fn base(&self, owner: &str, id: &str) -> Option<PathBuf> {
        let safe = |s: &str| {
            !s.is_empty()
                && s.len() <= 128
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        };
        (safe(owner) && safe(id)).then(|| self.root.join("torrents").join(owner).join(id))
    }

    fn committed_file(&self, owner: &str, id: &str) -> Option<PathBuf> {
        self.base(owner, id).map(|b| b.join("committed.json"))
    }

    /// Committed files remembered from earlier runs.
    fn load_committed(&self, id: &str) {
        let mut torrents = self.torrents.lock().expect("torrents");
        let Some(e) = torrents.get_mut(id) else {
            return;
        };
        let Some(path) = self.committed_file(e.owner(), id) else {
            return;
        };
        if let Ok(bytes) = std::fs::read(path)
            && let Ok(map) = serde_json::from_slice::<HashMap<String, String>>(&bytes)
        {
            for (k, v) in map {
                if let Ok(i) = k.parse::<u32>() {
                    e.committed.entry(i).or_insert(v);
                }
            }
        }
    }

    fn save_committed(&self, owner: &str, id: &str, committed: &HashMap<u32, String>) {
        let Some(path) = self.committed_file(owner, id) else {
            return;
        };
        let map: HashMap<String, &String> =
            committed.iter().map(|(k, v)| (k.to_string(), v)).collect();
        if let Ok(bytes) = serde_json::to_vec(&map) {
            let _ = crate::root::write_durable_file(&path, &bytes);
        }
    }

    async fn checkpoint(&self, id: &str, doc: Value) -> Option<Value> {
        match self
            .db
            .call(
                "service_torrents_worker",
                json!(["checkpoint", doc.to_string()]),
            )
            .await
        {
            Ok(v) => {
                let row = v["torrent"].clone();
                if let Some(e) = self.torrents.lock().expect("torrents").get_mut(id) {
                    if count(&row, "revision") < count(&e.row, "revision")
                        || count(&row, "committedCount") < count(&e.row, "committedCount")
                        || e.state() == "error" && text(&row, "state") != "error"
                    {
                        return None;
                    }
                    e.row = row.clone();
                }
                Some(row)
            }
            Err(e) => {
                if e.code == "notFound" {
                    self.torrents.lock().expect("torrents").remove(id);
                }
                None
            }
        }
    }

    async fn fail(&self, id: &str, message: &str) {
        self.checkpoint(id, json!({ "id": id, "state": "error", "error": message }))
            .await;
    }

    async fn remove_staging(&self, owner: &str, id: &str) {
        if let Some(base) = self.base(owner, id) {
            let _ = tokio::fs::remove_dir_all(base).await;
        }
    }

    /// Takes a torrent out of the engine.
    async fn stop(&self, id: &str) {
        let (task, handle, owner, staging) = {
            let mut torrents = self.torrents.lock().expect("torrents");
            let Some(e) = torrents.get_mut(id) else {
                return;
            };
            e.phase = Phase::Idle;
            e.retry = None;
            e.space = None;
            e.live = Live {
                file_bytes: std::mem::take(&mut e.live.file_bytes),
                piece_map: std::mem::take(&mut e.live.piece_map),
                ..Live::default()
            };
            e.seeding_since = None;
            (
                e.task.take(),
                e.handle.take(),
                e.owner().to_owned(),
                e.staging.take(),
            )
        };
        if let Some(task) = task {
            task.abort();
            let _ = task.await;
        }
        if let Some(handle) = handle {
            let session = self
                .sessions
                .lock()
                .await
                .get(&owner)
                .map(|s| s.session.clone());
            if let Some(session) = session {
                let _ = session
                    .delete(TorrentIdOrHash::Id(handle.id()), false)
                    .await;
            }
        }
        if let Some(staging) = staging {
            staging.close_all();
        }
        self.close_idle_session(&owner).await;
    }

    async fn stop_everything(&self) {
        let ids: Vec<String> = self
            .torrents
            .lock()
            .expect("torrents")
            .keys()
            .cloned()
            .collect();
        for id in ids {
            self.stop(&id).await;
        }
        let sessions: Vec<OwnerSession> =
            self.sessions.lock().await.drain().map(|(_, s)| s).collect();
        for s in sessions {
            s.session.stop().await;
        }
    }

    /// An account session with no torrents left is stopped (its port and DHT node too).
    async fn close_idle_session(&self, owner: &str) {
        let busy = self
            .torrents
            .lock()
            .expect("torrents")
            .values()
            .any(|e| e.owner() == owner && !matches!(e.phase, Phase::Idle | Phase::Queued));
        if busy {
            return;
        }
        let session = self.sessions.lock().await.remove(owner);
        if let Some(s) = session {
            s.session.stop().await;
        }
    }

    async fn apply_limits(&self, owner: &str, prefs: &Prefs) {
        let (down, up) = prefs.limits(&self.config);
        if let Some(s) = self.sessions.lock().await.get(owner) {
            s.session.ratelimits.set_download_bps(bps(down));
            s.session.ratelimits.set_upload_bps(bps(up));
        }
    }

    /// The account's session, opened on first use.
    async fn session(&self, owner: &str) -> std::result::Result<Arc<Session>, String> {
        let mut sessions = self.sessions.lock().await;
        if let Some(s) = sessions.get(owner) {
            return Ok(s.session.clone());
        }
        let prefs = self
            .prefs
            .lock()
            .expect("prefs")
            .get(owner)
            .cloned()
            .unwrap_or_default();
        let folder = self.root.join("torrents").join(owner);
        tokio::fs::create_dir_all(&folder)
            .await
            .map_err(|_| "storageUnavailable".to_owned())?;
        let main_taken = sessions
            .values()
            .any(|s| self.config.listen_port != 0 && s.port == self.config.listen_port);
        let dht = self.config.enable_dht && prefs.dht;
        let (down, up) = prefs.limits(&self.config);
        let ip = self
            .config
            .bind_address
            .unwrap_or(IpAddr::V6(Ipv6Addr::UNSPECIFIED));
        let options = |port: u16| SessionOptions {
            dht: dht.then(|| DhtSessionConfig {
                bootstrap_addrs: None,
                port: None,
                persistence: None,
            }),
            bind_device_name: self.config.bind_interface.clone(),
            disable_trackers: false,
            fastresume: false,
            persistence: None,
            listen: Some(ListenerOptions {
                mode: ListenerMode::TcpAndUtp,
                listen_addr: SocketAddr::new(ip, port),
                enable_upnp_port_forwarding: false,
                ipv4_only: ip.is_ipv4(),
                ..Default::default()
            }),
            // Local service discovery multicasts on the LAN; a server has no use for it.
            disable_local_service_discovery: true,
            ipv4_only: ip.is_ipv4(),
            ratelimits: LimitsConfig {
                download_bps: bps(down),
                upload_bps: bps(up),
            },
            concurrent_init_limit: Some(2),
            ..Default::default()
        };
        let first = if main_taken {
            0
        } else {
            self.config.listen_port
        };
        let session = match Session::new_with_opts(folder.clone(), options(first)).await {
            Ok(s) => s,
            Err(_) if first != 0 => Session::new_with_opts(folder, options(0))
                .await
                .map_err(|_| "engineUnavailable".to_owned())?,
            Err(_) => return Err("engineUnavailable".into()),
        };
        let port = session
            .listen_addr()
            .map(|a| a.port())
            .or_else(|| session.announce_port())
            .unwrap_or(0);
        sessions.insert(
            owner.to_owned(),
            OwnerSession {
                session: session.clone(),
                port,
                dht,
            },
        );
        Ok(session)
    }

    /// The torrent's `.torrent` bytes: kept in staging, its blob, or resolved from the magnet.
    async fn metainfo(
        &self,
        session: &Arc<Session>,
        row: &Value,
        base: &Path,
    ) -> std::result::Result<(Vec<u8>, bool), String> {
        let kept = base.join("meta.torrent");
        if let Ok(bytes) = tokio::fs::read(&kept).await {
            return Ok((bytes, false));
        }
        let blob = text(row, "metainfoBlobId");
        if !blob.is_empty() {
            let path = self
                .blobs
                .path(blob)
                .map_err(|_| "contentUnavailable".to_owned())?;
            let bytes = tokio::fs::read(path)
                .await
                .map_err(|_| "contentUnavailable".to_owned())?;
            return Ok((bytes, false));
        }
        let magnet = librqbit::Magnet::parse(text(row, "magnetUri"))
            .map_err(|_| "invalidInput".to_owned())?;
        let hash = magnet.as_id20().ok_or("invalidInput")?.as_string();
        let trackers = allowed_trackers(&magnet.trackers, self.config.allow_private_trackers).await;
        let link = magnet_link(&hash, magnet.name.as_deref(), &trackers);
        let response = session
            .add_torrent(
                AddTorrent::from_url(link),
                Some(AddTorrentOptions {
                    list_only: true,
                    output_folder: Some(base.join("data").to_string_lossy().into_owned()),
                    ..Default::default()
                }),
            )
            .await
            .map_err(|_| "metadataUnavailable".to_owned())?;
        let AddTorrentResponse::ListOnly(listed) = response else {
            return Err("metadataUnavailable".into());
        };
        let bytes = listed.torrent_bytes.to_vec();
        crate::root::write_durable_file(&kept, &bytes)
            .map_err(|_| "storageUnavailable".to_owned())?;
        Ok((bytes, true))
    }

    /// Records metadata learned from a magnet: the manifest blob, sizes and selection.
    async fn publish_metadata(
        &self,
        id: &str,
        row: &Value,
        meta: &Metainfo,
        manifest: &Manifest,
    ) -> std::result::Result<Value, String> {
        let manifest_json =
            serde_json::to_vec(manifest).map_err(|_| "storageUnavailable".to_owned())?;
        let size = manifest_json.len();
        let blob = self
            .blobs
            .store_bytes(manifest_json)
            .await
            .map_err(|_| "storageUnavailable".to_owned())?;
        let n = manifest.files.len();
        let flags = spec_flags(text(row, "selectedSpec"), n).unwrap_or_else(|| vec![true; n]);
        let selected: u64 = manifest
            .files
            .iter()
            .zip(&flags)
            .filter(|(_, f)| **f)
            .map(|(f, _)| f.2)
            .sum();
        let doc = json!({
            "id": id,
            "infoHash": meta.info_hash,
            "name": meta.name,
            "private": meta.private,
            "fileCount": n,
            "totalBytes": manifest.total_bytes() as f64,
            "selectedBytes": selected as f64,
            "manifestBlobId": blob,
            "manifestSize": size,
            "state": "downloading",
        });
        let v = self
            .db
            .call(
                "service_torrents_worker",
                json!(["setMetadata", doc.to_string()]),
            )
            .await
            .map_err(|e| e.code)?;
        Ok(v["torrent"].clone())
    }

    /// Resolves, checks and adds one torrent to its account's engine.
    async fn start_torrent(&self, id: &str) -> std::result::Result<(), String> {
        let (row, owner) = {
            let torrents = self.torrents.lock().expect("torrents");
            let e = torrents.get(id).ok_or("gone")?;
            (e.row.clone(), e.owner().to_owned())
        };
        let base =
            crate::staging::directory(&self.root, &["torrents", &owner, id]).map_err(|e| e.code)?;
        let session = self.session(&owner).await?;
        let (bytes, resolved) = self.metainfo(&session, &row, &base).await?;
        let meta = bencode::parse_metainfo(&bytes).map_err(|_| "invalidTorrent".to_owned())?;
        if meta.info_hash != text(&row, "infoHash") && text(&row, "infoHash").len() == 40 {
            return Err("invalidTorrent".into());
        }
        let manifest = Manifest::build(&meta.files);
        let trackers = allowed_trackers(&meta.trackers, self.config.allow_private_trackers).await;
        if meta.private && !meta.trackers.is_empty() && trackers.is_empty() {
            // A private torrent announces only to its own trackers; none may be contacted.
            return Err("addressNotAllowed".into());
        }
        // Resolution can take minutes. Serialize installation with user
        // changes only after network work, and use the latest saved choices.
        let _turn = self.lifecycle.lock().await;
        let mut row = {
            let torrents = self.torrents.lock().expect("torrents");
            torrents.get(id).ok_or("gone")?.row.clone()
        };
        if resolved || count(&row, "fileCount") as usize != manifest.files.len() {
            row = self.publish_metadata(id, &row, &meta, &manifest).await?;
        }
        let loaded = Arc::new(Loaded {
            manifest: Arc::new(manifest),
            engine_index: meta.engine_index.clone(),
            trackers: trackers.clone(),
        });
        let staging =
            Staging::open(base.join("data")).map_err(|_| "storageUnavailable".to_owned())?;
        // Account for pieces already allocated on restart. Sparse files
        // may have their final length before a single piece is present.
        let mut needed = 0u64;
        for (i, selected) in spec_flags(text(&row, "selectedSpec"), loaded.manifest.files.len())
            .ok_or("invalidInput")?
            .into_iter()
            .enumerate()
        {
            use std::os::unix::fs::MetadataExt;
            let size = loaded.manifest.files[i].2;
            if selected && size <= MAX_FILE_BYTES {
                let present = staging
                    .path(loaded.engine_index[i])
                    .symlink_metadata()
                    .map_or(0, |m| m.blocks() * 512);
                needed = needed.saturating_add(size.saturating_sub(present));
            }
        }
        let space = self
            .blobs
            .space
            .reserve(&base, needed)
            .map_err(|e| e.code)?;
        let only = {
            let mut torrents = self.torrents.lock().expect("torrents");
            let e = torrents.get_mut(id).ok_or("gone")?;
            e.row = row.clone();
            for i in e.committed.keys() {
                if let Some(engine) = loaded.engine_index.get(*i as usize) {
                    staging.mark_committed(*engine);
                }
            }
            only_files(&row, &loaded)
        };
        let paused = text(&row, "state") == "paused";
        let bare = bencode::bare_torrent(&bytes, &meta.info_span);
        let response = session
            .add_torrent(
                AddTorrent::from_bytes(bare),
                Some(AddTorrentOptions {
                    paused,
                    only_files: Some(only),
                    overwrite: true,
                    output_folder: Some(base.join("data").to_string_lossy().into_owned()),
                    storage_factory: Some(
                        DarStagingFactory {
                            staging: staging.clone(),
                        }
                        .boxed(),
                    ),
                    trackers: Some(trackers),
                    ..Default::default()
                }),
            )
            .await
            .map_err(|_| "engineError".to_owned())?;
        let handle = response.into_handle().ok_or("engineError")?;
        let mut torrents = self.torrents.lock().expect("torrents");
        let e = torrents.get_mut(id).ok_or("gone")?;
        e.handle = Some(handle);
        e.staging = Some(staging);
        e.space = Some(space);
        e.live.file_bytes = vec![0; loaded.manifest.files.len()];
        e.loaded = Some(loaded);
        e.uploaded_base = number(&e.row, "uploadedBytes");
        e.phase = Phase::Running { paused };
        e.task = None;
        Ok(())
    }
}

/// Brings a torrent's place in the engine in line with its row. Callers hold `lifecycle`.
async fn reconcile(inner: &Arc<Inner>, id: &str) {
    let (state, phase, owner, handle) = {
        let torrents = inner.torrents.lock().expect("torrents");
        let Some(e) = torrents.get(id) else {
            return;
        };
        let phase = match e.phase {
            Phase::Idle => 0,
            Phase::Queued => 1,
            Phase::Starting => 2,
            Phase::Running { paused: false } => 3,
            Phase::Running { paused: true } => 4,
        };
        (
            e.state().to_owned(),
            phase,
            e.owner().to_owned(),
            e.handle.clone(),
        )
    };
    let ready = inner.config.enable && inner.enabled.load(Ordering::Acquire);
    let wanted = ready && ACTIVE_STATES.contains(&state.as_str());
    let session = || async {
        inner
            .sessions
            .lock()
            .await
            .get(&owner)
            .map(|s| s.session.clone())
    };
    match (wanted, state.as_str(), phase) {
        // Paused by the user: kept in the engine, verified data and all.
        (false, "paused", 3) if ready => {
            if let (Some(h), Some(s)) = (handle, session().await) {
                let _ = s.pause(&h).await;
            }
            if let Some(e) = inner.torrents.lock().expect("torrents").get_mut(id) {
                e.phase = Phase::Running { paused: true };
                if let Some(space) = &mut e.space {
                    space.shrink(0);
                }
            }
        }
        (false, "paused", 4) if ready => {}
        (false, "completed", _) => {
            inner.stop(id).await;
            inner.remove_staging(&owner, id).await;
        }
        (false, _, 0) => {}
        (false, _, _) => inner.stop(id).await,
        (true, _, 0) => {
            if let Some(e) = inner.torrents.lock().expect("torrents").get_mut(id) {
                e.phase = Phase::Queued;
                e.queued_at = Instant::now();
            }
        }
        (true, _, 4) => {
            let reserved = inner
                .torrents
                .lock()
                .expect("torrents")
                .get_mut(id)
                .is_some_and(|e| e.reserve_remaining(&inner.root));
            if !reserved {
                inner.stop(id).await;
                inner.fail(id, "storageUnavailable").await;
                return;
            }
            if let (Some(h), Some(s)) = (handle, session().await) {
                let _ = s.unpause(&h).await;
            }
            if let Some(e) = inner.torrents.lock().expect("torrents").get_mut(id) {
                e.phase = Phase::Running { paused: false };
            }
        }
        (true, _, _) => {}
    }
}

/// Starts queued torrents while download slots are free (seeding ones need no slot).
fn schedule(inner: &Arc<Inner>) {
    let mut torrents = inner.torrents.lock().expect("torrents");
    let mut active = torrents
        .values()
        .filter(|e| e.counts_toward_limit())
        .count();
    let mut queued: Vec<(Instant, String)> = torrents
        .iter()
        .filter(|(_, e)| matches!(e.phase, Phase::Queued))
        .map(|(id, e)| (e.queued_at, id.clone()))
        .collect();
    queued.sort();
    for (_, id) in queued {
        let Some(e) = torrents.get_mut(&id) else {
            continue;
        };
        let seeding = e.state() == "seeding";
        if !seeding && active >= inner.config.max_active {
            continue;
        }
        if !seeding {
            active += 1;
        }
        e.phase = Phase::Starting;
        let worker = inner.clone();
        let torrent = id.clone();
        e.task = Some(tokio::spawn(async move {
            if let Err(message) = worker.start_torrent(&torrent).await {
                if message == "gone" {
                    return;
                }
                if let Some(e) = worker.torrents.lock().expect("torrents").get_mut(&torrent) {
                    e.phase = Phase::Idle;
                    e.task = None;
                }
                let known = message.len() <= 40 && message.bytes().all(|b| b.is_ascii_alphabetic());
                worker
                    .fail(&torrent, if known { &message } else { ENGINE_ERROR })
                    .await;
            }
        }));
    }
}

/// One second of telemetry, commits and state changes.
async fn tick(inner: &Arc<Inner>, workers: &mut tokio::task::JoinSet<()>) {
    if !inner.enabled.load(Ordering::Acquire) {
        return;
    }
    schedule(inner);
    let mut checkpoints: Vec<(String, Value)> = Vec::new();
    let mut commits = Vec::new();
    let mut failures: Vec<String> = Vec::new();
    let mut totals: HashMap<String, (u64, u64)> = HashMap::new();
    {
        let prefs = inner.prefs.lock().expect("prefs").clone();
        let mut torrents = inner.torrents.lock().expect("torrents");
        for (id, e) in torrents.iter_mut() {
            let owner = e.owner().to_owned();
            totals.entry(owner.clone()).or_default();
            let (Some(handle), Some(loaded)) = (e.handle.clone(), e.loaded.clone()) else {
                continue;
            };
            let stats = handle.stats();
            if matches!(stats.state, TorrentStatsState::Error) {
                failures.push(id.clone());
                continue;
            }
            let manifest = &loaded.manifest;
            let n = manifest.files.len();
            if !stats.file_progress.is_empty() {
                e.live.file_bytes = (0..n)
                    .map(|i| {
                        stats
                            .file_progress
                            .get(loaded.engine_index[i])
                            .copied()
                            .unwrap_or(0)
                            .min(manifest.files[i].2)
                    })
                    .collect();
            }
            if let Some(live) = &stats.live {
                e.live.down_bps = (live.download_speed.mbps * 1_048_576.0) as u64;
                e.live.up_bps = (live.upload_speed.mbps * 1_048_576.0) as u64;
                e.live.peers = live.snapshot.peer_stats.live;
                e.live.seeds = live.snapshot.peer_stats.live_seeders;
            } else {
                e.live.down_bps = 0;
                e.live.up_bps = 0;
                e.live.peers = 0;
                e.live.seeds = 0;
            }
            e.live.eta = handle
                .live()
                .and_then(|l| l.down_speed_estimator().time_remaining())
                .map(|d| d.as_secs());
            let t = totals.entry(owner.clone()).or_default();
            t.0 += e.live.down_bps;
            t.1 += e.live.up_bps;

            let flags =
                spec_flags(text(&e.row, "selectedSpec"), n).unwrap_or_else(|| vec![true; n]);
            e.live.piece_map = piece_map(manifest, &flags, &e.live.file_bytes);
            let wanted: Vec<usize> = (0..n)
                .filter(|i| flags[*i] && manifest.files[*i].2 <= MAX_FILE_BYTES)
                .collect();
            let done = |i: &usize| e.live.file_bytes.get(*i) == Some(&manifest.files[*i].2);
            let all_downloaded = wanted.iter().all(done);
            let all_committed = wanted
                .iter()
                .all(|i| e.committed.contains_key(&(*i as u32)));
            let downloaded: u64 = (0..n)
                .filter(|i| flags[*i])
                .map(|i| e.live.file_bytes.get(i).copied().unwrap_or(0))
                .sum();
            let uploaded = e.uploaded_base + stats.uploaded_bytes as f64;
            if let Some(space) = &mut e.space {
                space.shrink((number(&e.row, "selectedBytes") as u64).saturating_sub(downloaded));
            }
            let auto = prefs.get(&owner).map(|p| p.auto_commit).unwrap_or(true);
            if !e.committing
                && ACTIVE_STATES.contains(&e.state())
                && (auto || all_downloaded)
                && e.retry.is_none_or(|(_, when)| when <= Instant::now())
            {
                let ready: Vec<(u32, usize, u64, String)> = wanted
                    .iter()
                    .filter(|i| done(i) && !e.committed.contains_key(&(**i as u32)))
                    .take(COMMIT_BATCH)
                    .map(|i| {
                        (
                            *i as u32,
                            loaded.engine_index[*i],
                            manifest.files[*i].2,
                            manifest.relative_path(*i).unwrap_or_default(),
                        )
                    })
                    .collect();
                if !ready.is_empty() {
                    e.committing = true;
                    commits.push((id.clone(), count(&e.row, "revision"), ready));
                }
            }
            let state = e.state().to_owned();
            let mut doc = Map::new();
            if ACTIVE_STATES.contains(&state.as_str()) {
                let next = if all_committed {
                    "seeding"
                } else if all_downloaded {
                    "committing"
                } else {
                    "downloading"
                };
                let next = if next == "seeding" {
                    let since = *e.seeding_since.get_or_insert_with(Instant::now);
                    let ratio_limit = number(&e.row, "ratioLimit");
                    let minutes = count(&e.row, "seedMinutesLimit");
                    let base = downloaded.max(number(&e.row, "selectedBytes") as u64) as f64;
                    let ratio_done =
                        ratio_limit > 0.0 && base > 0.0 && uploaded / base >= ratio_limit;
                    let time_done =
                        minutes > 0 && since.elapsed() >= Duration::from_secs(minutes as u64 * 60);
                    if ratio_done || time_done {
                        "completed"
                    } else {
                        "seeding"
                    }
                } else {
                    e.seeding_since = None;
                    next
                };
                if next != state {
                    doc.insert("state".into(), json!(next));
                    if (next == "seeding" || next == "completed")
                        && number(&e.row, "completedAt") == 0.0
                    {
                        doc.insert("completedAt".into(), json!(now_ms().floor()));
                    }
                }
            }
            let progress = (downloaded as f64, uploaded.floor());
            if !doc.is_empty()
                || (progress != e.saved && e.last_checkpoint.elapsed() >= CHECKPOINT_EVERY)
            {
                doc.insert("id".into(), json!(id));
                doc.insert("expectedRevision".into(), e.row["revision"].clone());
                doc.insert("downloadedBytes".into(), json!(progress.0));
                doc.insert("uploadedBytes".into(), json!(progress.1));
                e.saved = progress;
                e.last_checkpoint = Instant::now();
                checkpoints.push((id.clone(), Value::Object(doc)));
            }
        }
    }
    {
        let mut history = inner.history.lock().expect("history");
        history.retain(|owner, _| totals.contains_key(owner));
        for (owner, (d, u)) in totals {
            let h = history.entry(owner).or_default();
            h.push_back((d, u));
            while h.len() > HISTORY_POINTS {
                h.pop_front();
            }
        }
    }
    for id in failures {
        let _turn = inner.lifecycle.lock().await;
        inner.stop(&id).await;
        inner.fail(&id, ENGINE_ERROR).await;
    }
    for (id, revision, files) in commits {
        let worker = inner.clone();
        workers.spawn(async move { commit_batch(worker, id, revision, files).await });
    }
    for (id, doc) in checkpoints {
        let before = inner
            .torrents
            .lock()
            .expect("torrents")
            .get(&id)
            .map(|e| e.state().to_owned());
        if let Some(row) = inner.checkpoint(&id, doc).await
            && before.as_deref() != Some(text(&row, "state"))
        {
            let _turn = inner.lifecycle.lock().await;
            reconcile(inner, &id).await;
        }
    }
}

/// Hashes and stores finished files (at most four at once across the instance), then commits
/// them into Files in one transaction.
async fn commit_batch(
    inner: Arc<Inner>,
    id: String,
    revision: u32,
    files: Vec<(u32, usize, u64, String)>,
) {
    let staging = inner
        .torrents
        .lock()
        .expect("torrents")
        .get(&id)
        .and_then(|e| e.staging.clone());
    let Some(staging) = staging else {
        if let Some(e) = inner.torrents.lock().expect("torrents").get_mut(&id) {
            e.committing = false;
        }
        return;
    };
    let uploads = inner.root.join("uploads");
    let mut jobs = tokio::task::JoinSet::new();
    for (index, engine, size, path) in files {
        let (inner, staging, uploads) = (inner.clone(), staging.clone(), uploads.clone());
        jobs.spawn(async move {
            let _permit = inner.commits.clone().acquire_owned().await;
            let stored = storage::commit_file(&inner.blobs, &uploads, &staging, engine, size).await;
            (index, size, path, stored)
        });
    }
    let mut ready = Vec::new();
    let mut failed = false;
    while let Some(done) = jobs.join_next().await {
        let Ok((index, size, path, stored)) = done else {
            failed = true;
            continue;
        };
        match stored {
            Ok(blob) => {
                let name = path.rsplit('/').next().unwrap_or_default().to_owned();
                ready.push(json!({
                    "fileIndex": index,
                    "relativePath": path,
                    "size": size as f64,
                    "blobId": blob,
                    "mediaType": crate::git::media_type_of(&name),
                }));
            }
            Err(_) => failed = true,
        }
    }
    ready.sort_by_key(|f| f["fileIndex"].as_u64());
    let mut stop = false;
    // Retry the files still missing from the committed index. After three
    // retries put the transfer into a visible, resumable error state.
    let storage_error = {
        let mut torrents = inner.torrents.lock().expect("torrents");
        let Some(e) = torrents.get_mut(&id) else {
            return;
        };
        if count(&e.row, "revision") != revision {
            e.committing = false;
            return;
        }
        let attempts = e.retry.map_or(0, |(n, _)| n);
        e.retry = failed.then(|| {
            (
                attempts.saturating_add(1),
                Instant::now() + Duration::from_secs(1 << attempts.min(3)),
            )
        });
        failed && attempts >= 3
    };
    if !ready.is_empty() || storage_error {
        match inner
            .db
            .call(
                "service_torrents_worker",
                json!([
                    "commitBatch",
                    json!({ "torrentId": id, "expectedRevision": revision, "files": ready,
                        "storageError":storage_error })
                    .to_string()
                ]),
            )
            .await
        {
            Ok(v) => {
                let mut torrents = inner.torrents.lock().expect("torrents");
                if let Some(e) = torrents.get_mut(&id) {
                    if count(&e.row, "revision") == revision {
                        e.row = v["torrent"].clone();
                    }
                    for c in v["committed"].as_array().into_iter().flatten() {
                        if let (Some(i), Some(entry)) =
                            (c["fileIndex"].as_u64(), c["fileEntryId"].as_str())
                        {
                            e.committed.insert(i as u32, entry.to_owned());
                        }
                    }
                    // Already committed earlier (a restart before the local record was saved).
                    for s in v["skipped"].as_array().into_iter().flatten() {
                        if let Some(i) = s.as_u64() {
                            e.committed.entry(i as u32).or_default();
                        }
                    }
                    stop = count(&e.row, "revision") == revision
                        && v.get("error").is_some_and(|e| !e.is_null());
                    let (owner, committed) = (e.owner().to_owned(), e.committed.clone());
                    drop(torrents);
                    inner.save_committed(&owner, &id, &committed);
                }
            }
            Err(e) => {
                if e.code == "notFound" {
                    inner.torrents.lock().expect("torrents").remove(&id);
                    return;
                }
                // Not committed: the next tick tries these again.
            }
        }
    }
    if let Some(e) = inner.torrents.lock().expect("torrents").get_mut(&id) {
        e.committing = false;
    }
    if stop {
        let _turn = inner.lifecycle.lock().await;
        reconcile(&inner, &id).await;
    }
}

async fn tick_loop(inner: Arc<Inner>, mut stop: watch::Receiver<bool>) {
    let mut workers = tokio::task::JoinSet::new();
    let mut interval = tokio::time::interval(Duration::from_secs(1));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = interval.tick() => tick(&inner, &mut workers).await,
            _ = workers.join_next(), if !workers.is_empty() => {},
            _ = stop.changed() => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefs_fill_defaults_and_cap_limits() {
        let p = Prefs::default();
        assert_eq!(p.folder, "downloads");
        assert!(p.create_subfolder && p.dht && p.auto_commit && !p.alt_speed);
        assert_eq!(
            (p.ratio_limit, p.alt_down_kib, p.alt_up_kib),
            (2.0, 2048, 512)
        );
        let config = TorrentsConfig {
            global_down_kib: 1000,
            ..Default::default()
        };
        assert_eq!(p.limits(&config), (1000, 0));
        let alt = Prefs {
            alt_speed: true,
            ..p.clone()
        };
        assert_eq!(alt.limits(&config), (1000, 512));
        assert_eq!(bps(0), None);
        assert_eq!(bps(10_000_000).unwrap().get(), u32::MAX);
        let saved: Map<String, Value> =
            serde_json::from_value(json!({ "torrentsFolder": "media", "torrentsDht": false }))
                .unwrap();
        let p = Prefs::from_saved(&saved);
        assert_eq!(p.folder, "media");
        assert!(!p.dht);
    }

    #[test]
    fn piece_map_buckets_selected_bytes() {
        let manifest = Manifest {
            dirs: vec![String::new()],
            files: vec![
                (0, "a".into(), 100),
                (0, "b".into(), 100),
                (0, "c".into(), 0),
            ],
        };
        let map = piece_map(&manifest, &[true, true, true], &[100, 0, 0]);
        assert_eq!(map.len(), PIECE_MAP_BUCKETS);
        assert_eq!(map[0], 4);
        assert_eq!(map[PIECE_MAP_BUCKETS - 1], 0);
        assert!(piece_map(&manifest, &[false, false, false], &[0, 0, 0]).is_empty());
        let half = piece_map(&manifest, &[false, true, false], &[0, 50, 0]);
        assert!(half.iter().all(|b| *b == 2));
    }

    #[test]
    fn ticks_report_the_contract_fields() {
        let row = json!({ "id": "t", "state": "downloading", "selectedBytes": 200.0, "downloadedBytes": 50.0,
            "fileCount": 2, "selectedCount": 2, "revision": 3 });
        let live = Live {
            down_bps: 10,
            eta: Some(5),
            peers: 2,
            ..Live::default()
        };
        let t = tick_json(&row, &live);
        assert_eq!(t["progress"], 0.25);
        assert_eq!(t["downBps"], 10);
        assert_eq!(t["etaSeconds"], 5);
        assert_eq!(t["revision"], 3);
        let paused = tick_json(&json!({ "id": "t", "state": "paused" }), &live);
        assert_eq!(paused["downBps"], 0);
        assert_eq!(paused["etaSeconds"], Value::Null);
        assert_eq!(
            redact_tracker("https://t.example:8443/a/PASSKEY/announce?k=1"),
            "https://t.example:8443"
        );
    }

    #[test]
    fn only_selected_files_that_fit_are_downloaded() {
        let loaded = Loaded {
            manifest: Arc::new(Manifest {
                dirs: vec![String::new()],
                files: vec![
                    (0, "a".into(), 1),
                    (0, "huge".into(), MAX_FILE_BYTES + 1),
                    (0, "c".into(), 1),
                ],
            }),
            engine_index: vec![0, 2, 3],
            trackers: Vec::new(),
        };
        assert_eq!(
            only_files(&json!({ "selectedSpec": "all" }), &loaded),
            vec![0, 3]
        );
        assert_eq!(
            only_files(&json!({ "selectedSpec": "2" }), &loaded),
            vec![3]
        );
        assert!(only_files(&json!({ "selectedSpec": "none" }), &loaded).is_empty());
    }

    fn loopback_session_options() -> SessionOptions {
        SessionOptions {
            dht: None,
            listen: Some(ListenerOptions {
                mode: ListenerMode::TcpOnly,
                listen_addr: SocketAddr::new(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST), 0),
                ipv4_only: true,
                ..Default::default()
            }),
            disable_local_service_discovery: true,
            ipv4_only: true,
            ..Default::default()
        }
    }

    /// The real engine against Dar's staging: a loopback seeder, a selective download into
    /// staging, a zero-copy commit, and a recheck that reads committed files without writing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn engine_downloads_into_staging_and_commits() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let tmp = std::env::temp_dir().join(format!("dar-torrent-e2e-{}", crate::root::uuid()));
        let content = tmp.join("seed").join("Linux");
        std::fs::create_dir_all(content.join("disc")).unwrap();
        let pattern = |n: usize, seed: u8| -> Vec<u8> {
            (0..n)
                .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed))
                .collect()
        };
        let files = [
            ("disc/a.iso", pattern(40_000, 1)),
            ("b.txt", pattern(5, 2)),
            ("disc/c.bin", pattern(70_001, 3)),
        ];
        for (name, data) in &files {
            std::fs::write(content.join(name), data).unwrap();
        }
        let seeder = Session::new_with_opts(tmp.join("seed"), loopback_session_options())
            .await
            .unwrap();
        let (created, _) = seeder
            .create_and_serve_torrent(
                &content,
                librqbit::CreateTorrentOptions {
                    name: Some("Linux"),
                    trackers: Vec::new(),
                    piece_length: Some(16_384),
                },
            )
            .await
            .unwrap();
        let bytes = created.as_bytes().unwrap().to_vec();
        let seed_addr = seeder.listen_addr().unwrap();

        // Dar's side: parse strictly, select two files, stage and commit.
        let meta = bencode::parse_metainfo(&bytes).unwrap();
        let manifest = Manifest::build(&meta.files);
        let path_of = |i: usize| manifest.relative_path(i).unwrap();
        let wanted: Vec<usize> = (0..manifest.files.len())
            .filter(|i| path_of(*i) != "b.txt")
            .collect();
        assert_eq!(wanted.len(), 2);
        let root = crate::root::open_root(&tmp.join("root")).unwrap();
        let blobs = Blobs::open(&root).unwrap();
        let staging = Staging::open(root.join("torrents/u/t/data")).unwrap();
        let downloader =
            Session::new_with_opts(root.join("torrents/u"), loopback_session_options())
                .await
                .unwrap();
        let add = |staging: Arc<Staging>| AddTorrentOptions {
            only_files: Some(wanted.iter().map(|i| meta.engine_index[*i]).collect()),
            overwrite: true,
            output_folder: Some(
                root.join("torrents/u/t/data")
                    .to_string_lossy()
                    .into_owned(),
            ),
            storage_factory: Some(DarStagingFactory { staging }.boxed()),
            initial_peers: Some(vec![seed_addr]),
            ..Default::default()
        };
        let bare = bencode::bare_torrent(&bytes, &meta.info_span);
        let handle = downloader
            .add_torrent(
                AddTorrent::from_bytes(bare.clone()),
                Some(add(staging.clone())),
            )
            .await
            .unwrap()
            .into_handle()
            .unwrap();
        tokio::time::timeout(Duration::from_secs(60), handle.wait_until_completed())
            .await
            .expect("download finished in time")
            .unwrap();
        let stats = handle.stats();
        let mut digests = Vec::new();
        for i in &wanted {
            let expected = &files.iter().find(|f| f.0 == path_of(*i)).unwrap().1;
            let engine = meta.engine_index[*i];
            assert_eq!(stats.file_progress[engine], expected.len() as u64);
            assert_eq!(&std::fs::read(staging.path(engine)).unwrap(), expected);
            let digest = storage::commit_file(
                &blobs,
                &root.join("uploads"),
                &staging,
                engine,
                expected.len() as u64,
            )
            .await
            .unwrap();
            assert_eq!(
                &std::fs::read(blobs.path(&digest).unwrap()).unwrap(),
                expected
            );
            digests.push((digest, expected.clone()));
        }
        // Staging is named by engine index only (a small unselected file may still be staged
        // where it shares a boundary piece with selected ones).
        let staged: Vec<String> = std::fs::read_dir(root.join("torrents/u/t/data"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            staged
                .iter()
                .all(|n| n.len() == 5 && n.bytes().all(|b| b.is_ascii_digit()))
        );
        assert!(staged.len() <= 3);

        // Recheck: out of the engine and back in; committed files verify without a write.
        downloader
            .delete(TorrentIdOrHash::Id(handle.id()), false)
            .await
            .unwrap();
        let again = downloader
            .add_torrent(AddTorrent::from_bytes(bare), Some(add(staging.clone())))
            .await
            .unwrap()
            .into_handle()
            .unwrap();
        tokio::time::timeout(Duration::from_secs(60), again.wait_until_completed())
            .await
            .expect("recheck finished in time")
            .unwrap();
        for i in &wanted {
            assert!(staging.is_committed(meta.engine_index[*i]));
        }
        for (digest, expected) in &digests {
            assert_eq!(
                &std::fs::read(blobs.path(digest).unwrap()).unwrap(),
                expected
            );
        }
        downloader.stop().await;
        seeder.stop().await;
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
