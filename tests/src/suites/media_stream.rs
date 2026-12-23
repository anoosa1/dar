//! Playing videos: the route chosen for a browser, segments wherever playback jumps, other sound
//! tracks, subtitles, previews, revoked access, a killed ffmpeg and a cleared cache.

use super::media_support::{call, indexed, library, place, prepared, read};
use super::photos_books_apps_support::{create_user, run_cmd};
use dar_acceptance::prelude::*;
use std::collections::HashMap;
use std::time::Duration;

pub const SUITE: Suite = Suite {
    name: "media-stream",
    cases: &[case!(videos_play_everywhere, 300)],
};

fn browser() -> Value {
    json!({ "video": ["h264", "vp9", "vp8", "av1"], "audio": ["aac", "mp3", "opus", "flac", "vorbis"], "containers": ["mp4", "webm"], "hdr": false })
}

async fn play(session: &Session, id: &str, more: Value) -> Result<Value> {
    let mut body = json!({ "browser": browser() });
    for (k, v) in more.as_object().into_iter().flatten() {
        body[k] = v.clone();
    }
    let reply = call(session, "POST", &format!("videos/items/{id}/play"), body).await?;
    ensure!(
        reply.status == 200,
        "play: {} {}",
        reply.status,
        reply.text()
    );
    reply.json()
}

async fn part(session: &Session, plan: &Value, name: &str) -> Result<Reply> {
    let base = plan["base"].as_str().context("base")?;
    let playback = plan["playback"].as_str().context("playback")?;
    session.get(&format!("{base}{name}?p={playback}")).await
}

/// When a segment's video starts, as ffprobe sees it after its header.
async fn starts_at(t: &Ctx, session: &Session, plan: &Value, n: usize) -> Result<f64> {
    let init = part(session, plan, "init.mp4").await?.expect(200)?;
    let data = part(session, plan, &format!("{n}.m4s"))
        .await?
        .expect(200)?;
    let file = t.temp("segment")?.join("part.mp4");
    std::fs::write(&file, [&init.body[..], &data.body[..]].concat())?;
    let out = run_cmd(
        "ffprobe",
        &[
            "-v",
            "error",
            "-select_streams",
            "a",
            "-show_entries",
            "packet=pts_time",
            "-of",
            "csv=p=0",
            &file.to_string_lossy(),
        ],
    )
    .await?;
    out.lines()
        .filter_map(|l| l.trim_end_matches(',').parse::<f64>().ok())
        .reduce(f64::min)
        .context("no sound in the segment")
}

pub async fn videos_play_everywhere(t: &Ctx) -> Result<()> {
    let instance = t.fixture().await?;
    let session = login(&instance.base).await?;
    let db = session.connect().await?;
    let (mut placed, _) = library(&t.temp("media")?, &session, &db).await?;
    indexed(&session, "videos", 6).await?;
    let list = read(&session, "videos/titles?kind=movie").await?;
    let files: HashMap<String, String> = list["items"]
        .as_array()
        .context("items")?
        .iter()
        .filter_map(|i| {
            Some((
                i["name"].as_str()?.to_owned(),
                i["fileId"].as_str()?.to_owned(),
            ))
        })
        .collect();
    let (movie, direct, old) = (
        &files["Tidewater"],
        &files["Paper Lanterns"],
        &files["Old Reel"],
    );

    // The file itself, with ranges.
    let plan = play(&session, direct, json!({})).await?;
    assert_eq!(
        (&plan["mode"], &plan["type"]),
        (&json!("direct"), &json!("file"))
    );
    let range = session
        .request("GET", plan["url"].as_str().context("url")?)
        .header("range", "bytes=4-7")
        .send()
        .await?;
    assert_eq!(
        (range.status().as_u16(), &range.bytes().await?[..]),
        (206, &b"ftyp"[..])
    );

    // The same picture in another container, from the middle first.
    let plan = play(&session, movie, json!({})).await?;
    assert_eq!(
        (&plan["mode"], &plan["variant"]),
        (&json!("remux"), &json!("copy-a1-n"))
    );
    let text = session
        .get(plan["url"].as_str().context("url")?)
        .await?
        .expect(200)?;
    assert_eq!(
        text.header("content-type"),
        Some("application/vnd.apple.mpegurl")
    );
    let starts: Vec<f64> = serde_json::from_value(plan["segments"].clone())?;
    assert_eq!(text.text().matches("#EXTINF").count(), starts.len());
    for n in [4, 1, 5] {
        let at = starts_at(t, &session, &plan, n).await?;
        assert!(
            (at - starts[n]).abs() < 0.1,
            "segment {n} starts at {at}, not {}",
            starts[n]
        );
    }
    let codecs = part(&session, &plan, "codecs").await?.expect(200)?.json()?;
    assert!(
        codecs["mime"]
            .as_str()
            .is_some_and(|m| m.contains("avc1.") && m.contains("mp4a.40.2")),
        "{codecs}"
    );

    // The other language, a smaller picture, and a format browsers never had.
    let second = play(&session, movie, json!({ "audio": 2 })).await?;
    assert_eq!(second["variant"], "copy-a2c-n");
    starts_at(t, &session, &second, 2).await?;
    for (id, wish, variant) in [
        (movie, json!({ "quality": "360" }), "copy-a1-n"),
        (old, json!({}), "360-a1c-n"),
    ] {
        let plan = play(&session, id, wish).await?;
        assert_eq!(plan["variant"], variant);
        let at = starts_at(t, &session, &plan, 2).await?;
        let expected = plan["segments"][2].as_f64().context("start")?;
        assert!(
            (at - expected).abs() < 0.1,
            "{variant} starts at {at}, not {expected}"
        );
    }
    // Addresses can only name what a file holds.
    for bad in ["999-a1-n", "copy-a9-n", "copy-a1c-n", "..%2f..%2fblobs"] {
        assert_eq!(
            session
                .get(&format!(
                    "/api/v1/videos/items/{movie}/hls/{bad}/init.mp4?p={}",
                    uuid()
                ))
                .await?
                .status,
            404,
            "{bad}"
        );
    }

    // Subtitles from the file and from beside it, and pictures for scrubbing.
    let plan = play(&session, movie, json!({})).await?;
    let subtitles = plan["subtitles"].as_array().context("subtitles")?;
    assert_eq!(subtitles.len(), 2);
    for s in subtitles {
        let text = prepared(&session, s["url"].as_str().context("url")?)
            .await?
            .expect(200)?
            .text();
        assert!(
            text.starts_with("WEBVTT") && text.contains("We wait for the pilot."),
            "{text}"
        );
    }
    let previews = prepared(&session, &format!("/api/v1/videos/items/{movie}/previews"))
        .await?
        .expect(200)?
        .json()?;
    assert_eq!(previews["sheets"], 1, "{previews}");
    session
        .get(&format!("/api/v1/videos/items/{movie}/previews/0.jpg"))
        .await?
        .expect(200)?;

    // The theme two episodes share, wherever each one has it.
    let dir = t.temp("episodes")?;
    for (n, before) in [(1, 20), (2, 35)] {
        let file = dir.join(format!("{n}.mp4"));
        let noise = |seed: u32, length: u32| format!("anoisesrc=r=16000:a=0.3:s={seed}:d={length}");
        run_cmd(
            "ffmpeg",
            &[
                "-nostdin",
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=s=64x36:r=5",
                "-f",
                "lavfi",
                "-i",
                &noise(n, before),
                "-f",
                "lavfi",
                "-i",
                &noise(9, 20),
                "-f",
                "lavfi",
                "-i",
                &noise(n + 20, 100),
                "-filter_complex",
                "[1:a][2:a][3:a]concat=n=3:v=0:a=1[a]",
                "-map",
                "0:v",
                "-map",
                "[a]",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-c:a",
                "aac",
                "-shortest",
                &file.to_string_lossy(),
            ],
        )
        .await?;
        let name = format!("videos/series/Pilot Boat/Season 01/Pilot Boat - S01E0{n}.mp4");
        place(&session, &db, &mut placed, &name, std::fs::read(&file)?).await?;
    }
    indexed(&session, "videos", 8).await?;
    for (n, start) in [(1, 20.0), (2, 35.0)] {
        let name = format!("videos/series/Pilot Boat/Season 01/Pilot Boat - S01E0{n}.mp4");
        let url = format!("/api/v1/videos/items/{}/markers", placed[&name]);
        let found = prepared(&session, &url).await?.expect(200)?.json()?;
        let intro = &found["markers"][0];
        assert_eq!(intro["kind"], "intro", "{found}");
        for (field, expected) in [("start", start), ("end", start + 20.0)] {
            let at = intro[field].as_f64().context("time")?;
            assert!((at - expected).abs() < 2.0, "{field}: {found}");
        }
    }

    // ffmpeg dying between segments is made good.
    let slow = play(&session, old, json!({})).await?;
    let cache = instance.root().join("media-cache");
    let folders = |kind: &str| -> Vec<std::path::PathBuf> {
        std::fs::read_dir(cache.join(kind))
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .collect()
    };
    for stream in folders("streams") {
        std::fs::remove_dir_all(stream)?;
    }
    let _ = run_cmd(
        "pkill",
        &[
            "-9",
            "-P",
            &instance.pid().context("pid")?.to_string(),
            "ffmpeg",
        ],
    )
    .await;
    part(&session, &slow, "1.m4s").await?.expect(200)?;
    call(
        &session,
        "POST",
        &format!(
            "videos/playback/{}/stop",
            slow["playback"].as_str().context("playback")?
        ),
        json!({}),
    )
    .await?
    .expect(200)?;

    // Someone else's playback ends with the grant, at the next segment.
    let username = format!("viewer-{}", &uuid()[..8]);
    create_user(&session, &username, "Viewer", PASSWORD).await?;
    let other = login_as(&instance.base, &username, PASSWORD).await?;
    let grant = uuid();
    reducer(|done| {
        db.reducers.grant_access_then(
            grant.clone(),
            movie.clone(),
            username.clone(),
            "read".into(),
            1,
            done,
        )
    })
    .await?;
    let plan = play(&other, movie, json!({})).await?;
    part(&other, &plan, "0.m4s").await?.expect(200)?;
    reducer(|done| db.reducers.revoke_grant_then(grant.clone(), done)).await?;
    for name in ["0.m4s", "1.m4s", "index.m3u8", "init.mp4"] {
        assert_eq!(part(&other, &plan, name).await?.status, 404, "{name}");
    }
    assert_eq!(
        call(
            &other,
            "POST",
            &format!("videos/items/{movie}/play"),
            json!({ "browser": browser() })
        )
        .await?
        .status,
        404
    );

    // Nothing is left running.
    for n in 0.. {
        let left = run_cmd(
            "pgrep",
            &["-P", &instance.pid().context("pid")?.to_string(), "ffmpeg"],
        )
        .await
        .unwrap_or_default();
        if left.trim().is_empty() {
            break;
        }
        assert!(n < 60, "ffmpeg still runs: {left}");
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    db.disconnect();
    Ok(())
}
