//! Descriptions and pictures from TMDB and MusicBrainz, against stand-ins for both: what is asked,
//! what is filled in, what stays the owner's, Fix match, and that nothing is asked when it is off.

use super::media_support::{call, clips, indexed, place, read, tagged};
use super::photos_books_apps_support::{png, setup_admin_as};
use axum::Router;
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::IntoResponse;
use dar_acceptance::prelude::*;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const SUITE: Suite = Suite {
    name: "media-online",
    cases: &[case!(titles_are_described, 180)],
};

const ALBUM: &str = "11111111-2222-4333-8444-555555555555";

/// Answers as the two services do, for the few things in the library.
fn answer(path: &str, query: &str) -> Option<Value> {
    let movie = |id: u32, title: &str, date: &str| json!({ "id": id, "title": title, "release_date": date, "overview": format!("Online: {title}."), "poster_path": format!("/p{id}.jpg") });
    Some(match path {
        "/3/search/movie" if query.contains("Old") => {
            json!({ "results": [movie(50, "Old Reel", "1998-05-01"), movie(51, "Old Reel Two", "2001-05-01")] })
        }
        "/3/search/movie" => json!({ "results": [] }),
        "/3/movie/50" | "/3/movie/51" => {
            let mut v = if path.ends_with("50") {
                movie(50, "Old Reel", "1998-05-01")
            } else {
                movie(51, "Old Reel Two", "2001-05-01")
            };
            v["genres"] = json!([{ "name": "Documentary" }]);
            v["credits"] =
                json!({ "cast": [{ "name": "Bo Online", "character": "Self" }], "crew": [] });
            v
        }
        "/3/search/tv" => {
            json!({ "results": [{ "id": 70, "name": "Harbor Lights", "first_air_date": "2020-01-01" }] })
        }
        "/3/tv/70" => {
            json!({ "id": 70, "name": "Harbor Lights", "first_air_date": "2020-01-01", "overview": "A ferry town.", "seasons": [{ "season_number": 1, "name": "One", "poster_path": "/s1.jpg" }] })
        }
        "/3/tv/70/season/1" => {
            json!({ "episodes": [{ "episode_number": 1, "name": "The First Fog", "overview": "It rolls in.", "still_path": "/e1.jpg", "air_date": "2020-01-02" }] })
        }
        "/ws/2/release-group/" => {
            json!({ "release-groups": [{ "id": ALBUM, "title": "Harbour Songs", "first-release-date": "2018-04-06", "artist-credit": [{ "name": "Nadia Fixture" }] }] })
        }
        _ => return None,
    })
}

type Asked = Arc<Mutex<Vec<(String, String)>>>;

async fn service(asked: Asked) -> Result<String> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}", listener.local_addr()?);
    let app = Router::new().fallback(move |uri: Uri, headers: HeaderMap| {
        let asked = asked.clone();
        async move {
            let agent = headers
                .get("user-agent")
                .and_then(|a| a.to_str().ok())
                .unwrap_or_default()
                .to_owned();
            asked.lock().unwrap().push((uri.to_string(), agent));
            let path = uri.path();
            if path.starts_with("/t/p/") || path.starts_with("/release-group/") {
                return ([("content-type", "image/jpeg")], png(20, 30, [200, 10, 10]))
                    .into_response();
            }
            match answer(path, uri.query().unwrap_or_default()) {
                Some(v) => axum::Json(v).into_response(),
                None => StatusCode::NOT_FOUND.into_response(),
            }
        }
    });
    tokio::spawn(async move { axum::serve(listener, app).await });
    Ok(base)
}

async fn title(session: &Session, app: &str, kind: &str, name: &str) -> Result<Value> {
    let list = read(session, &format!("{app}/titles?kind={kind}")).await?;
    let id = list["items"]
        .as_array()
        .and_then(|l| l.iter().find(|i| i["name"] == name))
        .and_then(|i| i["id"].as_str())
        .ok_or_else(|| Error::new(format!("no {name} in {list}")))?;
    read(session, &format!("{app}/titles/{id}")).await
}

pub async fn titles_are_described(t: &Ctx) -> Result<()> {
    let asked: Asked = Arc::default();
    let base = service(asked.clone()).await?;
    let root = t.temp("online")?;
    let key = root.join("tmdb-key");
    std::fs::write(&key, "fixture-key\n")?;
    let instance = Instance::isolated(
        &root,
        "media-online",
        InstanceConfig {
            env: vec![
                ("DAR_MEDIA_TMDB_KEY_FILE".into(), key.display().to_string()),
                (
                    "DAR_MEDIA_MUSICBRAINZ_CONTACT".into(),
                    "https://operator.example".into(),
                ),
                ("DAR_MEDIA_ONLINE_BASE".into(), base),
            ],
            ..InstanceConfig::default()
        },
        true,
    )
    .await?;
    setup_admin_as(&instance.base, "Admin").await?;
    let session = login(&instance.base).await?;
    let db = session.connect().await?;
    let dir = t.temp("media")?;
    let made = clips(&dir).await?;
    let mut p = HashMap::new();
    place(
        &session,
        &db,
        &mut p,
        "videos/movies/Old Reel (1998).avi",
        &made.old,
    )
    .await?;
    place(
        &session,
        &db,
        &mut p,
        "videos/movies/Unknown Thing (2003)/Unknown Thing (2003).mp4",
        &made.episode,
    )
    .await?;
    place(
        &session,
        &db,
        &mut p,
        "videos/series/Harbor Lights/Season 01/Harbor Lights S01E01 First Fog.mp4",
        &made.episode,
    )
    .await?;
    let tags = [
        ("title", "Halyards"),
        ("artist", "Nadia Fixture"),
        ("album_artist", "Nadia Fixture"),
        ("album", "Harbour Songs"),
        ("track", "1"),
    ];
    let song = tagged(&dir, &made.track, "mp3", &tags).await?;
    place(
        &session,
        &db,
        &mut p,
        "audio/music/Nadia Fixture/Harbour Songs/01 Halyards.mp3",
        song,
    )
    .await?;
    indexed(&session, "videos", 3).await?;
    indexed(&session, "audio", 1).await?;
    assert_eq!(
        read(&session, "videos/overview").await?["online"],
        json!({ "video": true, "music": true })
    );

    let mut found = json!(null);
    for n in 0.. {
        found = title(&session, "videos", "series", "Harbor Lights").await?;
        let album = title(&session, "audio", "album", "Harbour Songs").await?;
        if found["overview"] == "A ferry town." && album["year"] == 2018 {
            break;
        }
        assert!(n < 80, "never looked up: {found} {album}");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert_eq!(
        (&found["files"][0]["title"], &found["files"][0]["overview"]),
        (&json!("The First Fog"), &json!("It rolls in."))
    );
    let id = found["id"].as_str().context("id")?;
    session
        .get(&format!("/api/v1/videos/titles/{id}/seasons/1?size=small"))
        .await?
        .expect(200)?;
    let movie = title(&session, "videos", "movie", "Old Reel").await?;
    assert_eq!(
        (&movie["overview"], &movie["matched"], &movie["genres"]),
        (
            &json!("Online: Old Reel."),
            &json!("online"),
            &json!(["Documentary"])
        )
    );
    assert_eq!(movie["cast"][0]["name"], "Bo Online");
    let art = movie["art"].as_str().context("art")?;
    session.get(art).await?.expect(200)?;
    session.get(art).await?.expect(200)?;
    let album = title(&session, "audio", "album", "Harbour Songs").await?;
    session
        .get(album["art"].as_str().context("art")?)
        .await?
        .expect(200)?;
    let unknown = title(&session, "videos", "movie", "Unknown Thing").await?;
    assert_eq!(
        (&unknown["online"], &unknown["matched"]),
        (&json!("missing"), &json!("name"))
    );

    // Fix match: search, choose, and the whole description follows. An edited field stays.
    let edit = json!({ "revision": unknown["revision"], "fields": { "tagline": "Mine." } });
    let id = unknown["id"].as_str().context("id")?;
    call(&session, "PATCH", &format!("videos/titles/{id}"), edit)
        .await?
        .expect(200)?;
    let answers = read(&session, "videos/search?kind=movie&query=Old").await?;
    let chosen = &answers["items"][1];
    session
        .get(chosen["art"].as_str().context("poster")?)
        .await?
        .expect(200)?;
    let body = json!({ "titleId": id, "kind": "movie", "name": chosen["name"], "year": chosen["year"], "info": chosen["info"] });
    call(&session, "POST", "videos/identify", body)
        .await?
        .expect(200)?;
    let fixed = title(&session, "videos", "movie", "Old Reel Two").await?;
    assert_eq!(
        (&fixed["id"], &fixed["matched"], &fixed["year"]),
        (&json!(id), &json!("manual"), &json!(2001))
    );
    assert_eq!(
        (&fixed["cast"][0]["name"], &fixed["tagline"]),
        (&json!("Bo Online"), &json!("Mine."))
    );

    let asked = asked.lock().unwrap().clone();
    let pictures = asked
        .iter()
        .filter(|(u, _)| u == "/t/p/w500/p50.jpg")
        .count();
    assert_eq!(pictures, 1, "a picture is fetched once: {asked:?}");
    let brainz: Vec<_> = asked
        .iter()
        .filter(|(u, _)| u.starts_with("/ws/2/"))
        .collect();
    assert!(
        brainz.len() == 1 && brainz[0].1.contains("operator.example"),
        "{brainz:?}"
    );
    // Nobody's name goes out, and no name of a file.
    assert!(
        !asked
            .iter()
            .any(|(u, _)| u.contains("admin") || u.contains(".avi")),
        "{asked:?}"
    );
    db.disconnect();
    instance.close().await;
    Ok(())
}
