//! Fixtures for Videos and Audio: a small library whose files ffmpeg makes, and what the media
//! suites do with it.

use super::photos_books_apps_support::{ffmpeg, png};
use dar_acceptance::prelude::*;
use dar_acceptance::session::Upload;
use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

/// Paths in Files to the IDs they were uploaded as.
pub type Placed = HashMap<String, String>;

pub struct Clips {
    pub movie: Vec<u8>,
    pub direct: Vec<u8>,
    pub old: Vec<u8>,
    pub episode: Vec<u8>,
    pub track: Vec<u8>,
    pub lossless: Vec<u8>,
    pub chapters: Vec<u8>,
    pub voice: Vec<u8>,
}

const SUBTITLES: &str = "1\n00:00:01,000 --> 00:00:04,000\nThe tide is early.\n\n2\n00:00:20,000 --> 00:00:23,000\nWe wait for the pilot.\n";
const LYRICS: &str = "[ar:Nadia Fixture]\n[00:01.00]Low fog over the harbour\n[00:03.00]Every halyard ringing\n[00:05.00]Warm light in the window\n";
const NFO: &str = "<?xml version=\"1.0\"?><movie><title>Tidewater</title><year>2019</year><plot>A pilot boat captain waits for one more ship.</plot><tagline>The sea keeps its own hours.</tagline><genre>Drama</genre><director>Ada Fixture</director><actor><name>Nadia Example</name><role>Captain</role></actor><uniqueid type=\"tmdb\">12345</uniqueid></movie>";
const CHAPTERS: &str = ";FFMETADATA1\ntitle=The Long Watch\nartist=Ishmael Fixture\nalbum=The Long Watch\ngenre=Audiobook\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=4000\ntitle=One\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=4000\nEND=8000\ntitle=Two\n";

pub async fn clips(dir: &Path) -> Result<Clips> {
    let at = |name: &str| dir.join(name).to_string_lossy().into_owned();
    std::fs::write(dir.join("subs.srt"), SUBTITLES)?;
    std::fs::write(dir.join("chapters.txt"), CHAPTERS)?;
    std::fs::write(dir.join("cover.png"), png(300, 300, [40, 90, 130]))?;
    let picture = "testsrc2=s=640x360:r=24000/1001";
    // A movie browsers cannot open: Matroska with AC-3, a second language and subtitles inside.
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        picture,
        "-f",
        "lavfi",
        "-i",
        "sine=440",
        "-f",
        "lavfi",
        "-i",
        "sine=880",
        "-i",
        &at("subs.srt"),
        "-t",
        "40",
        "-map",
        "0:v",
        "-map",
        "1:a",
        "-map",
        "2:a",
        "-map",
        "3:s",
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-pix_fmt",
        "yuv420p",
        "-bf",
        "2",
        "-g",
        "72",
        "-c:a:0",
        "ac3",
        "-c:a:1",
        "aac",
        "-c:s",
        "srt",
        "-metadata:s:a:0",
        "language=eng",
        "-metadata:s:a:1",
        "language=deu",
        "-metadata:s:s:0",
        "language=eng",
        &at("movie.mkv"),
    ])
    .await?;
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        picture,
        "-f",
        "lavfi",
        "-i",
        "sine=330",
        "-t",
        "30",
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-pix_fmt",
        "yuv420p",
        "-g",
        "48",
        "-c:a",
        "aac",
        "-movflags",
        "+faststart",
        &at("direct.mp4"),
    ])
    .await?;
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=s=352x288:r=25",
        "-f",
        "lavfi",
        "-i",
        "sine=330",
        "-t",
        "20",
        "-c:v",
        "mpeg4",
        "-c:a",
        "libmp3lame",
        &at("old.avi"),
    ])
    .await?;
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=s=320x180:r=25",
        "-f",
        "lavfi",
        "-i",
        "sine=520",
        "-t",
        "12",
        "-c:v",
        "libx264",
        "-preset",
        "ultrafast",
        "-pix_fmt",
        "yuv420p",
        "-g",
        "50",
        "-c:a",
        "aac",
        "-movflags",
        "+faststart",
        &at("episode.mp4"),
    ])
    .await?;
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "sine=440",
        "-t",
        "8",
        "-c:a",
        "libmp3lame",
        &at("track.mp3"),
    ])
    .await?;
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "sine=660",
        "-i",
        &at("cover.png"),
        "-t",
        "8",
        "-map",
        "0:a",
        "-map",
        "1:v",
        "-c:a",
        "flac",
        "-c:v",
        "png",
        "-disposition:v",
        "attached_pic",
        &at("lossless.flac"),
    ])
    .await?;
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "sine=200",
        "-i",
        &at("chapters.txt"),
        "-t",
        "8",
        "-map",
        "0:a",
        "-map_metadata",
        "1",
        "-c:a",
        "aac",
        "-f",
        "ipod",
        &at("book.m4b"),
    ])
    .await?;
    // ALAC plays in no browser but Safari, so Dar converts it.
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "sine=300",
        "-t",
        "6",
        "-c:a",
        "alac",
        &at("voice.m4a"),
    ])
    .await?;
    let read = |name: &str| std::fs::read(dir.join(name));
    Ok(Clips {
        movie: read("movie.mkv")?,
        direct: read("direct.mp4")?,
        old: read("old.avi")?,
        episode: read("episode.mp4")?,
        track: read("track.mp3")?,
        lossless: read("lossless.flac")?,
        chapters: read("book.m4b")?,
        voice: read("voice.m4a")?,
    })
}

/// The same sound with other tags, as a file of its own.
pub async fn tagged(dir: &Path, sound: &[u8], ext: &str, tags: &[(&str, &str)]) -> Result<Vec<u8>> {
    let (from, to) = (
        dir.join(format!("in.{ext}")),
        dir.join(format!("out.{ext}")),
    );
    std::fs::write(&from, sound)?;
    let pairs: Vec<String> = tags.iter().map(|(k, v)| format!("{k}={v}")).collect();
    let (from, to_text) = (from.to_string_lossy(), to.to_string_lossy());
    let mut args = vec!["-i", &from, "-map", "0", "-c", "copy"];
    for p in &pairs {
        args.extend(["-metadata", p]);
    }
    args.push(&to_text);
    ffmpeg(&args).await?;
    Ok(std::fs::read(&to)?)
}

/// Uploads to a path in Files, making the folders on the way.
pub async fn place(
    session: &Session,
    db: &dar_acceptance::live::Live,
    placed: &mut Placed,
    path: &str,
    data: impl AsRef<[u8]>,
) -> Result<String> {
    let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
    let mut parent = String::new();
    let mut so_far = String::new();
    for part in folder.split('/').filter(|p| !p.is_empty()) {
        so_far = if so_far.is_empty() {
            part.to_owned()
        } else {
            format!("{so_far}/{part}")
        };
        if let Some(id) = placed.get(&so_far) {
            parent = id.clone();
            continue;
        }
        let id = uuid();
        reducer(|done| {
            db.reducers
                .create_folder_then(id.clone(), parent.clone(), part.into(), done)
        })
        .await?;
        placed.insert(so_far.clone(), id.clone());
        parent = id;
    }
    let file = upload_with(
        session,
        name,
        data,
        Upload {
            parent_id: &parent,
            media_type: "application/octet-stream",
            ..Upload::default()
        },
    )
    .await?;
    placed.insert(path.into(), file.file_id.clone());
    Ok(file.file_id)
}

pub async fn call(session: &Session, method: &str, path: &str, body: Value) -> Result<Reply> {
    session
        .send_json(method, &format!("/api/v1/{path}"), &body)
        .await
}

pub async fn read(session: &Session, path: &str) -> Result<Value> {
    let reply = session.get(&format!("/api/v1/{path}")).await?;
    ensure!(
        reply.status == 200,
        "{path}: {} {}",
        reply.status,
        reply.text()
    );
    reply.json()
}

/// Waits until an app has indexed `files` files.
pub async fn indexed(session: &Session, app: &str, files: u64) -> Result<Value> {
    let mut last = json!(null);
    for _ in 0..160 {
        last = read(session, &format!("{app}/overview")).await?;
        if last["files"] == json!(files) && last["indexing"] == json!(false) {
            return Ok(last);
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    bail!("{app} never held {files} files: {last}")
}

/// Asks again while the server prepares something.
pub async fn prepared(session: &Session, path: &str) -> Result<Reply> {
    for _ in 0..60 {
        let reply = session.get(path).await?;
        if reply.status != 202 {
            return Ok(reply);
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    bail!("{path} was never ready")
}

pub async fn library(
    dir: &Path,
    session: &Session,
    db: &dar_acceptance::live::Live,
) -> Result<(Placed, Clips)> {
    let made = clips(dir).await?;
    let mut p = Placed::new();
    let poster = png(200, 300, [30, 60, 90]);
    let movie = "videos/movies/Tidewater (2019)";
    place(
        session,
        db,
        &mut p,
        &format!("{movie}/Tidewater (2019).mkv"),
        &made.movie,
    )
    .await?;
    place(
        session,
        db,
        &mut p,
        &format!("{movie}/Tidewater (2019).de.srt"),
        SUBTITLES,
    )
    .await?;
    place(session, db, &mut p, &format!("{movie}/poster.png"), &poster).await?;
    place(session, db, &mut p, &format!("{movie}/movie.nfo"), NFO).await?;
    place(
        session,
        db,
        &mut p,
        "videos/movies/Paper.Lanterns.2021.1080p.WEB-DL.x264-GRP.mp4",
        &made.direct,
    )
    .await?;
    place(
        session,
        db,
        &mut p,
        "videos/movies/Old Reel (1998).avi",
        &made.old,
    )
    .await?;
    let show = "videos/series/Harbor Lights (2020)";
    for (n, title) in [(1, "First Fog"), (2, "Second Bell")] {
        let name = format!("{show}/Season 01/Harbor Lights - S01E0{n} - {title}.mp4");
        place(session, db, &mut p, &name, &made.episode).await?;
    }
    place(
        session,
        db,
        &mut p,
        "videos/home/2024/garden.mp4",
        &made.episode,
    )
    .await?;
    for (n, title) in [(1, "Low Fog"), (2, "Halyards"), (3, "Warm Light")] {
        let number = n.to_string();
        let tags = [
            ("title", title),
            ("artist", "Nadia Fixture"),
            ("album_artist", "Nadia Fixture"),
            ("album", "Harbour Songs"),
            ("track", &number),
            ("date", "2018"),
            ("genre", "Folk"),
        ];
        let (sound, ext) = if n == 1 {
            (&made.lossless, "flac")
        } else {
            (&made.track, "mp3")
        };
        let data = tagged(dir, sound, ext, &tags).await?;
        let name = format!("audio/music/Nadia Fixture/Harbour Songs/0{n} {title}.{ext}");
        place(session, db, &mut p, &name, data).await?;
    }
    place(
        session,
        db,
        &mut p,
        "audio/music/Nadia Fixture/Harbour Songs/01 Low Fog.lrc",
        LYRICS,
    )
    .await?;
    place(
        session,
        db,
        &mut p,
        "audio/audiobooks/Ishmael Fixture/The Long Watch/The Long Watch.m4b",
        &made.chapters,
    )
    .await?;
    place(
        session,
        db,
        &mut p,
        "audio/recordings/meeting.m4a",
        &made.voice,
    )
    .await?;
    Ok((p, made))
}
