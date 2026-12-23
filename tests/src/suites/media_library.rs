//! Videos and Audio libraries: what is read from files, names, tags and sidecars, corrections,
//! progress, lists, sharing, the Locked folder, the admin toggle, search and backups.

use super::media_support::{call, indexed, library, place, prepared, read};
use super::photos_books_apps_support::create_user;
use dar_acceptance::prelude::*;
use std::time::Duration;

pub const SUITE: Suite = Suite {
    name: "media-library",
    cases: &[
        case!(libraries_are_read, 240),
        case!(progress_lists_and_corrections, 120),
        case!(access_is_checked_every_time, 120),
        case!(folders_toggles_and_backups, 120),
    ],
};

fn named<'a>(list: &'a Value, key: &str, name: &str) -> Result<&'a Value> {
    list.as_array()
        .and_then(|l| l.iter().find(|i| i[key] == name))
        .ok_or_else(|| Error::new(format!("no {name} in {list}")))
}

async fn title(session: &Session, app: &str, kind: &str, name: &str) -> Result<Value> {
    let list = read(session, &format!("{app}/titles?kind={kind}")).await?;
    let id = named(&list["items"], "name", name)?["id"]
        .as_str()
        .context("id")?
        .to_owned();
    read(session, &format!("{app}/titles/{id}")).await
}

pub async fn libraries_are_read(t: &Ctx) -> Result<()> {
    let instance = t.fixture().await?;
    let session = login(&instance.base).await?;
    let db = session.connect().await?;
    let (_, _) = library(&t.temp("media")?, &session, &db).await?;
    let mut extra = std::collections::HashMap::new();
    // A playlist that names another file is not a video, whatever its name says.
    place(
        &session,
        &db,
        &mut extra,
        "evil.mp4",
        "#EXTM3U\n#EXTINF:5,\nfile:///etc/hostname\n",
    )
    .await?;

    let videos = indexed(&session, "videos", 6).await?;
    assert_eq!(
        videos["counts"],
        json!({ "movies": 3, "series": 2, "home": 1 })
    );
    assert_eq!(videos["titles"], json!({ "movie": 3, "series": 1 }));
    let audio = indexed(&session, "audio", 5).await?;
    assert_eq!(
        audio["counts"],
        json!({ "music": 3, "audiobooks": 1, "recordings": 1, "podcasts": 0 })
    );

    // The .nfo beside a movie wins over its name.
    let movie = title(&session, "videos", "movie", "Tidewater").await?;
    assert_eq!(movie["year"], 2019);
    assert_eq!(
        movie["overview"],
        "A pilot boat captain waits for one more ship."
    );
    assert_eq!(
        movie["cast"][0],
        json!({ "name": "Nadia Example", "role": "Captain" })
    );
    assert_eq!(movie["files"][0]["height"], 360);
    let id = movie["fileId"].as_str().context("file")?;
    let item = read(&session, &format!("videos/items/{id}")).await?;
    assert_eq!(item["facts"]["container"], "matroska");
    assert_eq!(item["facts"]["audio"].as_array().map(Vec::len), Some(2));
    assert_eq!(item["identity"]["subtitles"][0]["language"], "de");
    let art = session
        .get(movie["art"].as_str().context("art")?)
        .await?
        .expect(200)?;
    assert_eq!(art.header("content-type"), Some("image/webp"));
    assert_eq!(&art.body[8..12], b"WEBP");
    // Without a poster, a frame of the video stands in.
    let release = title(&session, "videos", "movie", "Paper Lanterns").await?;
    assert_eq!(
        (release["year"].as_u64(), release["matched"].as_str()),
        (Some(2021), Some("name"))
    );
    session
        .get(&format!(
            "{}&size=small",
            release["art"].as_str().context("art")?
        ))
        .await?
        .expect(200)?;

    let show = title(&session, "videos", "series", "Harbor Lights").await?;
    let names: Vec<_> = show["files"]
        .as_array()
        .context("files")?
        .iter()
        .map(|f| f["title"].clone())
        .collect();
    assert_eq!(names, [json!("First Fog"), json!("Second Bell")]);
    let home = read(&session, "videos/files?section=home").await?;
    assert_eq!(
        (&home["items"][0]["title"], &home["folders"]),
        (&json!("garden"), &json!({ "2024": 1 }))
    );

    let album = title(&session, "audio", "album", "Harbour Songs").await?;
    assert_eq!(
        (&album["artist"], &album["year"], &album["genres"]),
        (&json!("Nadia Fixture"), &json!(2018), &json!(["Folk"]))
    );
    assert_eq!(album["files"].as_array().map(Vec::len), Some(3));
    let first = album["files"][0]["id"].as_str().context("id")?.to_owned();
    // The picture inside the first file is the album's.
    session
        .get(album["art"].as_str().context("art")?)
        .await?
        .expect(200)?;
    let lyrics = read(&session, &format!("audio/items/{first}/lyrics")).await?;
    assert_eq!(
        (&lyrics["synced"], &lyrics["lines"][1]),
        (
            &json!(true),
            &json!({ "time": 3.0, "text": "Every halyard ringing" })
        )
    );
    let book = title(&session, "audio", "audiobook", "The Long Watch").await?;
    let chapters = read(
        &session,
        &format!(
            "audio/items/{}",
            book["files"][0]["id"].as_str().context("id")?
        ),
    )
    .await?;
    assert_eq!(chapters["facts"]["chapters"][1]["title"], "Two");

    // Sound: the file itself, or AAC for what browsers do not play.
    let direct = session
        .request("GET", &format!("/api/v1/audio/items/{first}/sound"))
        .header("range", "bytes=0-3")
        .send()
        .await?;
    assert_eq!(direct.status().as_u16(), 206);
    assert_eq!(&direct.bytes().await?[..], b"fLaC");
    let recording = read(&session, "audio/files?section=recordings").await?;
    let voice = recording["items"][0]["id"].as_str().context("id")?;
    let converted = prepared(&session, &format!("/api/v1/audio/items/{voice}/sound"))
        .await?
        .expect(200)?;
    assert_eq!(converted.header("content-type"), Some("audio/mp4"));

    let artists = read(&session, "audio/artists").await?;
    assert_eq!(
        (&artists["items"][0]["name"], &artists["items"][0]["tracks"]),
        (&json!("Nadia Fixture"), &json!(3))
    );
    assert_eq!(
        read(&session, "audio/tracks?query=halyards").await?["total"],
        1
    );
    let queue = read(
        &session,
        &format!(
            "audio/queue?source=title:{}",
            album["id"].as_str().context("id")?
        ),
    )
    .await?;
    assert_eq!(queue["items"].as_array().map(Vec::len), Some(3));
    let found = session.get_json("/api/v1/search?q=tidewater").await?;
    assert!(found.to_string().contains("/videos?title="), "{found}");

    // The playlist in disguise goes in a movie folder now, and stays unreadable.
    let movies = read(&session, "videos/overview").await?["folders"][0]["id"]
        .as_str()
        .context("folder")?
        .to_owned();
    let evil = extra["evil.mp4"].clone();
    reducer(|done| {
        db.reducers
            .move_entry_then(evil.clone(), movies.clone(), 1, None, done)
    })
    .await?;
    indexed(&session, "videos", 7).await?;
    let evil = read(&session, &format!("videos/items/{evil}")).await?;
    assert_eq!(
        (&evil["error"], &evil["facts"]),
        (&json!("unreadable"), &json!({}))
    );
    // Photos does not show what Videos holds.
    let photos = session.get_json("/api/v1/photos/assets").await?;
    assert_eq!(
        photos["items"].as_array().map(Vec::len),
        Some(0),
        "{photos}"
    );
    db.disconnect();
    Ok(())
}

pub async fn progress_lists_and_corrections(t: &Ctx) -> Result<()> {
    let instance = t.fixture().await?;
    let session = login(&instance.base).await?;
    let movie = title(&session, "videos", "movie", "Tidewater").await?;
    let (movie_id, file) = (
        movie["id"].as_str().context("id")?,
        movie["fileId"].as_str().context("file")?,
    );
    let put = |file: &str, body: Value| {
        let (session, path) = (session.clone(), format!("videos/items/{file}/state"));
        async move {
            call(&session, "PUT", &path, body)
                .await?
                .expect(200)?
                .json()
        }
    };
    let now = chrono::Utc::now().timestamp_millis() as f64;
    assert_eq!(
        put(
            file,
            json!({ "position": 21.5, "duration": 40, "at": now, "device": "Test" })
        )
        .await?["saved"],
        true
    );
    // A second device that reports an older moment changes nothing.
    assert_eq!(
        put(
            file,
            json!({ "position": 3, "duration": 40, "at": now - 60_000.0 })
        )
        .await?["saved"],
        false
    );
    let overview = read(&session, "videos/overview").await?;
    assert_eq!(overview["continue"][0]["item"]["state"]["position"], 21.5);
    // The end counts as watched, and leads to the next episode.
    let show = title(&session, "videos", "series", "Harbor Lights").await?;
    let first = show["files"][0]["id"].as_str().context("id")?;
    let done = put(first, json!({ "position": 11.5, "duration": 12 })).await?;
    assert_eq!(
        (&done["state"]["finished"], &done["state"]["position"]),
        (&json!(true), &json!(0))
    );
    let overview = read(&session, "videos/overview").await?;
    assert_eq!(overview["next"][0]["item"]["title"], "Second Bell");
    let all = json!({ "titleId": show["id"], "season": 1, "watched": true });
    call(&session, "POST", "videos/watched", all)
        .await?
        .expect(200)?;
    assert_eq!(
        read(&session, "videos/titles?kind=series&filter=watched").await?["total"],
        1
    );

    call(
        &session,
        "POST",
        "videos/watchlist",
        json!({ "titleId": movie_id, "listed": true }),
    )
    .await?
    .expect(200)?;
    let lists = read(&session, "videos/lists").await?;
    assert_eq!(
        (&lists["lists"][0]["kind"], &lists["lists"][0]["count"]),
        (&json!("watchlist"), &json!(1))
    );

    // Playlists keep an order of their own.
    let album = title(&session, "audio", "album", "Harbour Songs").await?;
    let ids: Vec<Value> = album["files"]
        .as_array()
        .context("files")?
        .iter()
        .map(|f| f["id"].clone())
        .collect();
    let list = call(
        &session,
        "POST",
        "audio/lists",
        json!({ "name": "Evening", "ids": ids }),
    )
    .await?
    .expect(200)?
    .json()?;
    let path = format!("audio/lists/{}", list["id"].as_str().context("id")?);
    let rows = &list["items"];
    call(
        &session,
        "POST",
        &format!("{path}/move"),
        json!({ "rowId": rows[2]["rowId"], "before": rows[0]["rowId"] }),
    )
    .await?
    .expect(200)?;
    let moved = read(&session, &path).await?;
    assert_eq!(
        (&moved["items"][0]["title"], &moved["items"][1]["title"]),
        (&json!("Warm Light"), &json!("Low Fog"))
    );
    assert_eq!(
        call(
            &session,
            "PUT",
            &path,
            json!({ "name": "Night", "revision": 1 })
        )
        .await?
        .status,
        409
    );
    let revision = moved["revision"].clone();
    call(
        &session,
        "PUT",
        &path,
        json!({ "name": "Night", "revision": revision }),
    )
    .await?
    .expect(200)?;

    // A correction stays, and says which fields it holds.
    let edited = call(
        &session,
        "PATCH",
        &format!("videos/titles/{movie_id}"),
        json!({ "revision": movie["revision"], "fields": { "overview": "Mine." } }),
    )
    .await?
    .expect(200)?
    .json()?;
    assert_eq!(edited["overview"], "Mine.");
    assert_eq!(edited["locked"], json!(["overview"]));
    let stale = json!({ "revision": movie["revision"], "fields": { "overview": "Late." } });
    assert_eq!(
        call(
            &session,
            "PATCH",
            &format!("videos/titles/{movie_id}"),
            stale
        )
        .await?
        .status,
        409
    );

    // Tags: corrected in Dar, then written into the file as a new version of it.
    let halyards = ids[1].as_str().context("id")?;
    call(
        &session,
        "PATCH",
        "audio/tags",
        json!({ "ids": [halyards], "tags": { "title": "Halyards Ringing" } }),
    )
    .await?
    .expect(200)?;
    let shown = call(&session, "POST", "audio/tags", json!({ "ids": ids }))
        .await?
        .expect(200)?
        .json()?;
    assert_eq!(
        (
            &shown["tags"]["title"],
            &shown["tags"]["album"],
            &shown["edited"]
        ),
        (&json!(null), &json!("Harbour Songs"), &json!(true))
    );
    let before = read(&session, &format!("audio/items/{halyards}")).await?;
    call(
        &session,
        "POST",
        &format!("audio/items/{halyards}/writeTags"),
        json!({}),
    )
    .await?
    .expect(200)?;
    for n in 0.. {
        let after = read(&session, &format!("audio/items/{halyards}")).await?;
        if after["blobId"] != before["blobId"]
            && after["facts"]["tags"].is_null()
            && after["title"] == "Halyards Ringing"
        {
            break;
        }
        assert!(n < 40, "the new version was never read: {after}");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    call(
        &session,
        "POST",
        "audio/resetEdits",
        json!({ "ids": [halyards] }),
    )
    .await?
    .expect(200)?;
    for n in 0.. {
        let after = read(&session, &format!("audio/items/{halyards}")).await?;
        if after["title"] == "Halyards Ringing" && after["edited"] == json!(false) {
            break;
        }
        assert!(n < 40, "the file does not hold its new title: {after}");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    Ok(())
}

pub async fn access_is_checked_every_time(t: &Ctx) -> Result<()> {
    let instance = t.fixture().await?;
    let session = login(&instance.base).await?;
    let db = session.connect().await?;
    let username = format!("viewer-{}", &uuid()[..8]);
    create_user(&session, &username, "Viewer", PASSWORD).await?;
    let other = login_as(&instance.base, &username, PASSWORD).await?;
    let movie = title(&session, "videos", "movie", "Tidewater").await?;
    let (id, file) = (
        movie["id"].as_str().context("id")?,
        movie["fileId"].as_str().context("file")?,
    );
    assert_eq!(read(&other, "videos/titles?kind=movie").await?["total"], 0);
    for path in [
        format!("titles/{id}"),
        format!("titles/{id}/art"),
        format!("items/{file}"),
        format!("items/{file}/file"),
        format!("items/{file}/previews"),
    ] {
        assert_eq!(
            other.get(&format!("/api/v1/videos/{path}")).await?.status,
            404,
            "{path}"
        );
    }

    // Shared: visible with the viewer's own progress, and not theirs to correct.
    let grant = uuid();
    reducer(|done| {
        db.reducers.grant_access_then(
            grant.clone(),
            file.into(),
            username.clone(),
            "read".into(),
            1,
            done,
        )
    })
    .await?;
    let overview = read(&other, "videos/overview").await?;
    assert_eq!(
        (&overview["files"], &overview["libraries"][0]["sections"]),
        (&json!(0), &json!(["movies"]))
    );
    let owner = overview["libraries"][0]["id"].as_str().context("owner")?;
    let shared = read(&other, &format!("videos/titles?kind=movie&library={owner}")).await?;
    assert_eq!(
        (&shared["total"], &shared["items"][0]["state"]),
        (&json!(1), &json!(null))
    );
    call(
        &other,
        "PUT",
        &format!("videos/items/{file}/state"),
        json!({ "position": 9, "duration": 40 }),
    )
    .await?
    .expect(200)?;
    assert_eq!(
        read(&session, &format!("videos/items/{file}")).await?["state"]["position"],
        21.5
    );
    let edit =
        json!({ "revision": shared["items"][0]["revision"], "fields": { "name": "Not yours" } });
    assert_eq!(
        call(&other, "PATCH", &format!("videos/titles/{id}"), edit)
            .await?
            .status,
        403
    );
    let path = format!("/api/v1/videos/items/{file}/file");
    let seen = other.get(&path).await?.expect(200)?;
    reducer(|done| db.reducers.revoke_grant_then(grant.clone(), done)).await?;
    let again = other
        .request("GET", &path)
        .header("if-none-match", seen.header("etag").context("etag")?)
        .send()
        .await?;
    assert_eq!(
        again.status().as_u16(),
        404,
        "a cached copy gives no rights"
    );

    // What moves into the Locked folder leaves the library, even while it is unlocked.
    let old = title(&session, "videos", "movie", "Old Reel").await?;
    let old_file = old["fileId"].as_str().context("file")?.to_owned();
    let unlocked = session
        .post(
            "/api/v1/files/locked/unlock",
            &json!({ "password": PASSWORD }),
        )
        .await?;
    assert_eq!(unlocked.status, 200, "{}", unlocked.text());
    let locked = unlocked.json()?["folderId"]
        .as_str()
        .context("folderId")?
        .to_owned();
    reducer(|done| {
        db.reducers
            .move_entry_then(old_file.clone(), locked.clone(), 1, None, done)
    })
    .await?;
    for n in 0.. {
        let gone = session
            .get(&format!("/api/v1/videos/items/{old_file}"))
            .await?
            .status
            == 404;
        if gone
            && session
                .get(&format!(
                    "/api/v1/videos/titles/{}",
                    old["id"].as_str().context("id")?
                ))
                .await?
                .status
                == 404
        {
            break;
        }
        assert!(n < 40, "a locked video is still listed");
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert_eq!(
        session
            .get(&format!("/api/v1/videos/items/{old_file}/file"))
            .await?
            .status,
        404
    );
    db.disconnect();
    Ok(())
}

pub async fn folders_toggles_and_backups(t: &Ctx) -> Result<()> {
    let instance = t.fixture().await?;
    let session = login(&instance.base).await?;
    // Another folder setting reads that folder instead.
    let put = |folder: &str| {
        let (session, folder) = (session.clone(), folder.to_owned());
        async move {
            let revision = session.get_json("/api/v1/pim/preferences").await?["revision"]
                .as_u64()
                .unwrap_or(0);
            let reply = session
                .request("PUT", "/api/v1/pim/preferences")
                .header("if-match", format!("\"preferences:{revision}\""))
                .json(&json!({ "revision": revision, "videosHomeFolder": folder }))
                .send()
                .await?;
            Reply::from(reply).await
        }
    };
    assert_eq!(put("../up").await?.status, 400);
    // What the other cases changed is indexed first.
    let mut before = json!({ "indexing": true });
    while before["indexing"] == true {
        tokio::time::sleep(Duration::from_millis(250)).await;
        before = read(&session, "videos/overview").await?;
    }
    let before = before["files"].as_u64().context("files")?;
    put("elsewhere").await?.expect(200)?;
    indexed(&session, "videos", before - 1).await?;
    put("videos/home").await?.expect(200)?;
    indexed(&session, "videos", before).await?;

    let toggle = |enabled: bool| {
        let session = session.clone();
        async move {
            let state = session.get_json("/api/v1/admin/installedApps").await?;
            let revision = state["revision"].as_u64().context("revision")?;
            session
                .request("PUT", "/api/v1/admin/installedApps")
                .header("if-match", format!("\"apps:{revision}\""))
                .json(&json!({ "id": "videos", "enabled": enabled, "revision": revision }))
                .send()
                .await?
                .error_for_status()?;
            Ok::<_, Error>(())
        }
    };
    toggle(false).await?;
    assert_eq!(session.get("/api/v1/videos/overview").await?.status, 404);
    assert_eq!(session.get("/api/v1/audio/overview").await?.status, 200);
    toggle(true).await?;
    assert_eq!(
        read(&session, "videos/overview").await?["files"],
        json!(before)
    );

    let service = instance.database()?;
    let pin = uuid();
    let snapshot = service.call("service_backup", json!([pin])).await;
    let _ = service.call("service_release_backup", json!([pin])).await;
    let snapshot = snapshot?;
    assert_eq!(snapshot["format"], support::BACKUP_FORMAT);
    assert!(
        snapshot["media"]["states"]
            .as_array()
            .is_some_and(|s| !s.is_empty()),
        "{}",
        snapshot["media"]
    );
    Ok(())
}
