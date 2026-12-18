//! Torrents end to end: `.torrent` previews, selective downloads from a loopback seeder into
//! Files, live selection changes, name collisions, account isolation, the tracker address
//! policy, the Locked folder, removal with and without the files, the administrator's app
//! switch, and backup/restore.
//!
//! The swarm is the suite's own: a minimal HTTP tracker and a BitTorrent v1 seeder on
//! 127.0.0.1 (SHA-1 and bencoding included), so the real engine downloads real pieces without
//! reaching any outside network. Instances that download allow loopback trackers
//! (`DAR_TORRENTS_ALLOW_PRIVATE_TRACKERS=1`); the fixture keeps the default and refuses them.

use super::photos_books_apps_support::create_user;
use dar_acceptance::prelude::*;
use dar_acceptance::session::Upload;
use dar_acceptance::stack::free_port;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

pub const SUITE: Suite = Suite {
    name: "torrents",
    cases: &[
        case!(parse_preview_and_tracker_policy, 60),
        case!(selective_download_live_selection_and_collisions, 180),
        case!(publication_recovers_after_storage_failure, 150),
        case!(isolation_removal_and_app_switch, 180),
        case!(backup_and_restore_keep_torrents_paused, 180),
    ],
};

const MAX_FILE_BYTES: f64 = 128.0 * 1024.0 * 1024.0 * 1024.0;
const PIECE_LENGTH: usize = 16_384;
const SETTLE: Duration = Duration::from_secs(90);

// ---------- SHA-1 (RFC 3174): info hashes and piece hashes ----------

fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [
        0x6745_2301,
        0xEFCD_AB89,
        0x98BA_DCFE,
        0x1032_5476,
        0xC3D2_E1F0,
    ];
    let mut message = data.to_vec();
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&((data.len() as u64).wrapping_mul(8)).to_be_bytes());
    for block in message.chunks(64) {
        let mut w = [0u32; 80];
        for (i, word) in block.chunks(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, word) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5A82_7999),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6),
            };
            let next = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = next;
        }
        for (slot, value) in h.iter_mut().zip([a, b, c, d, e]) {
            *slot = slot.wrapping_add(value);
        }
    }
    let mut out = [0u8; 20];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

// ---------- .torrent files ----------

fn bytes_field(out: &mut Vec<u8>, value: &[u8]) {
    out.extend_from_slice(format!("{}:", value.len()).as_bytes());
    out.extend_from_slice(value);
}

fn int_field(out: &mut Vec<u8>, value: usize) {
    out.extend_from_slice(format!("i{value}e").as_bytes());
}

/// Deterministic, non-repeating bytes.
fn pattern(n: usize, seed: u8) -> Vec<u8> {
    (0..n)
        .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed) ^ ((i >> 8) as u8))
        .collect()
}

/// A multi-file BitTorrent v1 torrent and the data it describes.
struct Built {
    bytes: Vec<u8>,
    info_hash: [u8; 20],
    data: Arc<Vec<u8>>,
    files: Vec<(String, Vec<u8>)>,
}

impl Built {
    fn new(
        name: &str,
        files: Vec<(String, Vec<u8>)>,
        tracker: Option<&str>,
        private: bool,
    ) -> Built {
        let data: Vec<u8> = files.iter().flat_map(|(_, d)| d.iter().copied()).collect();
        let pieces: Vec<u8> = data.chunks(PIECE_LENGTH).flat_map(sha1).collect();
        // Keys in byte order: files, name, piece length, pieces, private.
        let mut info = b"d5:filesl".to_vec();
        for (path, contents) in &files {
            info.extend_from_slice(b"d6:length");
            int_field(&mut info, contents.len());
            info.extend_from_slice(b"4:pathl");
            for part in path.split('/') {
                bytes_field(&mut info, part.as_bytes());
            }
            info.extend_from_slice(b"ee");
        }
        info.extend_from_slice(b"e4:name");
        bytes_field(&mut info, name.as_bytes());
        info.extend_from_slice(b"12:piece length");
        int_field(&mut info, PIECE_LENGTH);
        info.extend_from_slice(b"6:pieces");
        bytes_field(&mut info, &pieces);
        if private {
            info.extend_from_slice(b"7:privatei1e");
        }
        info.push(b'e');
        let mut bytes = b"d".to_vec();
        if let Some(tracker) = tracker {
            bytes.extend_from_slice(b"8:announce");
            bytes_field(&mut bytes, tracker.as_bytes());
        }
        bytes.extend_from_slice(b"4:info");
        bytes.extend_from_slice(&info);
        bytes.push(b'e');
        Built {
            bytes,
            info_hash: sha1(&info),
            data: Arc::new(data),
            files,
        }
    }

    fn file(&self, index: usize) -> &[u8] {
        &self.files[index].1
    }
}

/// "Show": five files in nested folders whose pieces straddle file boundaries.
fn show_torrent(tracker: &str) -> Built {
    Built::new(
        "Show",
        vec![
            ("README.txt".into(), pattern(1_200, 1)),
            ("season-1/ep1.mkv".into(), pattern(40_000, 2)),
            ("season-1/ep2.mkv".into(), pattern(30_001, 3)),
            ("season-2/extras/ep3.mkv".into(), pattern(25_000, 4)),
            ("season-2/notes.txt".into(), pattern(777, 5)),
        ],
        Some(tracker),
        false,
    )
}

/// "Clips": a private torrent whose first file collides with one already in the folder.
fn clips_torrent(tracker: &str) -> Built {
    Built::new(
        "Clips",
        vec![
            ("clip.bin".into(), pattern(20_000, 6)),
            ("more/clip.bin".into(), pattern(9_999, 7)),
        ],
        Some(tracker),
        true,
    )
}

// ---------- The swarm: an HTTP tracker and a seeder on loopback ----------

type Seeds = Arc<Mutex<HashMap<[u8; 20], Arc<Vec<u8>>>>>;

struct Swarm {
    announce: String,
    seeds: Seeds,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Swarm {
    async fn start() -> Result<Swarm> {
        let seeds: Seeds = Arc::default();
        let peer = TcpListener::bind("127.0.0.1:0").await?;
        let peer_port = peer.local_addr()?.port();
        let serving = seeds.clone();
        let seeder = tokio::spawn(async move {
            let mut peers = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    accepted = peer.accept() => {
                        let Ok((socket, _)) = accepted else { return };
                        let seeds = serving.clone();
                        peers.spawn(async move {
                            let _ = seed_peer(socket, seeds).await;
                        });
                    }
                    Some(_) = peers.join_next(), if !peers.is_empty() => {}
                }
            }
        });
        let tracker = TcpListener::bind("127.0.0.1:0").await?;
        let announce = format!("http://{}/announce", tracker.local_addr()?);
        let mut body = b"d8:completei1e10:incompletei0e8:intervali5e5:peers6:".to_vec();
        body.extend_from_slice(&[127, 0, 0, 1]);
        body.extend_from_slice(&peer_port.to_be_bytes());
        body.push(b'e');
        let app = axum::Router::new().fallback(move || {
            let body = body.clone();
            async move { body }
        });
        let tracking = tokio::spawn(async move {
            let _ = axum::serve(tracker, app).await;
        });
        Ok(Swarm {
            announce,
            seeds,
            tasks: vec![seeder, tracking],
        })
    }

    fn seed(&self, torrent: &Built) {
        self.seeds
            .lock()
            .unwrap()
            .insert(torrent.info_hash, torrent.data.clone());
    }
}

impl Drop for Swarm {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

async fn send_message(socket: &mut TcpStream, id: u8, payload: &[u8]) -> std::io::Result<()> {
    let mut frame = Vec::with_capacity(5 + payload.len());
    frame.extend_from_slice(&(payload.len() as u32 + 1).to_be_bytes());
    frame.push(id);
    frame.extend_from_slice(payload);
    socket.write_all(&frame).await
}

/// One peer connection: handshake, every piece offered, then blocks as they are requested.
async fn seed_peer(mut socket: TcpStream, seeds: Seeds) -> std::io::Result<()> {
    let mut handshake = [0u8; 68];
    socket.read_exact(&mut handshake).await?;
    if handshake[0] != 19 || &handshake[1..20] != b"BitTorrent protocol" {
        return Ok(());
    }
    let mut info_hash = [0u8; 20];
    info_hash.copy_from_slice(&handshake[28..48]);
    let Some(data) = seeds.lock().unwrap().get(&info_hash).cloned() else {
        return Ok(());
    };
    let mut reply = vec![19u8];
    reply.extend_from_slice(b"BitTorrent protocol");
    reply.extend_from_slice(&[0u8; 8]);
    reply.extend_from_slice(&info_hash);
    reply.extend_from_slice(b"-DT0001-acceptance00");
    socket.write_all(&reply).await?;
    let pieces = data.len().div_ceil(PIECE_LENGTH);
    let mut bitfield = vec![0u8; pieces.div_ceil(8)];
    for i in 0..pieces {
        bitfield[i / 8] |= 0x80 >> (i % 8);
    }
    send_message(&mut socket, 5, &bitfield).await?;
    send_message(&mut socket, 1, &[]).await?;
    loop {
        let mut length = [0u8; 4];
        socket.read_exact(&mut length).await?;
        let length = u32::from_be_bytes(length) as usize;
        if length == 0 {
            continue;
        }
        if length > 1 << 20 {
            return Ok(());
        }
        let mut message = vec![0u8; length];
        socket.read_exact(&mut message).await?;
        let word = |at: usize| {
            u32::from_be_bytes([
                message[at],
                message[at + 1],
                message[at + 2],
                message[at + 3],
            ]) as usize
        };
        match message[0] {
            // Interested: unchoked already; say so again.
            2 => send_message(&mut socket, 1, &[]).await?,
            6 if length == 13 => {
                let (index, begin, size) = (word(1), word(5), word(9));
                let start = index * PIECE_LENGTH + begin;
                let piece_end = ((index + 1) * PIECE_LENGTH).min(data.len());
                if size == 0 || size > 1 << 17 || start + size > piece_end {
                    return Ok(());
                }
                let mut payload = Vec::with_capacity(8 + size);
                payload.extend_from_slice(&(index as u32).to_be_bytes());
                payload.extend_from_slice(&(begin as u32).to_be_bytes());
                payload.extend_from_slice(&data[start..start + size]);
                send_message(&mut socket, 7, &payload).await?;
            }
            _ => {}
        }
    }
}

// ---------- Instances that may use the loopback tracker ----------

struct Lab {
    instance: Instance,
    admin: Session,
    swarm: Swarm,
}

impl Lab {
    async fn start(t: &Ctx, prefix: &str) -> Result<Lab> {
        let root = t.temp(prefix)?;
        let config = InstanceConfig {
            env: vec![("DAR_TORRENTS_ALLOW_PRIVATE_TRACKERS".into(), "1".into())],
            ..InstanceConfig::default()
        };
        let instance = Instance::isolated(&root, prefix, config, false).await?;
        session::setup_admin(&instance.base).await?;
        let admin = login(&instance.base).await?;
        let swarm = Swarm::start().await?;
        Ok(Lab {
            instance,
            admin,
            swarm,
        })
    }

    fn database(&self) -> Result<Database> {
        self.instance.database()
    }
}

// ---------- API helpers ----------

/// `POST /api/v1/torrents` (or `/parse`) with a `.torrent` upload and its options.
async fn upload_torrent(
    session: &Session,
    path: &str,
    torrent: &[u8],
    options: Option<Value>,
) -> Result<Reply> {
    let boundary = format!("dar-acceptance-{}", dar_acceptance::random_hex(12));
    let mut body = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"proof.torrent\"\r\nContent-Type: application/x-bittorrent\r\n\r\n"
    )
    .into_bytes();
    body.extend_from_slice(torrent);
    if let Some(options) = options {
        body.extend_from_slice(
            format!("\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"options\"\r\n\r\n{options}").as_bytes(),
        );
    }
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    Reply::from(
        session
            .request("POST", path)
            .header(
                "content-type",
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(body)
            .send()
            .await?,
    )
    .await
}

/// Adds a torrent and returns its row.
async fn add(session: &Session, torrent: &Built, options: Value) -> Result<Value> {
    let reply = upload_torrent(session, "/api/v1/torrents", &torrent.bytes, Some(options))
        .await?
        .expect(200)?;
    Ok(reply.json()?["torrent"].clone())
}

/// A request with `If-Match: "torrents:<revision>"`.
async fn send_at(
    session: &Session,
    method: &str,
    path: &str,
    revision: u64,
    body: Option<&Value>,
) -> Result<Reply> {
    let mut request = session
        .request(method, path)
        .header("if-match", format!("\"torrents:{revision}\""));
    if let Some(body) = body {
        request = request.json(body);
    }
    Reply::from(request.send().await?).await
}

async fn torrent(session: &Session, id: &str) -> Result<Value> {
    Ok(session.get_json(&format!("/api/v1/torrents/{id}")).await?["torrent"].clone())
}

fn revision(row: &Value) -> Result<u64> {
    row["revision"].as_u64().context("torrent revision")
}

/// Waits until `committed` files are in Files and the torrent seeds.
async fn settled(session: &Session, id: &str, committed: u64) -> Result<Value> {
    let row = eventually(SETTLE, "the torrent's files committing into Files", || {
        let (session, id) = (session.clone(), id.to_owned());
        async move {
            let row = torrent(&session, &id).await?;
            let done =
                row["committedCount"].as_u64() == Some(committed) && row["state"] == "seeding";
            Ok((done || row["state"] == "error").then_some(row))
        }
    })
    .await?;
    ensure!(row["state"] == "seeding", "the torrent failed: {row}");
    Ok(row)
}

async fn publication_recovers_after_storage_failure(t: &Ctx) -> Result<()> {
    let lab = Lab::start(t, "stage-retry").await?;
    let session = &lab.admin;
    let live = session.connect().await?;
    let dest = create_folder(&live, "", "Downloads").await?;
    let show = show_torrent(&lab.swarm.announce);
    lab.swarm.seed(&show);
    let added = add(
        session,
        &show,
        json!({
            "destinationFolderId":dest, "createSubfolder":false, "selectedSpec":"1",
            "paused":true, "ratioLimit":0, "seedMinutesLimit":0
        }),
    )
    .await?;
    let id = added["id"].as_str().context("torrent id")?;
    let resume = format!("/api/v1/torrents/{id}/resume");
    // A non-directory blocks snapshots even when the test suite runs as root.
    let uploads = lab.instance.root().join("uploads");
    let saved = uploads.with_file_name("uploads-held");
    std::fs::rename(&uploads, &saved)?;
    std::fs::write(&uploads, b"unavailable")?;
    let started = send_at(session, "POST", &resume, revision(&added)?, None)
        .await?
        .expect(200)?
        .json()?;
    // Change the selection immediately, before the first file can publish.
    let selection = format!("/api/v1/torrents/{id}/files");
    send_at(
        session,
        "PATCH",
        &selection,
        revision(&started["torrent"])?,
        Some(&json!({"selectedSpec":"0"})),
    )
    .await?
    .expect(200)?;
    let failed = eventually(SETTLE, "resumable publication failure", || async {
        let row = torrent(session, id).await?;
        Ok((row["state"] == "error").then_some(row))
    })
    .await?;
    assert_eq!(failed["error"], "storageUnavailable", "{failed}");
    assert_eq!(failed["committedCount"], 0);
    assert_eq!(failed["selectedSpec"], "0");
    std::fs::remove_file(&uploads)?;
    std::fs::rename(&saved, &uploads)?;
    send_at(session, "POST", &resume, revision(&failed)?, None)
        .await?
        .expect(200)?;
    settled(session, id, 1).await?;
    let files = tree(&lab.database()?, &dest).await?;
    assert_eq!(files_of(&files), ["README.txt"]);
    assert_content(
        session,
        &entry(&files, "README.txt")?.id,
        show.file(0),
        "README.txt",
    )
    .await?;
    lab.instance.close().await;
    Ok(())
}

async fn create_folder(live: &Live, parent: &str, name: &str) -> Result<String> {
    let id = uuid();
    reducer(|done| {
        live.reducers
            .create_folder_then(id.clone(), parent.to_owned(), name.to_owned(), done)
    })
    .await?;
    Ok(id)
}

async fn content(session: &Session, entry: &str) -> Result<Reply> {
    session.get(&format!("/api/v1/files/{entry}/content")).await
}

/// Fails unless the Files entry holds exactly `expected` (bytes and SHA-256).
async fn assert_content(session: &Session, entry: &str, expected: &[u8], what: &str) -> Result<()> {
    let reply = content(session, entry).await?;
    ensure!(
        reply.status == 200,
        "{what}: HTTP {} {}",
        reply.status,
        reply.text()
    );
    ensure!(
        reply.body.len() == expected.len(),
        "{what}: {} bytes, expected {}",
        reply.body.len(),
        expected.len()
    );
    ensure!(
        dar_acceptance::sha256_hex(&reply.body) == dar_acceptance::sha256_hex(expected),
        "{what}: the bytes differ"
    );
    Ok(())
}

#[derive(Debug, Clone)]
struct Entry {
    id: String,
    kind: String,
    trashed: bool,
    revision: u32,
}

/// Every entry under a Files folder by its path from there ("Show/season-1/ep1.mkv"), trashed
/// ones included, read as the database owner.
async fn tree(db: &Database, root: &str) -> Result<BTreeMap<String, Entry>> {
    let mut out = BTreeMap::new();
    let mut pending = vec![(root.to_owned(), String::new())];
    while let Some((parent, prefix)) = pending.pop() {
        let found = db
            .sql(&format!(
                "SELECT id, name, kind, trashed, revision FROM file_entries WHERE parent_id = '{parent}'"
            ))
            .await?;
        for row in found[0]["rows"].as_array().context("SQL rows")? {
            let entry = Entry {
                id: row[0].as_str().context("entry id")?.to_owned(),
                kind: row[2].as_str().context("entry kind")?.to_owned(),
                trashed: row[3].as_bool().context("entry trashed")?,
                revision: row[4].as_u64().context("entry revision")? as u32,
            };
            let path = format!("{prefix}{}", row[1].as_str().context("entry name")?);
            if entry.kind == "folder" {
                pending.push((entry.id.clone(), format!("{path}/")));
            }
            out.insert(path, entry);
        }
    }
    Ok(out)
}

fn files_of(tree: &BTreeMap<String, Entry>) -> Vec<&str> {
    tree.iter()
        .filter(|(_, e)| e.kind == "file" && !e.trashed)
        .map(|(p, _)| p.as_str())
        .collect()
}

fn entry<'a>(tree: &'a BTreeMap<String, Entry>, path: &str) -> Result<&'a Entry> {
    tree.get(path).context(format!(
        "{path} in Files ({:?})",
        tree.keys().collect::<Vec<_>>()
    ))
}

async fn quota_used(session: &Session) -> Result<f64> {
    session.get_json("/api/v1/torrents").await?["quota"]["used"]
        .as_f64()
        .context("quota.used")
}

async fn set_app(admin: &Session, app: &str, enabled: bool) -> Result<()> {
    let revision = admin.get_json("/api/v1/appSettings").await?["revision"]
        .as_u64()
        .context("appSettings revision")?;
    Reply::from(
        admin
            .request("PUT", "/api/v1/admin/installedApps")
            .header("if-match", format!("\"apps:{revision}\""))
            .json(&json!({ "id": app, "enabled": enabled, "revision": revision }))
            .send()
            .await?,
    )
    .await?
    .expect(200)?;
    Ok(())
}

// ---------- Cases ----------

/// A 260-file, 16-folder torrent previews without being added; the fixture (loopback trackers
/// not allowed) refuses a private torrent and a magnet that could only reach loopback.
pub async fn parse_preview_and_tracker_policy(t: &Ctx) -> Result<()> {
    ensure!(hex(&sha1(b"abc")) == "a9993e364706816aba3e25717850c26c9cd0d89d");
    ensure!(hex(&sha1(&[b'a'; 1000])) == "291e9a6c66994949b57ba5e650361e98fc36b1ba");
    let base = t.fixture().await?.base.clone();
    let session = login(&base).await?;

    let mut files = Vec::new();
    for i in 0..4 {
        files.push((format!("readme-{i}.txt"), pattern(100 + i, i as u8)));
    }
    for folder in 0..16 {
        let dir = if folder % 2 == 0 {
            format!("part-{folder:02}")
        } else {
            format!("part-{:02}/disc-{folder:02}", folder - 1)
        };
        for n in 0..16 {
            files.push((
                format!("{dir}/track-{n:02}.bin"),
                pattern((folder * 16 + n) * 7 % 500 + 1, n as u8),
            ));
        }
    }
    let total: usize = files.iter().map(|f| f.1.len()).sum();
    let big = Built::new("Big library", files, None, false);
    let preview = upload_torrent(&session, "/api/v1/torrents/parse", &big.bytes, None)
        .await?
        .expect(200)?
        .json()?;
    ensure!(
        preview["fileCount"] == 260,
        "fileCount: {}",
        preview["fileCount"]
    );
    ensure!(preview["name"] == "Big library");
    ensure!(
        preview["infoHash"] == hex(&big.info_hash),
        "infoHash: {}",
        preview["infoHash"]
    );
    ensure!(preview["private"] == false);
    ensure!(preview["totalBytes"].as_f64() == Some(total as f64));
    ensure!(
        preview["maxFileBytes"].as_f64() == Some(MAX_FILE_BYTES),
        "maxFileBytes: {}",
        preview["maxFileBytes"]
    );
    let dirs: Vec<&str> = preview["dirs"]
        .as_array()
        .context("dirs")?
        .iter()
        .map(|d| d.as_str().unwrap_or("?"))
        .collect();
    ensure!(dirs.len() == 17 && dirs[0].is_empty(), "dirs: {dirs:?}");
    let mut unique = dirs.clone();
    unique.sort();
    unique.dedup();
    ensure!(unique.len() == dirs.len(), "dirs repeat: {dirs:?}");
    ensure!(
        dirs.contains(&"part-00") && dirs.contains(&"part-14/disc-15"),
        "dirs: {dirs:?}"
    );
    let columns = preview["files"].as_array().context("files")?;
    ensure!(columns.len() == 260);
    for (i, (path, data)) in big.files.iter().enumerate() {
        let row = columns[i].as_array().context("file row")?;
        ensure!(row.len() == 3, "a file row is [dir, name, size]: {:?}", row);
        let dir = dirs[row[0].as_u64().context("dir index")? as usize];
        let shown = if dir.is_empty() {
            row[1].as_str().unwrap_or_default().to_owned()
        } else {
            format!("{dir}/{}", row[1].as_str().unwrap_or_default())
        };
        ensure!(&shown == path, "file {i}: {shown} != {path}");
        ensure!(row[2].as_u64() == Some(data.len() as u64), "file {i} size");
    }
    let quota = &preview["quota"];
    ensure!(
        quota["used"].is_number() && quota["reserved"].is_number() && quota["quota"].is_number(),
        "quota: {quota}"
    );
    let listed = session.get_json("/api/v1/torrents").await?;
    ensure!(
        listed["items"] == json!([]),
        "a preview adds nothing: {listed}"
    );

    // Loopback trackers are not allowed here (the default).
    let private = Built::new(
        "Private",
        vec![("a.bin".into(), pattern(5_000, 9))],
        Some("http://127.0.0.1:9/announce"),
        true,
    );
    let refused = upload_torrent(
        &session,
        "/api/v1/torrents",
        &private.bytes,
        Some(json!({})),
    )
    .await?;
    ensure!(
        refused.status == 400 && refused.text().contains("addressNotAllowed"),
        "private torrent with a loopback tracker: {} {}",
        refused.status,
        refused.text()
    );
    let magnet = format!(
        "magnet:?xt=urn:btih:{}&dn=Loopback&tr=http%3A%2F%2F127.0.0.1%3A9%2Fannounce",
        hex(&private.info_hash)
    );
    let refused = session
        .post("/api/v1/torrents", &json!({ "magnet": magnet }))
        .await?;
    ensure!(
        refused.status == 400 && refused.text().contains("addressNotAllowed"),
        "magnet with only a loopback tracker: {} {}",
        refused.status,
        refused.text()
    );
    ensure!(session.get_json("/api/v1/torrents").await?["items"] == json!([]));
    Ok(())
}

/// Only the chosen files of a torrent reach Files, in their folders and byte for byte; a
/// selection change needs the current revision and commits the newly chosen files; a name
/// already taken in the folder gets " (2)" and the existing file stays.
pub async fn selective_download_live_selection_and_collisions(t: &Ctx) -> Result<()> {
    let lab = Lab::start(t, "torrents-select").await?;
    let session = &lab.admin;
    let db = lab.database()?;
    let live = session.connect().await?;
    let destination = create_folder(&live, "", "Torrent downloads").await?;
    let show = show_torrent(&lab.swarm.announce);
    lab.swarm.seed(&show);
    let used_before = quota_used(session).await?;
    let key =
        super::agent_git_support::create_app_password(session, "Transfer observer", "read").await?;
    let client = session::client();
    let observe = |op: &str, body: &Value| {
        client
            .post(lab.instance.url(&format!("/api/v1/files/desktop/{op}")))
            .basic_auth("admin", Some(&key))
            .json(body)
            .send()
    };
    let mut identity: Value = observe("profile", &json!({}))
        .await?
        .error_for_status()?
        .json()
        .await?;
    let initial: Value = observe("manifest", &identity)
        .await?
        .error_for_status()?
        .json()
        .await?;
    identity["cursor"] = initial["cursor"].clone();

    let added = add(
        session,
        &show,
        json!({ "destinationFolderId": destination, "createSubfolder": true, "selectedSpec": "1,3",
            "ratioLimit": 0, "seedMinutesLimit": 0 }),
    )
    .await?;
    let id = added["id"].as_str().context("torrent id")?.to_owned();
    ensure!(
        added["destinationFolderId"] == destination.as_str(),
        "{added}"
    );
    ensure!(
        added["selectedCount"] == 2 && added["fileCount"] == 5,
        "{added}"
    );
    let row = settled(session, &id, 2).await?;
    ensure!(
        row["selectedBytes"].as_f64() == Some((40_000 + 25_000) as f64),
        "{row}"
    );

    let files = tree(&db, &destination).await?;
    ensure!(
        files_of(&files) == ["Show/season-1/ep1.mkv", "Show/season-2/extras/ep3.mkv"],
        "only the selected files are in Files: {:?}",
        files.keys().collect::<Vec<_>>()
    );
    for folder in [
        "Show",
        "Show/season-1",
        "Show/season-2",
        "Show/season-2/extras",
    ] {
        ensure!(
            entry(&files, folder)?.kind == "folder",
            "{folder} is a folder"
        );
    }
    let ep1 = entry(&files, "Show/season-1/ep1.mkv")?.id.clone();
    let ep3 = entry(&files, "Show/season-2/extras/ep3.mkv")?.id.clone();
    assert_content(session, &ep1, show.file(1), "ep1.mkv").await?;
    assert_content(session, &ep3, show.file(3), "ep3.mkv").await?;
    let changes: Value = observe("changes", &identity)
        .await?
        .error_for_status()?
        .json()
        .await?;
    let published: Vec<_> = changes["items"]
        .as_array()
        .context("change feed")?
        .iter()
        .map(|change| &change["entry"])
        .filter(|entry| entry["kind"] == "file")
        .collect();
    assert_eq!(published.len(), 2);
    for (index, id) in [(1, &ep1), (3, &ep3)] {
        let entry = published
            .iter()
            .find(|entry| entry["id"] == *id)
            .context("published file")?;
        assert_eq!(entry["revision"], 1);
        assert_eq!(
            entry["blobId"],
            dar_acceptance::sha256_hex(show.file(index))
        );
    }
    let used = quota_used(session).await?;
    ensure!(
        used >= used_before + 65_000.0,
        "quota used {used_before} -> {used}"
    );

    let listing = session
        .get_json(&format!("/api/v1/torrents/{id}/files"))
        .await?;
    let entries: Vec<Value> = listing["files"]
        .as_array()
        .context("files")?
        .iter()
        .map(|f| f[4].clone())
        .collect();
    ensure!(
        entries
            == vec![
                Value::Null,
                json!(ep1),
                Value::Null,
                json!(ep3),
                Value::Null
            ],
        "committed entries: {entries:?}"
    );

    // Live selection: the revision is required and must be current.
    let at = revision(&row)?;
    let files_path = format!("/api/v1/torrents/{id}/files");
    let all_but_ep2 = json!({ "selectedSpec": "0,1,3,4" });
    let missing = session.patch(&files_path, &all_but_ep2).await?;
    ensure!(
        missing.status == 428,
        "without If-Match: {} {}",
        missing.status,
        missing.text()
    );
    let stale = send_at(session, "PATCH", &files_path, at - 1, Some(&all_but_ep2)).await?;
    ensure!(
        stale.status == 409,
        "stale revision: {} {}",
        stale.status,
        stale.text()
    );
    let changed = send_at(session, "PATCH", &files_path, at, Some(&all_but_ep2))
        .await?
        .expect(200)?
        .json()?["torrent"]
        .clone();
    ensure!(
        changed["selectedCount"] == 4 && changed["selectedSpec"] == "0-1,3-4",
        "{changed}"
    );
    ensure!(revision(&changed)? == at + 1);
    settled(session, &id, 4).await?;
    let files = tree(&db, &destination).await?;
    ensure!(
        files_of(&files)
            == [
                "Show/README.txt",
                "Show/season-1/ep1.mkv",
                "Show/season-2/extras/ep3.mkv",
                "Show/season-2/notes.txt"
            ],
        "the new selection joins the same folders: {:?}",
        files.keys().collect::<Vec<_>>()
    );
    ensure!(
        entry(&files, "Show/season-1/ep1.mkv")?.id == ep1,
        "committed files stay as they are"
    );
    assert_content(
        session,
        &entry(&files, "Show/README.txt")?.id,
        show.file(0),
        "README.txt",
    )
    .await?;
    assert_content(
        session,
        &entry(&files, "Show/season-2/notes.txt")?.id,
        show.file(4),
        "notes.txt",
    )
    .await?;

    // A name already taken in the destination: the torrent's file becomes "clip (2).bin".
    let collisions = create_folder(&live, "", "Collisions").await?;
    let original = upload_with(
        session,
        "clip.bin",
        "kept as it was",
        Upload {
            parent_id: &collisions,
            ..Upload::default()
        },
    )
    .await?;
    let clips = clips_torrent(&lab.swarm.announce);
    lab.swarm.seed(&clips);
    let added = add(
        session,
        &clips,
        json!({ "destinationFolderId": collisions, "createSubfolder": false, "ratioLimit": 0 }),
    )
    .await?;
    ensure!(
        added["private"] == true,
        "the private flag is kept: {added}"
    );
    let clips_id = added["id"].as_str().context("torrent id")?.to_owned();
    settled(session, &clips_id, 2).await?;
    ensure!(torrent(session, &clips_id).await?["private"] == true);
    let files = tree(&db, &collisions).await?;
    ensure!(
        files_of(&files) == ["clip (2).bin", "clip.bin", "more/clip.bin"],
        "{:?}",
        files.keys().collect::<Vec<_>>()
    );
    ensure!(
        entry(&files, "clip.bin")?.id == original.file_id,
        "the existing file keeps its name"
    );
    assert_content(
        session,
        &original.file_id,
        b"kept as it was",
        "the existing clip.bin",
    )
    .await?;
    assert_content(
        session,
        &entry(&files, "clip (2).bin")?.id,
        clips.file(0),
        "clip (2).bin",
    )
    .await?;
    assert_content(
        session,
        &entry(&files, "more/clip.bin")?.id,
        clips.file(1),
        "more/clip.bin",
    )
    .await?;

    drop(live);
    lab.instance.close().await;
    Ok(())
}

/// Another account cannot see or change a torrent; the Locked folder and other people's
/// folders are no destination; switching the app off pauses every transfer and hides the API;
/// removing keeps the files or moves them to the trash, from where they come back.
pub async fn isolation_removal_and_app_switch(t: &Ctx) -> Result<()> {
    let lab = Lab::start(t, "torrents-isolation").await?;
    let admin = &lab.admin;
    let db = lab.database()?;
    let live = admin.connect().await?;
    let destination = create_folder(&live, "", "Shared nothing").await?;
    let show = show_torrent(&lab.swarm.announce);
    let clips = clips_torrent(&lab.swarm.announce);
    lab.swarm.seed(&show);
    lab.swarm.seed(&clips);
    let show_id = add(
        admin,
        &show,
        json!({ "destinationFolderId": destination, "ratioLimit": 0 }),
    )
    .await?["id"]
        .as_str()
        .context("torrent id")?
        .to_owned();
    let clips_id = add(
        admin,
        &clips,
        json!({ "destinationFolderId": destination, "createSubfolder": false, "ratioLimit": 0 }),
    )
    .await?["id"]
        .as_str()
        .context("torrent id")?
        .to_owned();
    settled(admin, &show_id, 5).await?;
    settled(admin, &clips_id, 2).await?;

    // Another account.
    create_user(admin, "bob", "Bob", PASSWORD).await?;
    let bob = login_as(&lab.instance.base, "bob", PASSWORD).await?;
    ensure!(bob.get_json("/api/v1/torrents").await?["items"] == json!([]));
    let one = format!("/api/v1/torrents/{show_id}");
    ensure!(bob.get(&one).await?.status == 404);
    ensure!(bob.get(&format!("{one}/files")).await?.status == 404);
    for (method, path, body) in [
        ("PATCH", one.clone(), Some(json!({ "sequential": true }))),
        (
            "PATCH",
            format!("{one}/files"),
            Some(json!({ "selectedSpec": "none" })),
        ),
        ("POST", format!("{one}/pause"), None),
        ("DELETE", format!("{one}?deleteFiles=true"), None),
    ] {
        let reply = send_at(&bob, method, &path, 1, body.as_ref()).await?;
        ensure!(
            reply.status == 404,
            "{method} {path} as another account: {} {}",
            reply.status,
            reply.text()
        );
    }
    let bulk = bob
        .post(
            "/api/v1/torrents/bulk",
            &json!({ "action": "remove", "ids": [show_id], "deleteFiles": true }),
        )
        .await?
        .expect(200)?
        .json()?;
    ensure!(bulk["updated"] == json!([]), "{bulk}");
    let theirs = Built::new(
        "Theirs",
        vec![("x.bin".into(), pattern(3_000, 11))],
        None,
        false,
    );
    let refused = upload_torrent(
        &bob,
        "/api/v1/torrents",
        &theirs.bytes,
        Some(json!({ "destinationFolderId": destination, "paused": true })),
    )
    .await?;
    ensure!(
        refused.status == 403,
        "another account's folder as destination: {} {}",
        refused.status,
        refused.text()
    );
    ensure!(torrent(admin, &show_id).await?["state"] == "seeding");

    // The Locked folder is no destination.
    let locked = admin
        .post(
            "/api/v1/files/locked/unlock",
            &json!({ "password": PASSWORD }),
        )
        .await?
        .expect(200)?
        .json()?["folderId"]
        .as_str()
        .context("Locked folder id")?
        .to_owned();
    ensure!(!locked.is_empty());
    let refused = upload_torrent(
        admin,
        "/api/v1/torrents",
        &theirs.bytes,
        Some(json!({ "destinationFolderId": locked, "paused": true })),
    )
    .await?;
    ensure!(
        refused.status == 423 && refused.text().contains("lockedFolder"),
        "the Locked folder is no destination, even unlocked: {} {}",
        refused.status,
        refused.text()
    );
    ensure!(
        admin.get_json("/api/v1/torrents").await?["items"]
            .as_array()
            .map(Vec::len)
            == Some(2)
    );

    // The administrator switches Torrents off: transfers pause and the API is gone.
    set_app(admin, "torrents", false).await?;
    ensure!(admin.get("/api/v1/torrents").await?.status == 404);
    ensure!(admin.get(&one).await?.status == 404);
    ensure!(bob.get("/api/v1/torrents").await?.status == 404);
    let states = db.sql("SELECT state FROM torrents").await?;
    ensure!(
        states[0]["rows"] == json!([["paused"], ["paused"]]),
        "states: {states}"
    );
    set_app(admin, "torrents", true).await?;
    let listed = admin.get_json("/api/v1/torrents").await?;
    ensure!(
        listed["global"]["engineReady"] == true,
        "{}",
        listed["global"]
    );
    for row in listed["items"].as_array().context("items")? {
        ensure!(
            row["state"] == "paused",
            "switched back on, torrents stay paused: {row}"
        );
    }

    // Removing without the files keeps them in Files.
    let kept = tree(&db, &destination).await?;
    let clip = entry(&kept, "clip.bin")?.id.clone();
    let clips_row = torrent(admin, &clips_id).await?;
    let clips_path = format!("/api/v1/torrents/{clips_id}?deleteFiles=false");
    ensure!(
        admin.delete(&clips_path).await?.status == 428,
        "removing needs If-Match"
    );
    let removed = send_at(admin, "DELETE", &clips_path, revision(&clips_row)?, None)
        .await?
        .expect(200)?
        .json()?;
    ensure!(
        removed["removed"] == true && removed["trashedFiles"] == 0,
        "{removed}"
    );
    ensure!(
        admin
            .get(&format!("/api/v1/torrents/{clips_id}"))
            .await?
            .status
            == 404
    );
    assert_content(admin, &clip, clips.file(0), "a kept clip.bin").await?;

    // Removing with the files moves the torrent's own folder to the trash as one item.
    let show_row = torrent(admin, &show_id).await?;
    let removed = send_at(
        admin,
        "DELETE",
        &format!("{one}?deleteFiles=true"),
        revision(&show_row)?,
        None,
    )
    .await?
    .expect(200)?
    .json()?;
    ensure!(removed["trashedFiles"] == 5, "{removed}");
    ensure!(admin.get(&one).await?.status == 404);
    let after = tree(&db, &destination).await?;
    let folder = entry(&after, "Show")?.clone();
    ensure!(folder.trashed, "the torrent's folder is in the trash");
    ensure!(!entry(&after, "clip.bin")?.trashed && !entry(&after, "more/clip.bin")?.trashed);
    reducer(|done| {
        live.reducers
            .restore_entry_then(folder.id.clone(), folder.revision, done)
    })
    .await?;
    let restored = tree(&db, &destination).await?;
    ensure!(!entry(&restored, "Show")?.trashed);
    for (i, path) in [
        "README.txt",
        "season-1/ep1.mkv",
        "season-1/ep2.mkv",
        "season-2/extras/ep3.mkv",
        "season-2/notes.txt",
    ]
    .iter()
    .enumerate()
    {
        let id = &entry(&restored, &format!("Show/{path}"))?.id;
        assert_content(admin, id, show.file(i), path).await?;
    }

    drop(live);
    lab.instance.close().await;
    Ok(())
}

/// A backup keeps torrents and their committed files; a restore brings them back paused.
pub async fn backup_and_restore_keep_torrents_paused(t: &Ctx) -> Result<()> {
    let lab = Lab::start(t, "torrents-backup").await?;
    let admin = &lab.admin;
    let source = lab.database()?;
    let live = admin.connect().await?;
    let destination = create_folder(&live, "", "Backed up").await?;
    drop(live);
    let show = show_torrent(&lab.swarm.announce);
    lab.swarm.seed(&show);
    let id = add(
        admin,
        &show,
        json!({ "destinationFolderId": destination, "ratioLimit": 0 }),
    )
    .await?["id"]
        .as_str()
        .context("torrent id")?
        .to_owned();
    let before = settled(admin, &id, 5).await?;
    let listing = admin
        .get_json(&format!("/api/v1/torrents/{id}/files"))
        .await?;
    let entries: Vec<String> = listing["files"]
        .as_array()
        .context("files")?
        .iter()
        .map(|f| f[4].as_str().unwrap_or_default().to_owned())
        .collect();
    ensure!(entries.iter().all(|e| !e.is_empty()), "{listing}");

    let temporary = t.temp("torrents-backup-proof")?;
    let directory = temporary.join("backup");
    support::backup(&source, lab.instance.root(), &directory)?;
    let saved = dar_acceptance::read_to_string(directory.join("snapshot.json"))?;
    ensure!(saved.contains(support::BACKUP_FORMAT) && saved.contains("torrentCommittedFiles"));
    ensure!(saved.contains(&id));

    let port = free_port()?;
    let origin = format!("http://127.0.0.1:{port}");
    let name = format!("dar-torrents-restore-{}", &uuid()[..8]);
    instance::publish_module(&name, &origin)?;
    let target = Database::new(&source.url, &name, &source.token_file)?;
    let restored_root = temporary.join("restored");
    support::restore(&target, &directory, &restored_root)?;
    lab.instance.close().await;
    let runtime = Instance::start(InstanceConfig {
        port,
        origin: Some(origin.clone()),
        root: restored_root,
        database_name: name,
        ..InstanceConfig::default()
    })
    .await?;
    let verify = async {
        let recovered = login(&origin).await?;
        let row = torrent(&recovered, &id).await?;
        ensure!(
            row["state"] == "paused",
            "a restored torrent is paused: {row}"
        );
        for key in [
            "infoHash",
            "name",
            "fileCount",
            "selectedSpec",
            "committedCount",
            "destinationFolderId",
            "selectedBytes",
        ] {
            ensure!(
                row[key] == before[key],
                "{key}: {} != {}",
                row[key],
                before[key]
            );
        }
        let listing = recovered
            .get_json(&format!("/api/v1/torrents/{id}/files"))
            .await?;
        let after: Vec<String> = listing["files"]
            .as_array()
            .context("files")?
            .iter()
            .map(|f| f[4].as_str().unwrap_or_default().to_owned())
            .collect();
        ensure!(
            after == entries,
            "committed files: {after:?} != {entries:?}"
        );
        for (i, entry) in after.iter().enumerate() {
            assert_content(&recovered, entry, show.file(i), &show.files[i].0).await?;
        }
        let committed = target
            .sql("SELECT file_index FROM torrent_committed_files")
            .await?;
        ensure!(
            committed[0]["rows"].as_array().map(Vec::len) == Some(5),
            "{committed}"
        );
        // The runtime resumes nothing on its own; resuming is the person's choice.
        tokio::time::sleep(Duration::from_secs(2)).await;
        ensure!(torrent(&recovered, &id).await?["state"] == "paused");
        Ok::<(), Error>(())
    }
    .await;
    runtime.close().await;
    verify
}
