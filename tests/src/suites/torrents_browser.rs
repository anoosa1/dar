//! Dar Torrents in Chromium: App Launcher navigation, strict CSP check (zero `style-src`
//! violations), 312-file / 37-subfolder `.torrent` pre-download virtualized file tree O(1) DOM
//! bound, `!exclude` search with `<mark>` highlights, file-type filter chips, Folder Rail `Only`
//! selective download from a local loopback BitTorrent v1 seeder + HTTP tracker, live commit into
//! Dar Files, Full-Stage File Explorer incremental file selection (`Discard` / `Apply`), `Open in
//! Files`, Torrents settings persistence across reload, Nightfall/Afterglow theme switching via
//! User menu, custom `<dialog>` remove confirmation (no browser `confirm()`), and 390×844 phone
//! responsive layout with zero horizontal overflow.

use dar_acceptance::prelude::*;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinHandle;

pub const SUITE: Suite = Suite {
    name: "torrents-browser",
    cases: &[case!(torrents_browser_journey, 180)],
};

const TORRENT_NAME: &str = "Dar Archive 300";
const PIECE_LENGTH: usize = 16_384;

const CSP_TRACKER_INIT: &str = r#"(() => {
    globalThis.__darCspViolations = [];
    document.addEventListener("securitypolicyviolation", (event) => {
        globalThis.__darCspViolations.push(
            `${event.effectiveDirective || event.violatedDirective}: ${event.blockedURI || "inline"}`
        );
    });
})();"#;

// ---------- Pure-Rust RFC 3174 SHA-1 ----------

fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [
        0x6745_2301,
        0xEFCD_AB89,
        0x98BA_DCFE,
        0x1032_5476,
        0xC3D2_E1F0,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity((data.len() + 72) & !63);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.chunks_exact(64) {
        let mut w = [0u32; 80];
        for (i, word) in chunk.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDCu32),
                _ => (b ^ c ^ d, 0xCA62_C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }

    let mut out = [0u8; 20];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

// ---------- Deterministic 312-file / 37-subfolder v1 .torrent generator ----------

struct GeneratedFile {
    path: Vec<String>,
    data: Vec<u8>,
}

struct GeneratedTorrent {
    metainfo: Vec<u8>,
    info_hash: [u8; 20],
    payload: Vec<u8>,
    piece_count: usize,
    file_count: usize,
    expected_flac_no_sample: usize,
    expected_audio: usize,
    expected_subtitles: usize,
    expected_quickpick: usize,
}

fn bencode_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(bytes.len().to_string().as_bytes());
    out.push(b':');
    out.extend_from_slice(bytes);
}

fn bencode_int(out: &mut Vec<u8>, value: usize) {
    out.push(b'i');
    out.extend_from_slice(value.to_string().as_bytes());
    out.push(b'e');
}

fn deterministic_bytes(label: &str, len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len);
    let prefix = format!("DAR-TORRENT-FIXTURE:{label}\n");
    out.extend_from_slice(prefix.as_bytes());
    let seed = label
        .bytes()
        .fold(17u8, |acc, b| acc.wrapping_mul(31).wrapping_add(b));
    while out.len() < len {
        let i = out.len() as u8;
        out.push(i.wrapping_mul(37).wrapping_add(seed));
    }
    out.truncate(len);
    out
}

fn build_archive_torrent(announce_url: &str) -> GeneratedTorrent {
    // Self-check RFC 3174 SHA-1 against the standard "abc" vector.
    assert_eq!(
        sha1(b"abc"),
        [
            0xa9, 0x99, 0x3e, 0x36, 0x47, 0x06, 0x81, 0x6a, 0xba, 0x3e, 0x25, 0x71, 0x78, 0x50,
            0xc2, 0x6c, 0x9c, 0xd0, 0xd8, 0x9d,
        ]
    );

    let mut files: Vec<GeneratedFile> = Vec::with_capacity(320);
    let mut push = |parts: &[&str], len: usize| {
        let label = parts.join("/");
        files.push(GeneratedFile {
            path: parts.iter().map(|s| (*s).to_owned()).collect(),
            data: deterministic_bytes(&label, len),
        });
    };

    // 1. 00-QuickPick/Pack (6 files, 18 KiB total -> spans > 1 piece, selected first via Folder Rail "Only")
    push(&["00-QuickPick", "Pack", "track-01.flac"], 3_072);
    push(&["00-QuickPick", "Pack", "track-02.flac"], 3_072);
    push(&["00-QuickPick", "Pack", "track-03.flac"], 3_072);
    push(&["00-QuickPick", "Pack", "notes.txt"], 3_072);
    push(&["00-QuickPick", "Pack", "cover.png"], 3_072);
    push(&["00-QuickPick", "Pack", "captions.srt"], 3_072);

    // 2. 01-Bonus (6 files; extra-readme.txt sits cleanly in a later piece for incremental Apply test)
    push(&["01-Bonus", "bonus-01.mkv"], 4_096);
    push(&["01-Bonus", "bonus-02.srt"], 4_096);
    push(&["01-Bonus", "bonus-03.jpg"], 4_096);
    push(&["01-Bonus", "bonus-04.flac"], 4_096);
    push(&["01-Bonus", "sample-bonus.flac"], 4_096);
    push(&["01-Bonus", "extra-readme.txt"], 1_024);

    // 3. 02-Audio/Album-01..06 (6 subfolders × 10 files = 60 files)
    for album in 1..=6 {
        let dir = format!("Album-{album:02}");
        for track in 1..=8 {
            let name = format!("track-{track:02}.flac");
            push(&["02-Audio", &dir, &name], 384);
        }
        push(&["02-Audio", &dir, "sample-preview.flac"], 384);
        push(&["02-Audio", &dir, "booklet.pdf"], 384);
    }

    // 4. 03-Films/Movie-01..10/Video (20 nested subfolders × 14 files = 140 files)
    for movie in 1..=10 {
        let dir = format!("Movie-{movie:02}");
        for clip in 1..=8 {
            let name = format!("clip-{clip:02}.mkv");
            push(&["03-Films", &dir, "Video", &name], 384);
        }
        push(&["03-Films", &dir, "Video", "sample.mkv"], 384);
        push(&["03-Films", &dir, "Video", "en.srt"], 256);
        push(&["03-Films", &dir, "Video", "fr.srt"], 256);
        push(&["03-Films", &dir, "Video", "poster.jpg"], 384);
        push(&["03-Films", &dir, "Video", "info.nfo"], 256);
        push(&["03-Films", &dir, "Video", "checksum.bin"], 256);
    }

    // 5. 04-Docs/Series-01..05 (5 subfolders × 20 files = 100 files)
    for series in 1..=5 {
        let dir = format!("Series-{series:02}");
        for ch in 1..=10 {
            let name = format!("chapter-{ch:02}.pdf");
            push(&["04-Docs", &dir, &name], 320);
        }
        for fig in 1..=6 {
            let name = format!("figure-{fig:02}.png");
            push(&["04-Docs", &dir, &name], 320);
        }
        for aud in 1..=2 {
            let name = format!("audio-{aud:02}.opus");
            push(&["04-Docs", &dir, &name], 320);
        }
        push(&["04-Docs", &dir, "sub-01.vtt"], 256);
        push(&["04-Docs", &dir, "archive-01.mkv"], 320);
    }

    assert_eq!(files.len(), 312);

    let total_len: usize = files.iter().map(|f| f.data.len()).sum();
    let mut payload = Vec::with_capacity(total_len);
    for file in &files {
        payload.extend_from_slice(&file.data);
    }

    let mut pieces = Vec::with_capacity(payload.len().div_ceil(PIECE_LENGTH) * 20);
    for chunk in payload.chunks(PIECE_LENGTH) {
        pieces.extend_from_slice(&sha1(chunk));
    }
    let piece_count = pieces.len() / 20;

    // Canonical BEP-3 bencoded `info` dictionary (keys sorted lexicographically).
    let mut info = Vec::new();
    info.push(b'd');
    bencode_bytes(&mut info, b"files");
    info.push(b'l');
    for file in &files {
        info.push(b'd');
        bencode_bytes(&mut info, b"length");
        bencode_int(&mut info, file.data.len());
        bencode_bytes(&mut info, b"path");
        info.push(b'l');
        for segment in &file.path {
            bencode_bytes(&mut info, segment.as_bytes());
        }
        info.push(b'e');
        info.push(b'e');
    }
    info.push(b'e');
    bencode_bytes(&mut info, b"name");
    bencode_bytes(&mut info, TORRENT_NAME.as_bytes());
    bencode_bytes(&mut info, b"piece length");
    bencode_int(&mut info, PIECE_LENGTH);
    bencode_bytes(&mut info, b"pieces");
    bencode_bytes(&mut info, &pieces);
    info.push(b'e');

    let info_hash = sha1(&info);

    let mut metainfo = Vec::with_capacity(info.len() + 128);
    metainfo.push(b'd');
    bencode_bytes(&mut metainfo, b"announce");
    bencode_bytes(&mut metainfo, announce_url.as_bytes());
    bencode_bytes(&mut metainfo, b"info");
    metainfo.extend_from_slice(&info);
    metainfo.push(b'e');

    GeneratedTorrent {
        metainfo,
        info_hash,
        payload,
        piece_count,
        file_count: files.len(),
        expected_flac_no_sample: 52,
        expected_audio: 69,
        expected_subtitles: 27,
        expected_quickpick: 6,
    }
}

// ---------- Self-contained local loopback HTTP tracker + BitTorrent v1 seeder ----------

struct LocalSwarm {
    announce_url: String,
    shutdown: watch::Sender<bool>,
    tracker_task: JoinHandle<()>,
    seeder_task: JoinHandle<()>,
}

impl LocalSwarm {
    async fn start() -> Result<(Self, Arc<Mutex<Option<SeedData>>>)> {
        let seeder_listener = TcpListener::bind("127.0.0.1:0").await?;
        let seeder_addr = seeder_listener.local_addr()?;

        let tracker_listener = TcpListener::bind("127.0.0.1:0").await?;
        let tracker_addr = tracker_listener.local_addr()?;

        let seed_data: Arc<Mutex<Option<SeedData>>> = Arc::new(Mutex::new(None));
        let (shutdown, rx_tracker) = watch::channel(false);
        let rx_seeder = shutdown.subscribe();

        let tracker_task = tokio::spawn(run_tracker(tracker_listener, seeder_addr, rx_tracker));
        let seeder_task = tokio::spawn(run_seeder(seeder_listener, seed_data.clone(), rx_seeder));

        Ok((
            Self {
                announce_url: format!("http://127.0.0.1:{}/announce", tracker_addr.port()),
                shutdown,
                tracker_task,
                seeder_task,
            },
            seed_data,
        ))
    }

    fn stop(self) {
        let _ = self.shutdown.send(true);
        self.tracker_task.abort();
        self.seeder_task.abort();
    }
}

impl Drop for LocalSwarm {
    fn drop(&mut self) {
        let _ = self.shutdown.send(true);
        self.tracker_task.abort();
        self.seeder_task.abort();
    }
}

#[derive(Clone)]
struct SeedData {
    info_hash: [u8; 20],
    piece_length: usize,
    piece_count: usize,
    payload: Arc<Vec<u8>>,
}

async fn run_tracker(
    listener: TcpListener,
    seeder_addr: SocketAddr,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut body = Vec::new();
    body.push(b'd');
    bencode_bytes(&mut body, b"complete");
    bencode_int(&mut body, 1);
    bencode_bytes(&mut body, b"incomplete");
    bencode_int(&mut body, 0);
    bencode_bytes(&mut body, b"interval");
    bencode_int(&mut body, 2);
    bencode_bytes(&mut body, b"peers");
    let port = seeder_addr.port();
    let compact_peer = [127u8, 0, 0, 1, (port >> 8) as u8, (port & 0xff) as u8];
    bencode_bytes(&mut body, &compact_peer);
    body.push(b'e');

    let mut response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    response.extend_from_slice(&body);
    let response = Arc::new(response);

    loop {
        tokio::select! {
            _ = shutdown.changed() => break,
            accepted = listener.accept() => {
                let Ok((mut stream, _)) = accepted else { break; };
                let resp = response.clone();
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let _ = tokio::time::timeout(Duration::from_secs(2), stream.read(&mut buf)).await;
                    let _ = stream.write_all(&resp).await;
                    let _ = stream.shutdown().await;
                });
            }
        }
    }
}

async fn run_seeder(
    listener: TcpListener,
    seed_data: Arc<Mutex<Option<SeedData>>>,
    mut shutdown: watch::Receiver<bool>,
) {
    loop {
        tokio::select! {
            _ = shutdown.changed() => break,
            accepted = listener.accept() => {
                let Ok((stream, _)) = accepted else { break; };
                let data = seed_data.lock().unwrap().clone();
                let peer_shutdown = shutdown.clone();
                if let Some(data) = data {
                    tokio::spawn(serve_peer(stream, data, peer_shutdown));
                }
            }
        }
    }
}

async fn serve_peer(
    mut stream: TcpStream,
    data: SeedData,
    mut shutdown: watch::Receiver<bool>,
) {
    let _ = stream.set_nodelay(true);
    let mut handshake = [0u8; 68];
    if stream.read_exact(&mut handshake).await.is_err() {
        return;
    }
    if handshake[0] != 19
        || &handshake[1..20] != b"BitTorrent protocol"
        || handshake[28..48] != data.info_hash
    {
        return;
    }

    // Reply with BEP-3 handshake, complete bitfield, and Unchoke.
    let mut reply = Vec::with_capacity(68 + 5 + data.piece_count.div_ceil(8) + 5);
    reply.push(19);
    reply.extend_from_slice(b"BitTorrent protocol");
    reply.extend_from_slice(&[0u8; 8]);
    reply.extend_from_slice(&data.info_hash);
    reply.extend_from_slice(b"-DR0001-0123456789ab");

    let mut bitfield = vec![0u8; data.piece_count.div_ceil(8)];
    for piece in 0..data.piece_count {
        bitfield[piece / 8] |= 1 << (7 - (piece % 8));
    }
    reply.extend_from_slice(&((1 + bitfield.len()) as u32).to_be_bytes());
    reply.push(5); // Bitfield
    reply.extend_from_slice(&bitfield);
    reply.extend_from_slice(&1u32.to_be_bytes());
    reply.push(1); // Unchoke

    if stream.write_all(&reply).await.is_err() {
        return;
    }

    let mut len_buf = [0u8; 4];
    loop {
        tokio::select! {
            _ = shutdown.changed() => break,
            res = stream.read_exact(&mut len_buf) => {
                if res.is_err() {
                    break;
                }
            }
        }
        let msg_len = u32::from_be_bytes(len_buf) as usize;
        if msg_len == 0 {
            continue;
        }
        if msg_len > 1_048_576 {
            break;
        }
        let mut msg = vec![0u8; msg_len];
        if stream.read_exact(&mut msg).await.is_err() {
            break;
        }
        match msg[0] {
            2 => {
                // Interested -> ensure peer stays unchoked.
                if stream.write_all(&[0, 0, 0, 1, 1]).await.is_err() {
                    break;
                }
            }
            6 if msg.len() == 13 => {
                // Request(index, begin, length) -> Piece(index, begin, block).
                let piece_index = u32::from_be_bytes([msg[1], msg[2], msg[3], msg[4]]) as usize;
                let begin = u32::from_be_bytes([msg[5], msg[6], msg[7], msg[8]]) as usize;
                let block_len = u32::from_be_bytes([msg[9], msg[10], msg[11], msg[12]]) as usize;
                let Some(offset) = piece_index
                    .checked_mul(data.piece_length)
                    .and_then(|base| base.checked_add(begin))
                else {
                    break;
                };
                let Some(end) = offset.checked_add(block_len) else {
                    break;
                };
                if end > data.payload.len() {
                    break;
                }
                let mut frame = Vec::with_capacity(13 + block_len);
                frame.extend_from_slice(&((9 + block_len) as u32).to_be_bytes());
                frame.push(7); // Piece
                frame.extend_from_slice(&(piece_index as u32).to_be_bytes());
                frame.extend_from_slice(&(begin as u32).to_be_bytes());
                frame.extend_from_slice(&data.payload[offset..end]);
                if stream.write_all(&frame).await.is_err() {
                    break;
                }
            }
            _ => {}
        }
    }
}

// ---------- Browser acceptance test ----------

pub async fn torrents_browser_journey(t: &Ctx) -> Result<()> {
    let (swarm, seed_slot) = LocalSwarm::start().await?;
    let generated = build_archive_torrent(&swarm.announce_url);
    *seed_slot.lock().unwrap() = Some(SeedData {
        info_hash: generated.info_hash,
        piece_length: PIECE_LENGTH,
        piece_count: generated.piece_count,
        payload: Arc::new(generated.payload),
    });

    let work_dir = t.temp("dar-torrents-browser")?;
    let torrent_path = work_dir.join("dar-archive-300.torrent");
    std::fs::write(&torrent_path, &generated.metainfo)?;

    let instance = Instance::isolated(
        &work_dir,
        "torrents-ui",
        InstanceConfig {
            env: vec![
                ("DAR_TORRENTS_ALLOW_PRIVATE_TRACKERS".into(), "1".into()),
                ("DAR_TORRENTS_LISTEN_PORT".into(), "0".into()),
                ("DAR_TORRENTS_ENABLE_DHT".into(), "0".into()),
            ],
            ..InstanceConfig::default()
        },
        true,
    )
    .await?;
    session::setup_admin(&instance.base).await?;
    let base = instance.base.clone();

    let browser = Browser::shared().await?;
    let context = browser
        .new_context(ContextOptions::sized(1280, 800))
        .await?;
    let page = context.new_page().await?;

    let errors: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let native_dialogs: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
    {
        let sink = errors.clone();
        page.on_page_error(move |msg| sink.lock().unwrap().push(format!("pageerror: {msg}")));
    }
    {
        let sink = errors.clone();
        page.on_console(move |msg| {
            let is_csp = msg.text.contains("Content Security Policy")
                || msg.text.contains("style-src")
                || msg.text.contains("Refused to apply inline style");
            let ignored_auth = msg.text.contains("401") && msg.text.contains("Unauthorized");
            if is_csp || (msg.kind == "error" && !ignored_auth) {
                sink.lock()
                    .unwrap()
                    .push(format!("console.{}: {}", msg.kind, msg.text));
            }
        });
    }
    {
        let sink = native_dialogs.clone();
        page.on_dialog(move |dialog| sink.lock().unwrap().push(dialog.clone()));
    }

    let outcome: Result<()> = async {
        page.add_init_script(CSP_TRACKER_INIT).await?;

        // (a) Sign in as admin, open App Launcher ("All apps"), click Torrents -> lands at /torrents.
        page.goto(&base).await?;
        page.get_by_label("Username").fill("admin").await?;
        page.get_by_label("Password").fill(PASSWORD).await?;
        page.get_by_role("button", "Sign in").click().await?;
        ui::signed_in(&page).await?;

        page.get_by_role("button", "All apps").click().await?;
        page.get_by_role("dialog", "All apps")
            .get_by_role("link", "Torrents")
            .click()
            .await?;
        page.wait_for_url(|u| u.path() == "/torrents").await?;
        page.locator(".torrents-shell").wait_for().await?;
        page.get_by_role("heading", "All transfers")
            .level(1)
            .wait_for()
            .await?;

        assert_eq!(
            page.evaluate("() => globalThis.__darCspViolations || []")
                .await?,
            json!([]),
            "expected zero CSP violations on /torrents load"
        );

        // (b) Click "+ Add torrent" -> upload 312-file, 37-subfolder .torrent file.
        page.locator(".torrents-sidebar")
            .get_by_role("button", "Add torrent")
            .click()
            .await?;
        page.get_by_role("heading", "Add torrent")
            .level(1)
            .wait_for()
            .await?;

        let torrent_bytes = std::fs::read(&torrent_path)?;
        page.locator(".torrents-dropzone input[type=\"file\"]")
            .set_input_files(vec![FilePayload::new(
                "dar-archive-300.torrent",
                "application/x-bittorrent",
                torrent_bytes,
            )])
            .await?;

        // Wait for /api/v1/torrents/parse to populate the virtualized TorrentFileTree.
        page.locator(".torrents-dropzone")
            .get_by_text(TORRENT_NAME)
            .wait_for()
            .await?;
        page.locator(".torrents-vrow").first().wait_for().await?;

        // Expand all folders so every file & folder (349 rows) is in the virtual projection,
        // then assert O(1) DOM virtualization bound (< 45 mounted rows).
        page.locator(".torrents-tree-toolbar")
            .get_by_role("button", "Expand all")
            .click()
            .await?;
        page.locator(".torrents-tree-toolbar")
            .get_by_role("button", "Collapse all")
            .wait_for()
            .await?;
        let mounted_rows = page
            .evaluate("() => document.querySelectorAll('.torrents-vrow').length")
            .await?
            .as_u64()
            .unwrap_or(0);
        ensure!(
            mounted_rows > 0 && mounted_rows < 45,
            "expected O(1) virtualized DOM rows (< 45) for {} files, got {mounted_rows}",
            generated.file_count
        );

        // Multi-token + `!exclude` search: verify instant filtering, match counter, and `<mark>` highlights.
        let search_input = page.get_by_label("Filter torrent files");
        search_input.fill("flac !sample").await?;
        page.locator(".torrents-tree-search .torrents-badge")
            .filter_has_text(format!("{} \u{00b7}", generated.expected_flac_no_sample))
            .wait_for()
            .await?;
        page.locator(".torrents-vrow-name mark")
            .first()
            .wait_for()
            .await?;
        let mark_count = page.locator(".torrents-vrow-name mark").count().await?;
        ensure!(mark_count > 0, "expected <mark> highlights for search tokens");
        assert_eq!(
            page.evaluate(
                "() => [...document.querySelectorAll('.torrents-vrow-name')].some(el => el.textContent.toLowerCase().includes('sample'))"
            )
            .await?,
            json!(false),
            "!sample negation must exclude sample files"
        );

        // Clear search, test category filter chips (Audio, Subtitles), then reset to All.
        page.get_by_role("button", "Clear filter").click().await?;
        let chip_bar = page.get_by_role("toolbar", "Filter by file type");
        chip_bar
            .get_by_role("button", regex("^Audio\\b"))
            .click()
            .await?;
        page.locator(".torrents-tree-search .torrents-badge")
            .filter_has_text(format!("{} \u{00b7}", generated.expected_audio))
            .wait_for()
            .await?;
        chip_bar
            .get_by_role("button", regex("^Subtitles\\b"))
            .click()
            .await?;
        page.locator(".torrents-tree-search .torrents-badge")
            .filter_has_text(format!("{} \u{00b7}", generated.expected_subtitles))
            .wait_for()
            .await?;
        chip_bar
            .get_by_role("button", regex("^All\\b"))
            .click()
            .await?;
        chip_bar
            .get_by_role(
                "button",
                format!("Select shown ({})", generated.file_count),
            )
            .wait_for()
            .await?;

        // Open Folder Rail and click "Only" on `00-QuickPick` (6 small files -> finishes in < 2s).
        page.locator(".torrents-tree-toolbar")
            .get_by_role("button", "Folders")
            .click()
            .await?;
        let folder_rail = page.locator(".torrents-folder-rail");
        folder_rail.wait_for().await?;
        let quickpick_rail = folder_rail
            .locator(".torrents-rail-btn")
            .filter_has_text("00-QuickPick");
        quickpick_rail.hover().await?;
        quickpick_rail
            .get_by_role("button", "Only")
            .click()
            .await?;

        // Verify default destination `/downloads` and submit `Add & download (6)`.
        page.locator("section[aria-label=\"Destination in Dar Files\"]")
            .get_by_text("/downloads")
            .wait_for()
            .await?;
        let add_submit = page.locator(".torrents-add-foot").get_by_role(
            "button",
            format!("Add & download ({})", generated.expected_quickpick),
        );
        add_submit.wait_for().await?;
        add_submit.click().await?;

        // (c) Wait for torrent download & commit into Dar Files, then verify Full-Stage File Explorer.
        let torrent_row = page
            .locator(".torrents-row")
            .filter_has_text(TORRENT_NAME);
        torrent_row.wait_for().await?;
        torrent_row
            .locator(".torrents-badge.is-committed")
            .filter_has_text("In Files")
            .wait_for()
            .await?;
        page.screenshot(t.screenshot("torrents-desktop-1280.png"), false)
            .await?;
        page.expect_layout_fits().await?;

        // Open Full-Stage File Explorer via Expand button on the queue row.
        torrent_row
            .get_by_role("button", "Open full-stage file explorer")
            .click()
            .await?;
        page.locator(".torrents-shell.is-file-explorer")
            .wait_for()
            .await?;
        page.locator(".torrents-vrow").first().wait_for().await?;

        // Verify `In Files` pill on committed file `track-01.flac`.
        let explorer_search = page.get_by_label("Filter torrent files");
        explorer_search.fill("track-01.flac").await?;
        page.locator(".torrents-vrow")
            .filter_has_text("track-01.flac")
            .locator(".torrents-badge.is-committed")
            .filter_has_text("In Files")
            .wait_for()
            .await?;

        // Select one more unchecked small file (`extra-readme.txt`), verify dirty footer, and Apply.
        explorer_search.fill("extra-readme.txt").await?;
        let extra_row = page
            .locator(".torrents-vrow")
            .filter_has_text("extra-readme.txt");
        extra_row.wait_for().await?;
        extra_row
            .get_by_role("checkbox", "Select extra-readme.txt")
            .click()
            .await?;

        let dirty_footer = page.locator(".torrents-tree-footer.is-dirty");
        dirty_footer.wait_for().await?;
        dirty_footer
            .get_by_role("button", "Discard")
            .wait_for()
            .await?;
        dirty_footer.get_by_role("button", "Apply").click().await?;
        dirty_footer.wait_for_state(State::Detached).await?;

        // Wait for the newly selected file to download and commit into Dar Files.
        extra_row
            .locator(".torrents-badge.is-committed")
            .filter_has_text("In Files")
            .wait_for()
            .await?;
        page.screenshot(t.screenshot("torrents-explorer-1280.png"), false)
            .await?;

        // Click "Open in Files" -> verify Dar Files opens at `/?folder=...` showing committed folders.
        page.locator(".torrents-sheet-head")
            .get_by_role("link", contains("Open in Files"))
            .click()
            .await?;
        page.wait_for_url(|u| {
            u.path() == "/" && u.query().is_some_and(|q| q.contains("folder="))
        })
        .await?;
        page.locator(".files-main").wait_for().await?;
        page.get_by_role("button", "00-QuickPick").wait_for().await?;
        page.get_by_role("button", "01-Bonus").click().await?;
        page.get_by_role("button", "extra-readme.txt")
            .wait_for()
            .await?;

        // (d) Navigate back to /torrents, open Torrents settings, update & verify persistence across reload.
        page.goto(&format!("{base}/torrents")).await?;
        page.locator(".torrents-shell").wait_for().await?;
        page.locator(".torrents-row")
            .filter_has_text(TORRENT_NAME)
            .wait_for()
            .await?;

        page.locator("header.topbar")
            .get_by_role("button", "Torrents settings")
            .click()
            .await?;
        let settings = page.get_by_role("dialog", "Torrents settings");
        settings.wait_for().await?;

        let folder_input = settings.get_by_label("Default destination folder");
        folder_input.wait_for().await?;
        folder_input.fill("media/torrents").await?;
        settings.get_by_role("button", "Save").click().await?;
        settings
            .locator(".settings-save-state.is-saved")
            .filter_has_text("Saved")
            .first()
            .wait_for()
            .await?;
        settings
            .get_by_text("Default destination set to media/torrents")
            .wait_for()
            .await?;

        let dht_switch = settings.get_by_role("switch", "Enable DHT for public torrents");
        assert!(dht_switch.is_checked().await?);
        dht_switch.uncheck().await?;
        settings.get_by_text("DHT disabled").wait_for().await?;

        settings
            .get_by_role("tab", "Speed & Limits")
            .click()
            .await?;
        let ratio_input = settings.get_by_label("Default seed ratio limit");
        ratio_input.fill("3.5").await?;
        ratio_input.press("Enter").await?;
        settings
            .locator(".settings-save-state.is-saved")
            .filter_has_text("Saved")
            .first()
            .wait_for()
            .await?;
        settings
            .get_by_text("Default seed ratio set to 3.50")
            .wait_for()
            .await?;

        settings
            .get_by_role("button", "Close settings")
            .click()
            .await?;
        settings.wait_for_state(State::Detached).await?;

        // Reload and verify every updated Torrents setting persisted.
        page.reload().await?;
        page.locator(".torrents-shell").wait_for().await?;
        page.locator("header.topbar")
            .get_by_role("button", "Torrents settings")
            .click()
            .await?;
        let settings = page.get_by_role("dialog", "Torrents settings");
        settings.wait_for().await?;
        assert_eq!(
            settings
                .get_by_label("Default destination folder")
                .input_value()
                .await?,
            "media/torrents"
        );
        assert!(
            !settings
                .get_by_role("switch", "Enable DHT for public torrents")
                .is_checked()
                .await?
        );
        settings
            .get_by_role("tab", "Speed & Limits")
            .click()
            .await?;
        assert_eq!(
            settings
                .get_by_label("Default seed ratio limit")
                .input_value()
                .await?,
            "3.50"
        );
        settings
            .get_by_role("button", "Close settings")
            .click()
            .await?;
        settings.wait_for_state(State::Detached).await?;

        // (e) Switch theme (Nightfall / Afterglow via User menu) and verify custom <dialog> remove modal.
        page.get_by_role("button", "Open account menu")
            .click()
            .await?;
        let appearance = page.get_by_role("radiogroup", "Appearance");
        appearance.get_by_role("radio", "Nightfall").click().await?;
        page.wait_for_function("() => document.documentElement.dataset.theme === 'mocha'")
            .await?;
        appearance.get_by_role("radio", "Afterglow").click().await?;
        page.wait_for_function("() => document.documentElement.dataset.theme === 'latte'")
            .await?;
        page.keyboard().press("Escape").await?;

        let torrent_row = page
            .locator(".torrents-row")
            .filter_has_text(TORRENT_NAME);
        torrent_row
            .get_by_role("button", "Remove torrent")
            .click()
            .await?;
        let remove_dialog = page.get_by_role("dialog", format!("Remove {TORRENT_NAME}?"));
        remove_dialog.wait_for().await?;
        assert_eq!(page.locator("dialog[open]").count().await?, 1);
        assert!(
            native_dialogs.lock().unwrap().is_empty(),
            "remove confirmation must use custom <dialog>, never native confirm()"
        );
        // Cancel first so the transfer stays available for the phone viewport walkthrough.
        remove_dialog.get_by_role("button", "Cancel").click().await?;
        remove_dialog.wait_for_state(State::Detached).await?;

        // (f) Phone viewport (390 × 844): zero horizontal overflow, 3-part top bar, full-bleed explorer + Back.
        page.set_viewport_size(390, 844).await?;
        assert_eq!(
            page.evaluate("() => document.documentElement.scrollWidth <= window.innerWidth")
                .await?,
            json!(true),
            "phone queue must have zero horizontal overflow"
        );

        // Verify 3-part mobile top bar (navigation drawer trigger, search trigger, account menu).
        page.locator("header.topbar .mobile-nav-trigger")
            .wait_for()
            .await?;
        page.locator("header.topbar .spotlight-trigger")
            .wait_for()
            .await?;
        page.locator("header.topbar .user-avatar-trigger")
            .wait_for()
            .await?;

        // Open torrent inspector -> expand Full-Stage File Explorer full-bleed -> Back button returns cleanly.
        page.locator(".torrents-row")
            .filter_has_text(TORRENT_NAME)
            .click()
            .await?;
        let inspector = page.get_by_role("complementary", "Torrent details");
        inspector.wait_for().await?;
        assert_eq!(
            page.evaluate("() => document.documentElement.scrollWidth <= window.innerWidth")
                .await?,
            json!(true),
            "phone inspector must have zero horizontal overflow"
        );

        inspector
            .get_by_role("button", "Expand full-stage File Explorer")
            .click()
            .await?;
        let explorer_main = page.locator(".torrents-shell.is-file-explorer .torrents-main");
        explorer_main.wait_for().await?;
        page.locator(".torrents-vrow").first().wait_for().await?;
        let explorer_box = explorer_main
            .bounding_box()
            .await?
            .context("phone file explorer bounding box")?;
        let usable_width = page
            .evaluate("() => document.documentElement.clientWidth")
            .await?
            .as_f64()
            .context("phone documentElement.clientWidth")?;
        // Match prayer_times_browser.rs: `html { scrollbar-gutter: stable }` reserves up to an 8px gutter.
        ensure!(
            usable_width >= 380.0
                && explorer_box.x <= 1.0
                && explorer_box.width >= usable_width - 9.0
                && explorer_box.width <= usable_width + 1.0,
            "expected full-bleed phone explorer (usable_width={usable_width}), got {explorer_box:?}"
        );
        assert_eq!(
            page.evaluate("() => document.documentElement.scrollWidth <= window.innerWidth")
                .await?,
            json!(true),
            "phone file explorer must have zero horizontal overflow"
        );
        page.screenshot(t.screenshot("torrents-explorer-390.png"), false)
            .await?;

        // Back button exits Full-Stage File Explorer, then Back to queue returns to the queue list.
        explorer_main
            .locator(".torrents-sheet-head")
            .get_by_role("button", "Torrents")
            .click()
            .await?;
        page.locator(".torrents-shell.is-file-explorer")
            .wait_for_state(State::Detached)
            .await?;
        inspector
            .get_by_role("button", "Back to queue")
            .click()
            .await?;
        page.locator(".torrents-row")
            .filter_has_text(TORRENT_NAME)
            .wait_for()
            .await?;
        assert_eq!(
            page.evaluate("() => document.documentElement.scrollWidth <= window.innerWidth")
                .await?,
            json!(true)
        );

        // Return to desktop viewport and confirm removal keeping committed Dar Files intact.
        page.set_viewport_size(1280, 800).await?;
        page.locator(".torrents-row")
            .filter_has_text(TORRENT_NAME)
            .get_by_role("button", "Remove torrent")
            .click()
            .await?;
        let remove_dialog = page.get_by_role("dialog", format!("Remove {TORRENT_NAME}?"));
        remove_dialog.wait_for().await?;
        assert!(
            !remove_dialog
                .get_by_label("Also move saved files in Dar Files to Deleted files")
                .is_checked()
                .await?
        );
        remove_dialog.get_by_role("button", "Remove").click().await?;
        remove_dialog.wait_for_state(State::Detached).await?;
        page.get_by_role("heading", "No torrents yet")
            .wait_for()
            .await?;

        // Confirm committed Dar Files survived removal (keep-files default).
        page.goto(&base).await?;
        page.locator(".files-main").wait_for().await?;
        page.get_by_role("button", "downloads").click().await?;
        page.get_by_role("button", TORRENT_NAME).click().await?;
        page.get_by_role("button", "00-QuickPick").wait_for().await?;
        page.get_by_role("button", "01-Bonus").wait_for().await?;

        // (g) Final CSP check on page before closing.
        assert_eq!(
            page.evaluate("() => globalThis.__darCspViolations || []")
                .await?,
            json!([]),
            "expected zero CSP violations across entire journey"
        );
        Ok(())
    }
    .await;

    if let Err(error) = outcome {
        let _ = page
            .screenshot(t.screenshot("torrents-failure.png"), true)
            .await;
        context.close().await?;
        instance.close().await;
        swarm.stop();
        return Err(error);
    }

    context.close().await?;
    instance.close().await;
    swarm.stop();

    assert_eq!(
        *native_dialogs.lock().unwrap(),
        Vec::<(String, String)>::new(),
        "no native browser alert/confirm/prompt dialogs should open"
    );
    assert_eq!(
        *errors.lock().unwrap(),
        Vec::<String>::new(),
        "expected zero console errors, page errors, and CSP violations"
    );
    Ok(())
}
