//! The media index on the in-process datastore.

use serde_json::{Value, json};
use spacetimedb::test_utils::TestContext;
use spacetimedb::{ReducerContext, Table};

use super::*;
use crate::files::key;
use crate::tests::{call, setup, tx};

const OWNER: &str = "11111111-1111-4111-8111-111111111111";
const OTHER: &str = "33333333-3333-4333-8333-333333333333";

fn session(user: &str) -> String {
    format!("{}2222222-2222-4222-8222-222222222222", &user[..1])
}

/// Two accounts, each with a browser session.
fn accounts() -> TestContext {
    let test = setup();
    for (id, name) in [(OWNER, "amina"), (OTHER, "omar")] {
        tx(&test, |ctx| {
            ctx.db.accounts().insert(Account {
                id: id.into(),
                username: name.into(),
                display_name: name.into(),
                verifier: "verifier".into(),
                administrator: true,
                enabled: true,
                created_at: 1.0,
            });
            let expires = crate::now(ctx) + 3_600_000.0;
            crate::auth::service_create_session(
                ctx,
                session(id),
                id.into(),
                format!("digest-{name}"),
                "csrf".into(),
                expires,
                "verifier".into(),
            )
        })
        .unwrap();
    }
    test
}

fn insert(ctx: &ReducerContext, owner: &str, parent: &str, name: &str, folder: bool) -> String {
    if let Some(e) = crate::files::find_key(ctx, &key(owner, parent, name)) {
        return e.id;
    }
    let id = crate::unused_uuid(ctx);
    ctx.db.file_entries().insert(FileEntry {
        id: id.clone(),
        owner_id: owner.into(),
        parent_id: parent.into(),
        name: name.into(),
        kind: if folder { "folder" } else { "file" }.into(),
        blob_id: if folder {
            String::new()
        } else {
            format!("blob-{id}")
        },
        size: 100.0,
        media_type: if folder {
            "inode/directory"
        } else {
            "application/octet-stream"
        }
        .into(),
        revision: 1,
        modified_at: 1.0,
        trashed: false,
        favorite: false,
        list_key: key(owner, parent, name),
    });
    touched(ctx);
    id
}

/// Creates a file with its folders and returns its ID.
fn file(test: &TestContext, owner: &str, path: &str) -> String {
    tx(test, |ctx| {
        let mut parent = String::new();
        let parts: Vec<&str> = path.split('/').collect();
        for name in &parts[..parts.len() - 1] {
            parent = insert(ctx, owner, &parent, name, true);
        }
        Ok(insert(ctx, owner, &parent, parts[parts.len() - 1], false))
    })
    .unwrap()
}

fn folder_id(test: &TestContext, owner: &str, path: &str) -> String {
    tx(test, |ctx| {
        let mut parent = String::new();
        for name in path.split('/') {
            parent = crate::files::find_key(ctx, &key(owner, &parent, name))
                .ok_or("notFound")?
                .id;
        }
        Ok(parent)
    })
    .unwrap()
}

fn worker(test: &TestContext, operation: &str, document: Value) -> Value {
    call(test, |ctx| {
        service_media_worker(ctx, operation.into(), document.to_string())
    })
    .unwrap()
}

/// Every job until the scan is idle.
fn scan(test: &TestContext) -> Vec<Value> {
    let mut jobs = Vec::new();
    for _ in 0..100 {
        let step = worker(test, "scan", json!({ "jobs": 50 }));
        let list = step["jobs"].as_array().unwrap().clone();
        if step["done"] == true && list.is_empty() {
            return jobs;
        }
        jobs.extend(list);
        if step["done"] == true {
            return jobs;
        }
    }
    panic!("the scan never finished");
}

fn store(test: &TestContext, job: &Value, identity: Value) -> Value {
    let stored = worker(
        test,
        "store",
        json!({ "fileId": job["fileId"], "blobId": job["blobId"], "signature": job["signature"],
            "facts": { "duration": 1000, "width": 1920, "height": 1080, "container": "matroska",
                "video": { "codec": "h264" }, "audio": [{ "codec": "aac" }] },
            "identity": identity }),
    );
    assert_eq!(stored["stored"], true);
    stored
}

fn media(test: &TestContext, user: &str, app: &str, op: &str, doc: Value) -> Result<Value, String> {
    call(test, |ctx| {
        service_media(ctx, session(user), app.into(), op.into(), doc.to_string())
    })
}

fn movie(name: &str, year: u32) -> Value {
    json!({ "title": name, "matched": "name", "group": { "kind": "movie", "name": name, "year": year } })
}

fn episode(series: &str, season: u32, number: u32) -> Value {
    json!({ "title": format!("Part {number}"), "season": season, "number": number, "matched": "name",
        "group": { "kind": "series", "name": series, "year": 0 } })
}

fn track(title: &str, artist: &str, album: &str, number: u32) -> Value {
    json!({ "title": title, "artist": artist, "genre": "Jazz", "number": number, "matched": "tags",
        "group": { "kind": "album", "name": album, "artist": artist, "year": 1979 },
        "info": { "genres": ["Jazz"] } })
}

#[test]
fn only_media_folders_are_indexed_and_an_idle_scan_costs_nothing() {
    let test = accounts();
    file(&test, OWNER, "docs/Holiday.mp4");
    file(&test, OWNER, "videos/movies/Sintel (2010)/notes.txt");
    file(
        &test,
        OWNER,
        "videos/movies/Sintel (2010)/Extras/Making of.mkv",
    );
    file(&test, OWNER, "videos/movies/Sintel (2010)/sample.mkv");
    let subtitle = file(&test, OWNER, "videos/movies/Sintel (2010)/Sintel.en.srt");
    file(&test, OWNER, "videos/movies/Sintel (2010)/poster.jpg");
    let id = file(&test, OWNER, "videos/movies/Sintel (2010)/Sintel.mkv");
    let jobs = scan(&test);
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0]["fileId"], json!(id));
    assert_eq!(jobs[0]["section"], "movies");
    assert_eq!(jobs[0]["folders"], json!(["Sintel (2010)"]));
    let sidecars = jobs[0]["sidecars"].as_array().unwrap();
    assert_eq!(sidecars.len(), 2);
    assert!(sidecars.iter().any(|s| s["id"] == json!(subtitle)));
    store(&test, &jobs[0], movie("Sintel", 2010));
    assert!(scan(&test).is_empty());
    // A new subtitle beside it changes the signature, so the file is read again.
    file(&test, OWNER, "videos/movies/Sintel (2010)/Sintel.ar.srt");
    let again = scan(&test);
    assert_eq!(again.len(), 1);
    assert_ne!(again[0]["signature"], jobs[0]["signature"]);
}

#[test]
fn a_pass_in_small_steps_meets_every_file_once() {
    let test = accounts();
    tx(&test, |ctx| {
        // Home videos around the other two: their files stay movies and series.
        ctx.db.pim_preferences().insert(PimPreference {
            user_id: OWNER.into(),
            value: json!({ "videosHomeFolder": "videos" }).to_string(),
            revision: 1,
        });
        Ok(())
    })
    .unwrap();
    let mut expected: Vec<(String, &str)> = [
        (OWNER, "videos/clip.mp4", "home"),
        (OWNER, "videos/2024/May/a.mp4", "home"),
        (OWNER, "videos/2024/May/b.mp4", "home"),
        (OWNER, "videos/2024/z.mp4", "home"),
        (OWNER, "videos/movies/One.mkv", "movies"),
        (OWNER, "videos/series/Two/S01E01.mkv", "series"),
        (OWNER, "audio/music/Three/song.mp3", "music"),
        (OTHER, "audio/music/song.mp3", "music"),
        (OTHER, "videos/home/c.mp4", "home"),
    ]
    .into_iter()
    .map(|(owner, path, section)| (file(&test, owner, path), section))
    .collect();
    file(&test, OTHER, "other/clip.mp4");
    let mut met = Vec::new();
    loop {
        let step = worker(&test, "scan", json!({ "jobs": 1 }));
        for job in step["jobs"].as_array().unwrap() {
            let section = job["section"].as_str().unwrap().to_owned();
            met.push((job["fileId"].as_str().unwrap().to_owned(), section));
        }
        if step["done"] == true {
            break;
        }
        assert!(met.len() < 50, "the pass never ends");
    }
    met.sort();
    expected.sort();
    let expected: Vec<_> = expected
        .into_iter()
        .map(|(id, section)| (id, section.to_owned()))
        .collect();
    assert_eq!(met, expected);
}

#[test]
fn versions_share_a_title_and_a_rename_keeps_it() {
    let test = accounts();
    file(&test, OWNER, "videos/movies/Drift (2024)/Drift 1080p.mkv");
    file(&test, OWNER, "videos/movies/Drift (2024)/Drift 2160p.mkv");
    for job in scan(&test) {
        store(&test, &job, movie("Drift", 2024));
    }
    let titles = media(&test, OWNER, "videos", "titles", json!({ "kind": "movie" })).unwrap();
    assert_eq!(titles["total"], 1);
    let id = titles["items"][0]["id"].as_str().unwrap().to_owned();
    let detail = media(&test, OWNER, "videos", "title", json!({ "id": id })).unwrap();
    assert_eq!(detail["files"].as_array().unwrap().len(), 2);
    // Fix match on the whole title keeps its ID, and so its place in lists.
    media(
        &test,
        OWNER,
        "videos",
        "watchlist",
        json!({ "titleId": id, "listed": true }),
    )
    .unwrap();
    let fixed = media(
        &test, OWNER, "videos", "identify",
        json!({ "titleId": id, "kind": "movie", "name": "Meridian Drift", "year": 2024, "info": { "overview": "A survey." } }),
    )
    .unwrap();
    assert_eq!(fixed["titles"], json!([id]));
    let detail = media(&test, OWNER, "videos", "title", json!({ "id": id })).unwrap();
    assert_eq!(detail["name"], "Meridian Drift");
    assert_eq!(detail["overview"], "A survey.");
    assert_eq!(detail["lists"].as_array().unwrap().len(), 1);
    // The correction survives indexing again.
    file(
        &test,
        OWNER,
        "videos/movies/Drift (2024)/Drift 1080p.en.srt",
    );
    for job in scan(&test) {
        store(&test, &job, movie("Drift", 2024));
    }
    let titles = media(&test, OWNER, "videos", "titles", json!({ "kind": "movie" })).unwrap();
    assert_eq!(titles["total"], 1);
    assert_eq!(titles["items"][0]["name"], "Meridian Drift");
}

#[test]
fn edited_fields_stay_when_a_better_source_arrives() {
    let test = accounts();
    file(&test, OWNER, "videos/movies/A/A.mkv");
    let job = scan(&test).remove(0);
    store(&test, &job, movie("A", 2001));
    let titles = media(&test, OWNER, "videos", "titles", json!({ "kind": "movie" })).unwrap();
    let (id, revision) = (
        titles["items"][0]["id"].clone(),
        titles["items"][0]["revision"].clone(),
    );
    let edited = media(
        &test,
        OWNER,
        "videos",
        "editTitle",
        json!({ "id": id, "revision": revision, "fields": { "overview": "Mine", "name": "My A" } }),
    )
    .unwrap();
    assert_eq!(edited["locked"], json!(["name", "overview"]));
    assert_eq!(
        media(
            &test,
            OWNER,
            "videos",
            "editTitle",
            json!({ "id": id, "revision": revision, "fields": {} })
        ),
        Err("conflict".into())
    );
    worker(
        &test,
        "enrich",
        json!({ "id": id, "result": "found",
        "info": { "name": "A!", "overview": "Theirs", "director": "Someone", "poster": "remote:tmdb:/x.jpg" } }),
    );
    let detail = media(&test, OWNER, "videos", "title", json!({ "id": id })).unwrap();
    assert_eq!(
        (&detail["name"], &detail["overview"], &detail["director"]),
        (&json!("My A"), &json!("Mine"), &json!("Someone"))
    );
    let art = media(
        &test,
        OWNER,
        "videos",
        "art",
        json!({ "id": id, "kind": "poster" }),
    )
    .unwrap();
    assert_eq!(
        art,
        json!({ "source": "remote", "provider": "tmdb", "path": "/x.jpg" })
    );
    // Online text goes after its allowed time; the owner's stays.
    let expired = worker(&test, "expire", json!({ "before": 9e15 }));
    assert_eq!(expired["expired"], 1);
    let detail = media(&test, OWNER, "videos", "title", json!({ "id": id })).unwrap();
    assert_eq!(detail["overview"], "Mine");
    assert!(detail.get("director").is_none());
}

#[test]
fn progress_belongs_to_the_viewer_and_the_latest_playback_wins() {
    let test = accounts();
    let mut files = Vec::new();
    for n in 1..=3 {
        files.push(file(
            &test,
            OWNER,
            &format!("videos/series/Station/Season 1/S01E0{n}.mkv"),
        ));
    }
    for job in scan(&test) {
        let n = files
            .iter()
            .position(|f| json!(f) == job["fileId"])
            .unwrap() as u32
            + 1;
        store(&test, &job, episode("Station", 1, n));
    }
    let save = |user: &str, id: &str, position: f64, at: f64| {
        media(
            &test,
            user,
            "videos",
            "saveState",
            json!({ "id": id, "position": position, "duration": 1000, "at": at, "startedAt": 5 }),
        )
        .unwrap()
    };
    assert_eq!(save(OWNER, &files[0], 300.0, 10.0)["saved"], true);
    let home = media(&test, OWNER, "videos", "overview", json!({})).unwrap();
    assert_eq!(home["continue"][0]["item"]["state"]["position"], 300);
    assert_eq!(home["continue"][0]["title"]["name"], "Station");
    // A tab that slept reports an older time.
    assert_eq!(save(OWNER, &files[0], 20.0, 9.0)["saved"], false);
    // The end counts one play, however often it reports.
    save(OWNER, &files[0], 910.0, 20.0);
    let last = save(OWNER, &files[0], 990.0, 21.0);
    assert_eq!(
        (&last["state"]["finished"], &last["state"]["plays"]),
        (&json!(true), &json!(1))
    );
    let home = media(&test, OWNER, "videos", "overview", json!({})).unwrap();
    assert!(home["continue"].as_array().unwrap().is_empty());
    assert_eq!(home["next"][0]["item"]["id"], json!(files[1]));
    // Another account neither sees the files nor the progress, until the folder is shared.
    assert_eq!(
        media(&test, OTHER, "videos", "item", json!({ "id": files[0] })),
        Err("notFound".into())
    );
    let folder = folder_id(&test, OWNER, "videos/series/Station");
    tx(&test, |ctx| {
        ctx.db.grants().insert(GrantRow {
            id: format!("{folder}/{OTHER}"),
            file_id: folder.clone(),
            user_id: OTHER.into(),
            role: "read".into(),
            list_key: format!("{OTHER}/{folder}"),
        });
        Ok(())
    })
    .unwrap();
    let home = media(&test, OTHER, "videos", "overview", json!({})).unwrap();
    assert_eq!(home["libraries"][0]["id"], OWNER);
    assert_eq!(home["libraries"][0]["sections"], json!(["series"]));
    let item = media(&test, OTHER, "videos", "item", json!({ "id": files[0] })).unwrap();
    assert_eq!(item["state"], Value::Null);
    assert_eq!(item["path"], "/Station/Season 1/S01E01.mkv");
    save(OTHER, &files[1], 500.0, 30.0);
    let theirs = media(
        &test,
        OTHER,
        "videos",
        "titles",
        json!({ "kind": "series", "library": OWNER }),
    )
    .unwrap();
    assert_eq!(theirs["total"], 1);
    let id = theirs["items"][0]["id"].clone();
    assert_eq!(
        media(
            &test,
            OTHER,
            "videos",
            "editTitle",
            json!({ "id": id, "revision": 1, "fields": { "name": "X" } })
        ),
        Err("forbidden".into())
    );
    // Revoking ends it at once.
    tx(&test, |ctx| {
        ctx.db.grants().id().delete(format!("{folder}/{OTHER}"));
        Ok(())
    })
    .unwrap();
    assert_eq!(
        media(&test, OTHER, "videos", "file", json!({ "id": files[1] })),
        Err("notFound".into())
    );
    assert_eq!(
        media(
            &test,
            OTHER,
            "videos",
            "titles",
            json!({ "kind": "series", "library": OWNER })
        ),
        Err("notFound".into())
    );
}

#[test]
fn trashed_and_locked_files_disappear_at_once_and_come_back() {
    let test = accounts();
    let id = file(&test, OWNER, "videos/movies/A/A.mkv");
    let job = scan(&test).remove(0);
    store(&test, &job, movie("A", 2001));
    let total = || {
        media(&test, OWNER, "videos", "titles", json!({ "kind": "movie" })).unwrap()["total"]
            .clone()
    };
    assert_eq!(total(), 1);
    let trash = |trashed: bool| {
        tx(&test, |ctx| {
            let e = ctx.db.file_entries().id().find(id.clone()).unwrap();
            ctx.db
                .file_entries()
                .id()
                .update(FileEntry { trashed, ..e });
            touched(ctx);
            Ok(())
        })
        .unwrap()
    };
    trash(true);
    assert_eq!(total(), 0);
    assert_eq!(
        media(&test, OWNER, "videos", "file", json!({ "id": id })),
        Err("notFound".into())
    );
    assert!(scan(&test).is_empty());
    trash(false);
    assert!(
        scan(&test).is_empty(),
        "an unchanged file is not read again"
    );
    assert_eq!(total(), 1);
    // Moved into the Locked folder.
    tx(&test, |ctx| {
        let locked = crate::folders::locked_folder_for(ctx, OWNER);
        let e = ctx.db.file_entries().id().find(id.clone()).unwrap();
        ctx.db.file_entries().id().update(FileEntry {
            list_key: key(OWNER, &locked, &e.name),
            parent_id: locked,
            ..e
        });
        Ok(())
    })
    .unwrap();
    assert_eq!(total(), 0);
    // A deleted file takes its rows and its title with it.
    tx(&test, |ctx| {
        ctx.db.file_entries().id().delete(id.clone());
        touched(ctx);
        Ok(())
    })
    .unwrap();
    scan(&test);
    tx(&test, |ctx| {
        assert_eq!(ctx.db.media_items().iter().count(), 0);
        assert_eq!(ctx.db.media_titles().iter().count(), 0);
        assert_eq!(ctx.db.media_details().iter().count(), 0);
        Ok(())
    })
    .unwrap();
}

#[test]
fn photos_leaves_movies_alone_and_keeps_camera_videos() {
    let test = accounts();
    file(&test, OWNER, "videos/movies/A/A.mkv");
    file(&test, OWNER, "videos/movies/A/poster.jpg");
    let camera = file(&test, OWNER, "pics/2026/12/VID_1.mp4");
    let photos = |test: &TestContext| -> Vec<Value> {
        call(test, |ctx| {
            crate::photos_service::service_photos_worker(
                ctx,
                "scan".into(),
                json!({ "limit": 1000, "jobs": 50 }).to_string(),
            )
        })
        .unwrap()["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|j| j["name"].clone())
            .collect()
    };
    assert_eq!(photos(&test).len(), 2, "the camera video and the picture");
    let _ = camera;
    // With Videos off, they are ordinary videos again.
    call(&test, |ctx| {
        crate::app_settings::service_app_settings(ctx, session(OWNER), "videos".into(), false, 0)
    })
    .unwrap();
    assert_eq!(photos(&test).len(), 3);
    assert_eq!(
        media(&test, OWNER, "videos", "overview", json!({})),
        Err("notFound".into())
    );
}

#[test]
fn albums_tags_playlists_and_mixes() {
    let test = accounts();
    let mut files = Vec::new();
    for n in 1..=4 {
        files.push(file(
            &test,
            OWNER,
            &format!("audio/music/Tariq/Harbor/{n}.flac"),
        ));
    }
    for job in scan(&test) {
        assert_eq!(job["app"], "audio");
        let n = files
            .iter()
            .position(|f| json!(f) == job["fileId"])
            .unwrap() as u32
            + 1;
        store(
            &test,
            &job,
            track(&format!("Song {n}"), "Tariq Ensemble", "Harbor Street", n),
        );
    }
    let albums = media(&test, OWNER, "audio", "titles", json!({ "kind": "album" })).unwrap();
    assert_eq!(
        (&albums["total"], &albums["genres"]["Jazz"]),
        (&json!(1), &json!(1))
    );
    let id = albums["items"][0]["id"].clone();
    let queue = media(
        &test,
        OWNER,
        "audio",
        "queue",
        json!({ "source": format!("title:{}", id.as_str().unwrap()) }),
    )
    .unwrap();
    assert_eq!(queue["items"][2]["title"], "Song 3");
    // Correcting every track's album moves the album, not the tracks out of it.
    media(
        &test,
        OWNER,
        "audio",
        "editTags",
        json!({ "ids": files, "tags": { "album": "Harbor Street 1979" } }),
    )
    .unwrap();
    let album = media(&test, OWNER, "audio", "title", json!({ "id": id })).unwrap();
    assert_eq!(
        (&album["name"], &album["items"]),
        (&json!("Harbor Street 1979"), &json!(4))
    );
    // One track to another album.
    media(
        &test,
        OWNER,
        "audio",
        "editTags",
        json!({ "ids": [files[3]], "tags": { "album": "Singles", "number": 1 } }),
    )
    .unwrap();
    assert_eq!(
        media(&test, OWNER, "audio", "titles", json!({ "kind": "album" })).unwrap()["total"],
        2
    );
    let tags = media(&test, OWNER, "audio", "tags", json!({ "ids": files })).unwrap();
    assert_eq!(
        (
            &tags["tags"]["artist"],
            &tags["tags"]["album"],
            &tags["edited"]
        ),
        (&json!("Tariq Ensemble"), &Value::Null, &json!(true))
    );
    media(&test, OWNER, "audio", "resetEdits", json!({ "ids": files })).unwrap();
    let albums = media(&test, OWNER, "audio", "titles", json!({ "kind": "album" })).unwrap();
    assert_eq!(
        (&albums["total"], &albums["items"][0]["name"]),
        (&json!(1), &json!("Harbor Street"))
    );
    // A playlist holds a song as often as wanted, in its own order.
    let list = media(
        &test,
        OWNER,
        "audio",
        "saveList",
        json!({ "name": "Desk", "ids": files }),
    )
    .unwrap();
    let rows: Vec<Value> = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["rowId"].clone())
        .collect();
    media(
        &test,
        OWNER,
        "audio",
        "moveInList",
        json!({ "id": list["id"], "rowId": rows[3], "before": rows[0] }),
    )
    .unwrap();
    media(
        &test,
        OWNER,
        "audio",
        "removeFromList",
        json!({ "id": list["id"], "rowIds": [rows[1]] }),
    )
    .unwrap();
    media(
        &test,
        OWNER,
        "audio",
        "addToList",
        json!({ "id": list["id"], "ids": [files[0]] }),
    )
    .unwrap();
    let list = media(&test, OWNER, "audio", "list", json!({ "id": list["id"] })).unwrap();
    let names: Vec<&str> = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["title"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Song 4", "Song 1", "Song 3", "Song 1"]);
    assert_eq!(
        media(&test, OTHER, "audio", "list", json!({ "id": list["id"] })),
        Err("notFound".into())
    );
    let mixes = media(&test, OWNER, "audio", "mixes", json!({})).unwrap();
    assert!(
        mixes["mixes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["id"] == "genre:Jazz")
    );
    let artist = media(
        &test,
        OWNER,
        "audio",
        "artist",
        json!({ "name": "tariq ensemble" }),
    )
    .unwrap();
    assert_eq!(artist["albums"].as_array().unwrap().len(), 1);
    // A song never resumes in the middle.
    let state = media(
        &test,
        OWNER,
        "audio",
        "saveState",
        json!({ "id": files[0], "position": 100, "duration": 200, "at": 10 }),
    )
    .unwrap();
    assert_eq!(state["state"]["position"], 0);
}

#[test]
fn a_backup_brings_back_titles_progress_lists_and_corrections() {
    let test = accounts();
    let id = file(&test, OWNER, "videos/movies/A/A.mkv");
    let job = scan(&test).remove(0);
    store(&test, &job, movie("A", 2001));
    media(
        &test,
        OWNER,
        "videos",
        "identify",
        json!({ "ids": [id], "kind": "movie", "name": "B", "year": 2002 }),
    )
    .unwrap();
    media(
        &test,
        OWNER,
        "videos",
        "saveState",
        json!({ "id": id, "position": 300, "at": 10 }),
    )
    .unwrap();
    let title = media(&test, OWNER, "videos", "titles", json!({ "kind": "movie" })).unwrap()["items"][0]["id"].clone();
    media(
        &test,
        OWNER,
        "videos",
        "watchlist",
        json!({ "titleId": title, "listed": true }),
    )
    .unwrap();
    let snapshot = tx(&test, |ctx| Ok(media_snapshot(ctx))).unwrap();
    let text = snapshot.to_string();
    tx(&test, |ctx| {
        delete_media_account(ctx, OWNER);
        assert_eq!(
            ctx.db.media_items().iter().count()
                + ctx.db.media_states().iter().count()
                + ctx.db.media_lists().iter().count()
                + ctx.db.media_list_items().iter().count(),
            0
        );
        restore_media(ctx, Some(&serde_json::from_str(&text).unwrap()))
    })
    .unwrap();
    // The files are read again, and what was corrected stays corrected.
    let jobs = scan(&test);
    assert_eq!(jobs.len(), 1);
    store(&test, &jobs[0], movie("A", 2001));
    let detail = media(&test, OWNER, "videos", "title", json!({ "id": title })).unwrap();
    assert_eq!(detail["name"], "B");
    assert_eq!(detail["state"]["position"], 300);
    assert_eq!(detail["lists"].as_array().unwrap().len(), 1);
}

#[test]
fn whole_backups_from_before_and_after_media_restore() {
    let test = accounts();
    let id = file(&test, OWNER, "videos/movies/A/A.mkv");
    let job = scan(&test).remove(0);
    store(&test, &job, movie("A", 2001));
    media(
        &test,
        OWNER,
        "videos",
        "saveState",
        json!({ "id": id, "position": 300, "at": 10 }),
    )
    .unwrap();
    let backup = call(&test, |ctx| {
        crate::backup::service_backup(ctx, "99999999-9999-4999-8999-999999999999".into())
    })
    .unwrap();
    assert_eq!(backup["format"], "dar-backup-v17");
    for before in [false, true] {
        let mut backup = backup.clone();
        if before {
            backup["format"] = json!("dar-backup-v16");
            backup.as_object_mut().unwrap().remove("media");
        }
        let new = setup();
        tx(&new, |ctx| {
            crate::backup::service_restore(ctx, backup.to_string())
        })
        .unwrap();
        // Either way the files are read again; a place in one comes only from a newer backup.
        let jobs = scan(&new);
        assert_eq!(jobs.len(), 1);
        store(&new, &jobs[0], movie("A", 2001));
        let item = tx(&new, |ctx| {
            Ok(ctx
                .db
                .media_states()
                .iter()
                .map(|s| s.position)
                .collect::<Vec<_>>())
        })
        .unwrap();
        assert_eq!(item, if before { vec![] } else { vec![300.0] });
        assert!(scan(&new).is_empty());
    }
}

#[test]
fn names_sort_without_articles_and_by_number() {
    use index::{plain, sort_text};
    assert_eq!(plain("  Amélie: The Movie! "), "amelie the movie");
    assert!(sort_text("The Alps") < sort_text("Bergen"));
    assert!(sort_text("Part 2") < sort_text("Part 10"));
    assert_eq!(plain("???"), "???");
}

/// How long reads take with 50,000 tracks. Run it by hand, optimized:
/// `cargo test --release -p dar-module --lib -- --ignored --nocapture fifty_thousand`.
#[test]
#[ignore = "slow; prints times"]
fn fifty_thousand_tracks() {
    let test = accounts();
    let artists: usize = std::env::var("ARTISTS").map_or(1000, |n| n.parse().unwrap());
    let started = std::time::Instant::now();
    for artist in 0..artists {
        tx(&test, |ctx| {
            let mut root = String::new();
            for name in ["audio", "music"] {
                root = insert(ctx, OWNER, &root, name, true);
            }
            let home = insert(ctx, OWNER, &root, &format!("Artist {artist}"), true);
            for album in 0..5 {
                let folder = insert(ctx, OWNER, &home, &format!("Album {album}"), true);
                for n in 0..10 {
                    insert(ctx, OWNER, &folder, &format!("{n:02} Track.flac"), false);
                }
            }
            Ok(())
        })
        .unwrap();
    }
    println!("files: {:.1} s", started.elapsed().as_secs_f64());
    let started = std::time::Instant::now();
    let (mut stored, mut slowest, mut scans) = (0, 0.0f64, 0.0f64);
    loop {
        let at = std::time::Instant::now();
        let step = worker(&test, "scan", json!({ "jobs": 48 }));
        let took = at.elapsed().as_secs_f64();
        slowest = slowest.max(took);
        scans += took;
        let jobs = step["jobs"].as_array().unwrap();
        for job in jobs {
            let folders = job["folders"].as_array().unwrap();
            let name = job["name"].as_str().unwrap();
            let (artist, album) = (folders[0].as_str().unwrap(), folders[1].as_str().unwrap());
            let number = name[..2].parse::<u32>().unwrap() + 1;
            store(
                &test,
                job,
                track(name, artist, &format!("{album} of {artist}"), number),
            );
            stored += 1;
            if stored % 5000 == 0 {
                println!("{stored}: {:.1} s", started.elapsed().as_secs_f64());
            }
        }
        if step["done"] == true && jobs.is_empty() {
            break;
        }
    }

    assert_eq!(stored, artists * 50);
    println!(
        "index: {:.1} s, of it scanning {scans:.1} s, slowest step {slowest:.3} s",
        started.elapsed().as_secs_f64()
    );
    let time = |op: &str, doc: Value| {
        let at = std::time::Instant::now();
        let v = media(&test, OWNER, "audio", op, doc.clone()).unwrap();
        println!(
            "{op} {doc}: {:.3} s, {} bytes",
            at.elapsed().as_secs_f64(),
            v.to_string().len()
        );
        v
    };
    let album = time("titles", json!({ "kind": "album" }))["items"][0].clone();
    time(
        "titles",
        json!({ "kind": "album", "sort": "played", "filter": "unwatched" }),
    );
    time("titles", json!({ "kind": "album", "query": "artist 77" }));
    time("title", json!({ "id": album["id"] }));
    time("overview", json!({}));
    time("tracks", json!({ "limit": 100 }));
    time(
        "tracks",
        json!({ "limit": 100, "offset": 49_000, "sort": "artist" }),
    );
    time("tracks", json!({ "limit": 100, "query": "track" }));
    time("artists", json!({ "limit": 500 }));
    time("artist", json!({ "name": "Artist 5" }));
    time("genres", json!({}));
    time("mixes", json!({}));
    time("queue", json!({ "source": "tracks" }));
}
