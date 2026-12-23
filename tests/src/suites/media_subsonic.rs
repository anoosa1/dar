//! Music apps over OpenSubsonic: signing in with an app password, browsing, sound, playlists,
//! favorites, plays, bookmarks, and that a revoked or lesser password gets nothing.

use super::media_support::{indexed, library};
use dar_acceptance::prelude::*;

pub const SUITE: Suite = Suite {
    name: "media-subsonic",
    cases: &[case!(music_apps_use_the_library, 180)],
};

struct App {
    base: String,
    login: String,
}

impl App {
    async fn raw(&self, path: &str) -> Result<Reply> {
        let url = format!(
            "{}/rest/{path}{}{}",
            self.base,
            if path.contains('?') { "&" } else { "?" },
            self.login
        );
        Reply::from(session::client().get(url).send().await?).await
    }

    async fn any(&self, path: &str) -> Result<Value> {
        let reply = self
            .raw(&format!(
                "{path}{}f=json",
                if path.contains('?') { "&" } else { "?" }
            ))
            .await?;
        Ok(reply.expect(200)?.json()?["subsonic-response"].clone())
    }

    async fn ok(&self, path: &str) -> Result<Value> {
        let v = self.any(path).await?;
        ensure!(v["status"] == "ok", "{path}: {v}");
        Ok(v)
    }

    async fn code(&self, path: &str) -> Result<u64> {
        let v = self.any(path).await?;
        ensure!(v["status"] == "failed", "{path}: {v}");
        v["error"]["code"].as_u64().context("code")
    }
}

pub async fn music_apps_use_the_library(t: &Ctx) -> Result<()> {
    let instance = t.fixture().await?;
    let session = login(&instance.base).await?;
    let db = session.connect().await?;
    library(&t.temp("media")?, &session, &db).await?;
    indexed(&session, "audio", 5).await?;
    let password = |scope: &'static str| {
        let session = session.clone();
        async move {
            let body = json!({ "label": "Phone", "scope": scope });
            session
                .post("/api/v1/auth/app-passwords", &body)
                .await?
                .expect(201)?
                .json()
        }
    };
    let own = password("v2 audio:read audio:write").await?;
    assert_eq!(own["musicUrl"], instance.base.as_str());
    let secret = own["secret"].as_str().context("secret")?.to_owned();
    let app = |login: String| App {
        base: instance.base.clone(),
        login,
    };
    let phone = app(format!("v=1.16.1&c=Phone&apiKey={secret}"));

    // Ways to sign in, and to fail at it.
    assert_eq!(phone.ok("ping").await?["type"], "dar");
    assert_eq!(phone.ok("ping.view").await?["openSubsonic"], true);
    let name = phone.ok("tokenInfo").await?["tokenInfo"]["username"]
        .as_str()
        .context("username")?
        .to_owned();
    let hex: String = secret.bytes().map(|b| format!("{b:02x}")).collect();
    app(format!("u={name}&p={secret}")).ok("ping").await?;
    app(format!("u={name}&p=enc:{hex}")).ok("ping").await?;
    for (login, code) in [
        (format!("u={name}&t=abc&s=def"), 41),
        (format!("u={name}&p={PASSWORD}"), 40),
        (format!("u=someone&p={secret}"), 40),
        (format!("u={name}&apiKey={secret}"), 43),
        ("apiKey=wrong".to_owned(), 44),
        (String::new(), 10),
    ] {
        assert_eq!(app(login.clone()).code("ping").await?, code, "{login}");
    }
    let files = password("v2 files:read files:write").await?;
    let files = files["secret"].as_str().context("secret")?.to_owned();
    assert_eq!(app(format!("apiKey={files}")).code("ping").await?, 50);
    assert!(
        app(String::new()).ok("getOpenSubsonicExtensions").await?["openSubsonicExtensions"]
            .as_array()
            .context("list")?
            .len()
            > 2
    );
    let text = phone.raw("ping").await?.expect(200)?.text();
    assert!(
        text.contains("<subsonic-response") && text.contains("status=\"ok\""),
        "{text}"
    );

    // Browsing.
    let folders = phone.ok("getMusicFolders").await?["musicFolders"]["musicFolder"].clone();
    assert_eq!(
        (&folders[0]["name"], &folders[1]["name"]),
        (&json!("Music"), &json!("Audiobooks"))
    );
    let artists = phone.ok("getArtists").await?;
    let artist = &artists["artists"]["index"][0]["artist"][0];
    assert_eq!(
        (&artist["name"], &artist["albumCount"]),
        (&json!("Nadia Fixture"), &json!(1))
    );
    let artist = phone
        .ok(&format!(
            "getArtist?id={}",
            artist["id"].as_str().context("id")?
        ))
        .await?;
    let album = artist["artist"]["album"][0]["id"]
        .as_str()
        .context("album")?
        .to_owned();
    let album = phone.ok(&format!("getAlbum?id={album}")).await?["album"].clone();
    let songs = album["song"].as_array().context("songs")?;
    assert_eq!(
        (songs.len(), &songs[0]["title"], &songs[0]["track"]),
        (3, &json!("Low Fog"), &json!(1))
    );
    assert_eq!(
        (&songs[0]["suffix"], &songs[1]["contentType"]),
        (&json!("flac"), &json!("audio/mpeg"))
    );
    let id = |i: usize| songs[i]["id"].as_str().unwrap_or_default().to_owned();
    assert_eq!(
        phone.ok(&format!("getSong?id={}", id(1))).await?["song"]["title"],
        "Halyards"
    );
    for kind in [
        "random",
        "newest",
        "alphabeticalByName",
        "byYear&fromYear=2000&toYear=2020",
        "byGenre&genre=Folk",
    ] {
        let v = phone.ok(&format!("getAlbumList2?type={kind}")).await?;
        assert_eq!(
            v["albumList2"]["album"][0]["name"], "Harbour Songs",
            "{kind}"
        );
    }
    assert_eq!(
        phone.ok("getAlbumList2?type=recent").await?["albumList2"]["album"],
        json!([])
    );
    let books = phone
        .ok("getAlbumList2?type=newest&musicFolderId=1")
        .await?;
    assert_eq!(books["albumList2"]["album"][0]["name"], "The Long Watch");
    assert_eq!(
        phone.ok("getRandomSongs?size=2").await?["randomSongs"]["song"]
            .as_array()
            .map(Vec::len),
        Some(2)
    );
    assert_eq!(
        phone.ok("getGenres").await?["genres"]["genre"][0],
        json!({ "value": "Folk", "songCount": 3, "albumCount": 1 })
    );
    let found = phone.ok("search3?query=halyards").await?["searchResult3"].clone();
    assert_eq!(
        (
            found["song"].as_array().map(Vec::len),
            found["album"].as_array().map(Vec::len)
        ),
        (Some(1), Some(0))
    );
    let all = phone.ok("search3?query=%22%22&songCount=500").await?["searchResult3"].clone();
    assert_eq!(
        (
            all["song"].as_array().map(Vec::len),
            all["artist"].as_array().map(Vec::len)
        ),
        (Some(3), Some(1))
    );
    let lyrics = phone.ok(&format!("getLyricsBySongId?id={}", id(0))).await?["lyricsList"]["structuredLyrics"][0].clone();
    assert_eq!(
        (&lyrics["synced"], &lyrics["line"][0]["start"]),
        (&json!(true), &json!(1000))
    );
    assert_eq!(
        phone
            .code("getAlbum?id=00000000-0000-4000-8000-000000000000")
            .await?,
        70
    );
    assert_eq!(phone.code("getAlbum").await?, 10);
    assert_eq!(phone.code("jukeboxControl").await?, 0);

    // Sound as it is, in another format, and pictures.
    let sound = phone
        .raw(&format!("stream?id={}", id(0)))
        .await?
        .expect(200)?;
    assert_eq!(
        (sound.header("content-type"), &sound.body[..4]),
        (Some("audio/flac"), &b"fLaC"[..])
    );
    let sound = phone
        .raw(&format!("stream?id={}&format=mp3&maxBitRate=96", id(0)))
        .await?
        .expect(200)?;
    assert_eq!(sound.header("content-type"), Some("audio/mpeg"));
    let sound = phone
        .raw(&format!("download?id={}&format=mp3", id(0)))
        .await?
        .expect(200)?;
    assert_eq!(sound.header("content-type"), Some("audio/flac"));
    for cover in [
        format!("al-{}", album["id"].as_str().context("id")?),
        format!("mf-{}", id(0)),
        artist["artist"]["id"].as_str().context("id")?.to_owned(),
    ] {
        let picture = phone
            .raw(&format!("getCoverArt?id={cover}&size=100"))
            .await?
            .expect(200)?;
        assert_eq!(
            picture.header("content-type"),
            Some("image/webp"),
            "{cover}: {}",
            picture.text().chars().take(200).collect::<String>()
        );
    }

    // Playlists, favorites, plays and bookmarks are the ones of the Audio app.
    let list = phone
        .ok(&format!(
            "createPlaylist?name=Road&songId={}&songId={}",
            id(0),
            id(1)
        ))
        .await?["playlist"]
        .clone();
    let list_id = list["id"].as_str().context("list")?;
    assert_eq!(
        (&list["songCount"], &list["entry"][1]["title"]),
        (&json!(2), &json!("Halyards"))
    );
    phone
        .ok(&format!(
            "updatePlaylist?playlistId={list_id}&name=Coast&songIndexToRemove=0&songIdToAdd={}",
            id(2)
        ))
        .await?;
    let list = phone.ok(&format!("getPlaylist?id={list_id}")).await?["playlist"].clone();
    assert_eq!(
        (
            &list["name"],
            &list["entry"][0]["title"],
            &list["entry"][1]["title"]
        ),
        (&json!("Coast"), &json!("Halyards"), &json!("Warm Light"))
    );
    assert_eq!(
        session.get_json("/api/v1/audio/lists").await?["lists"][0]["name"],
        "Coast"
    );
    phone
        .ok(&format!(
            "createPlaylist?playlistId={list_id}&songId={}",
            id(0)
        ))
        .await?;
    assert_eq!(
        phone.ok(&format!("getPlaylist?id={list_id}")).await?["playlist"]["songCount"],
        1
    );
    phone.ok(&format!("deletePlaylist?id={list_id}")).await?;
    phone.ok(&format!("star?id={}", id(1))).await?;
    phone.ok(&format!("star?id={}", id(1))).await?;
    let starred = phone.ok("getStarred2").await?["starred2"]["song"].clone();
    assert_eq!(
        (starred.as_array().map(Vec::len), &starred[0]["title"]),
        (Some(1), &json!("Halyards"))
    );
    phone.ok(&format!("unstar?id={}", id(1))).await?;
    assert_eq!(
        phone.ok("getStarred2").await?["starred2"]["song"],
        json!([])
    );
    phone.ok(&format!("scrobble?id={}", id(2))).await?;
    phone
        .ok(&format!("scrobble?id={}&submission=false", id(2)))
        .await?;
    assert_eq!(
        phone.ok(&format!("getSong?id={}", id(2))).await?["song"]["playCount"],
        1
    );
    assert_eq!(
        phone.ok("getAlbumList2?type=recent").await?["albumList2"]["album"][0]["playCount"],
        1
    );
    let book = phone
        .ok(&format!(
            "getAlbum?id={}",
            books["albumList2"]["album"][0]["id"]
                .as_str()
                .context("book")?
        ))
        .await?;
    let chapter = book["album"]["song"][0]["id"].as_str().context("chapter")?;
    phone
        .ok(&format!("createBookmark?id={chapter}&position=6000"))
        .await?;
    let marks = phone.ok("getBookmarks").await?["bookmarks"]["bookmark"].clone();
    assert_eq!(
        (&marks[0]["position"], &marks[0]["entry"]["id"]),
        (&json!(6000), &json!(chapter))
    );

    // A password that may only read, and one taken back.
    let reader = password("v2 audio:read").await?;
    let reader = app(format!(
        "apiKey={}",
        reader["secret"].as_str().context("secret")?
    ));
    reader.ok("getArtists").await?;
    assert_eq!(reader.code(&format!("star?id={}", id(1))).await?, 50);
    session
        .send_json(
            "DELETE",
            &format!(
                "/api/v1/auth/app-passwords/{}",
                own["id"].as_str().context("id")?
            ),
            &json!({}),
        )
        .await?
        .expect(200)?;
    assert_eq!(phone.code("ping").await?, 44);
    let refused = phone
        .raw(&format!("stream?id={}&f=json", id(0)))
        .await?
        .json()?;
    assert_eq!(refused["subsonic-response"]["error"]["code"], 44);
    db.disconnect();
    Ok(())
}
