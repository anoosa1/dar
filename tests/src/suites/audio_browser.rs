//! The Audio app and global playback bar in a browser.

use super::media_support::{call, indexed, library, read, showcase};
use super::photos_books_apps_support::create_user;
use dar_acceptance::prelude::*;

pub const SUITE: Suite = Suite {
    name: "audio-browser",
    cases: &[case!(gallery, 420), case!(journey, 300)],
};

async fn ensure_library(t: &Ctx, session: &Session) -> Result<()> {
    let ov = read(session, "audio/overview").await?;
    if ov["files"].as_u64().unwrap_or(0) >= 52 {
        return Ok(());
    }
    let db = session.connect().await?;
    let dir = t.temp("media")?;
    let (mut placed, made) = library(&dir, session, &db).await?;
    showcase(&dir, session, &db, &mut placed, &made).await?;
    indexed(session, "audio", 52).await?;
    db.disconnect();
    Ok(())
}

async fn settle_visuals(page: &Page) -> Result<()> {
    page.wait_for_function(
        "() => !document.querySelector('.audio-state-box .audio-spinner') && [...document.querySelectorAll('.audio-workspace img, .playback-bar img')].every(img => img.offsetParent === null || img.complete)",
    )
    .await?;
    page.wait_for_function(
        "() => document.getAnimations().every(a => a.playState === 'finished' || a.effect?.getTiming?.().iterations === Infinity)",
    )
    .await?;
    Ok(())
}

/// The main views on a desktop and a phone, light and dark, as screenshots to look at.
pub async fn gallery(t: &Ctx) -> Result<()> {
    let instance = t.fixture().await?;
    let session = login(&instance.base).await?;
    ensure_library(t, &session).await?;

    // Find Harbour Songs (has synced lyrics on 01 Low Fog.flac) and The Long Watch (M4B chapters).
    let albums = read(&session, "audio/titles?kind=album").await?;
    let harbour_id = albums["items"]
        .as_array()
        .and_then(|a| a.iter().find(|t| t["name"] == "Harbour Songs"))
        .and_then(|t| t["id"].as_str())
        .context("Harbour Songs album")?
        .to_owned();
    let books = read(&session, "audio/titles?kind=audiobook").await?;
    let watch_id = books["items"]
        .as_array()
        .and_then(|a| a.iter().find(|t| t["name"] == "The Long Watch"))
        .and_then(|t| t["id"].as_str())
        .context("The Long Watch audiobook")?
        .to_owned();

    // Seed a playlist so the Playlists and Playlist detail views are populated.
    let harbour_detail = read(&session, &format!("audio/titles/{harbour_id}")).await?;
    let track_ids: Vec<String> = harbour_detail["files"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| f["id"].as_str().map(str::to_owned))
        .collect();
    let pl_reply = call(
        &session,
        "POST",
        "audio/lists",
        json!({ "name": "Harbour Mix", "ids": track_ids }),
    )
    .await?;
    let playlist_id = pl_reply.json()?["id"]
        .as_str()
        .context("created playlist id")?
        .to_owned();

    for (size, options) in [
        ("desktop", ContextOptions::sized(1440, 900)),
        (
            "dark",
            ContextOptions {
                color_scheme: Some("dark".into()),
                ..ContextOptions::sized(1440, 900)
            },
        ),
        ("phone", ContextOptions::phone(390, 844)),
    ] {
        let context = Browser::shared().await?.new_context(options).await?;
        let page = context.new_page().await?;
        let errors = page.collect_errors(|text| {
            (text.contains("401") && text.contains("Unauthorized"))
                || text.contains("status of 404")
        });
        ui::sign_in(&page, &instance.base, "admin", PASSWORD).await?;

        // Core views without playback bar first on Home.
        for (name, path) in [
            ("home", "/audio"),
            ("albums", "/audio?view=albums"),
            ("artists", "/audio?view=artists"),
            ("songs", "/audio?view=songs"),
            ("genres", "/audio?view=genres"),
            ("playlists", "/audio?view=playlists"),
            ("audiobooks", "/audio?view=audiobooks"),
            ("recordings", "/audio?view=recordings"),
            ("podcasts", "/audio?view=podcasts"),
            ("album", &format!("/audio?title={harbour_id}")),
            ("artist", "/audio?artist=Marlow%20%26%20Finch"),
            ("audiobook", &format!("/audio?title={watch_id}")),
            ("playlist", &format!("/audio?playlist={playlist_id}")),
        ] {
            page.goto(&format!("{}{path}", instance.base)).await?;
            page.locator(".audio-workspace").wait_for().await?;
            settle_visuals(&page).await?;
            page.screenshot(t.screenshot(&format!("audio-{name}-{size}.png")), false)
                .await?;
        }

        // Start playback on Harbour Songs so the playback bar, queue, and synced lyrics are active.
        page.goto(&format!("{}/audio?title={harbour_id}", instance.base))
            .await?;
        page.locator(".audio-detail-hero").wait_for().await?;
        page.locator(".audio-detail-actions .primary-button")
            .click()
            .await?;
        page.locator(".playback-bar").wait_for().await?;
        page.wait_for_function("() => document.body.classList.contains('has-playback-bar')")
            .await?;

        if size == "phone" {
            // Compact bar over album & full-screen player on phone.
            page.screenshot(t.screenshot(&format!("audio-bar-{size}.png")), false)
                .await?;
            page.locator(".pb-phone-open").click().await?;
            page.locator(".pb-fullscreen").wait_for().await?;
            page.screenshot(t.screenshot(&format!("audio-queue-{size}.png")), false)
                .await?;
            page.locator(".pb-fullscreen")
                .get_by_role("tab", "Lyrics")
                .click()
                .await?;
            page.locator(".pb-lyric-line").first().wait_for().await?;
            page.screenshot(t.screenshot(&format!("audio-lyrics-{size}.png")), false)
                .await?;
            page.locator(".pb-fullscreen")
                .get_by_role("button", "Close now playing")
                .click()
                .await?;
            page.locator(".pb-fullscreen")
                .wait_for_state(State::Detached)
                .await?;
        } else {
            // Desktop Queue & Lyrics side panel.
            page.locator(".playback-bar")
                .get_by_role("button", regex("Queue"))
                .click()
                .await?;
            page.locator(".pb-side-panel").wait_for().await?;
            page.screenshot(t.screenshot(&format!("audio-queue-{size}.png")), false)
                .await?;
            page.locator(".pb-side-panel")
                .get_by_role("tab", "Lyrics")
                .click()
                .await?;
            page.locator(".pb-lyric-line").first().wait_for().await?;
            page.screenshot(t.screenshot(&format!("audio-lyrics-{size}.png")), false)
                .await?;
            page.locator(".pb-side-panel")
                .get_by_role("button", "Close panel")
                .click()
                .await?;
            page.locator(".pb-side-panel")
                .wait_for_state(State::Detached)
                .await?;
        }

        // Tag editor pane on desktop, dark, and phone.
        page.locator(".audio-sheet-head")
            .get_by_role("button", "Edit tags")
            .click()
            .await?;
        page.locator("[data-editor-pane]").wait_for().await?;
        page.locator(".audio-tags-form").wait_for().await?;
        settle_visuals(&page).await?;
        page.screenshot(t.screenshot(&format!("audio-tags-{size}.png")), false)
            .await?;
        page.locator("[data-editor-pane]")
            .get_by_role("button", "Close editor")
            .click()
            .await?;
        page.locator("[data-editor-pane]")
            .wait_for_state(State::Detached)
            .await?;

        // Settings sheet.
        page.get_by_role("button", "Audio settings").click().await?;
        page.locator("[data-settings-sheet]").wait_for().await?;
        settle_visuals(&page).await?;
        page.screenshot(t.screenshot(&format!("audio-settings-{size}.png")), false)
            .await?;
        page.locator("[data-settings-sheet]")
            .get_by_role("button", "Close settings")
            .click()
            .await?;
        page.locator("[data-settings-sheet]")
            .wait_for_state(State::Detached)
            .await?;

        // Spoken playback bar (-15s / +30s / speed) on desktop.
        if size == "desktop" {
            page.goto(&format!("{}/audio?title={watch_id}", instance.base))
                .await?;
            page.locator(".audio-detail-hero").wait_for().await?;
            page.locator(".audio-detail-actions .primary-button")
                .click()
                .await?;
            page.locator(".playback-bar .pb-speed-pill")
                .wait_for()
                .await?;
            settle_visuals(&page).await?;
            page.screenshot(t.screenshot("audio-spoken-bar-desktop.png"), false)
                .await?;
        }

        // Playback bar showing cleanly below another app (Files).
        page.goto(&format!("{}/", instance.base)).await?;
        page.locator(".files-main").wait_for().await?;
        page.locator(".playback-bar").wait_for().await?;
        page.screenshot(t.screenshot(&format!("audio-in-files-{size}.png")), false)
            .await?;

        let errs = errors.lock().unwrap().clone();
        ensure!(
            errs.is_empty(),
            "unexpected browser errors ({size}): {errs:?}"
        );
        context.close().await?;
    }
    Ok(())
}

/// End-to-end journey: play an album, move to Files while playing, skip, seek, reorder queue,
/// create a playlist, edit a tag, and reload with the queue restored paused.
pub async fn journey(t: &Ctx) -> Result<()> {
    let instance = t.fixture().await?;
    let session = login(&instance.base).await?;
    ensure_library(t, &session).await?;

    let context = Browser::shared()
        .await?
        .new_context(ContextOptions::sized(1440, 900))
        .await?;
    let page = context.new_page().await?;
    let errors = page.collect_errors(|text| {
        (text.contains("401") && text.contains("Unauthorized")) || text.contains("status of 404")
    });

    ui::sign_in(&page, &instance.base, "admin", PASSWORD).await?;
    page.goto(&format!("{}/audio?view=albums", instance.base))
        .await?;
    page.locator(".audio-album-grid").wait_for().await?;

    // Open Harbour Songs and play it.
    page.get_by_role("button", regex("Harbour Songs"))
        .first()
        .click()
        .await?;
    page.locator(".audio-detail-hero").wait_for().await?;
    page.locator(".audio-detail-actions .primary-button")
        .click()
        .await?;
    page.locator(".playback-bar").wait_for().await?;

    // Assert real audio playback advances `#dar-audio`'s currentTime.
    page.wait_for_function(
        "() => { const a = document.querySelector('#dar-audio'); return a && !a.paused && a.currentTime > 0.25; }",
    )
    .await?;

    // Navigate in-place to Files via All apps switcher and confirm audio keeps playing.
    page.get_by_role("button", "All apps").click().await?;
    page.get_by_role("dialog", "All apps")
        .get_by_role("link", "Files")
        .click()
        .await?;
    page.locator(".files-main").wait_for().await?;
    page.locator(".playback-bar").wait_for().await?;
    let playing_in_files = page
        .evaluate(
            "() => { const a = document.querySelector('#dar-audio'); return !!a && !a.paused; }",
        )
        .await?;
    ensure!(
        playing_in_files == json!(true),
        "audio should remain playing in Files"
    );

    // Skip to next track (Halyards) and verify title updates.
    page.locator(".playback-bar .pb-desktop")
        .get_by_role("button", "Next")
        .click()
        .await?;
    page.locator(".playback-bar .pb-desktop")
        .get_by_text("Halyards")
        .wait_for()
        .await?;
    page.wait_for_function(
        "() => { const a = document.querySelector('#dar-audio'); return a && a.readyState >= 1; }",
    )
    .await?;

    // Seek via the native range input and confirm `#dar-audio` moves to >= 2.5s.
    page.evaluate(
        "() => { const r = document.querySelector('.playback-bar .pb-seek-wrap input[type=range]'); const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set; setter.call(r, '3'); r.dispatchEvent(new Event('input', { bubbles: true })); r.dispatchEvent(new Event('change', { bubbles: true })); }",
    )
    .await?;
    page.wait_for_function(
        "() => { const a = document.querySelector('#dar-audio'); return a && a.currentTime >= 2.5; }",
    )
    .await?;

    // Open Queue panel and reorder the first track down.
    page.locator(".playback-bar")
        .get_by_role("button", regex("Queue"))
        .click()
        .await?;
    page.locator(".pb-side-panel").wait_for().await?;
    let before_order = page
        .evaluate(
            "() => [...document.querySelectorAll('.pb-queue-title')].map(el => el.textContent)",
        )
        .await?;
    ensure!(
        before_order == json!(["Low Fog", "Halyards", "Warm Light"]),
        "unexpected initial queue order: {before_order}"
    );
    page.locator(".pb-side-panel")
        .get_by_role("button", "Move Low Fog down in queue")
        .click()
        .await?;
    page.wait_for_function(
        "() => [...document.querySelectorAll('.pb-queue-title')].map(el => el.textContent).join(',') === 'Halyards,Low Fog,Warm Light'",
    )
    .await?;

    // Save the queue as a playlist from the queue panel.
    page.locator(".pb-side-panel")
        .get_by_role("button", "Save as playlist")
        .click()
        .await?;
    let save_dlg = page.get_by_role("dialog", "Save queue as playlist");
    save_dlg.wait_for().await?;
    save_dlg
        .get_by_label("Playlist name")
        .fill("Evening Queue")
        .await?;
    save_dlg
        .get_by_role("button", "Save playlist")
        .click()
        .await?;
    save_dlg.wait_for_state(State::Detached).await?;
    page.locator(".pb-side-panel")
        .get_by_role("button", "Close panel")
        .click()
        .await?;

    // Return to Audio by clicking the current track in the playback bar.
    page.locator(".playback-bar .pb-now-btn").click().await?;
    page.locator(".audio-detail-hero").wait_for().await?;

    // Confirm the newly created playlist appears in the Audio sidebar.
    page.locator(".audio-sidebar")
        .get_by_role("button", regex("Evening Queue"))
        .wait_for()
        .await?;

    // Edit a tag on the first track in Harbour Songs.
    page.locator(".audio-track-row")
        .first()
        .get_by_role("button", regex("Actions for"))
        .click()
        .await?;
    page.get_by_role("menuitem", "Edit tags").click().await?;
    let editor = page.locator("[data-editor-pane]");
    editor.wait_for().await?;
    editor
        .get_by_label("Title")
        .fill("Low Fog (Acoustic)")
        .await?;
    editor.get_by_role("button", "Save in Dar").click().await?;
    page.locator(".audio-toast-region")
        .get_by_text("Tags saved in Dar.")
        .wait_for()
        .await?;
    editor.get_by_role("button", "Close editor").click().await?;
    editor.wait_for_state(State::Detached).await?;
    page.locator(".audio-album-tracks")
        .get_by_text("Low Fog (Acoustic)")
        .wait_for()
        .await?;

    // Reload the page: the reordered queue should be restored, paused.
    page.reload().await?;
    page.locator(".audio-workspace").wait_for().await?;
    page.locator(".playback-bar").wait_for().await?;
    let paused_after_reload = page
        .evaluate(
            "() => { const a = document.querySelector('#dar-audio'); return !!a && a.paused; }",
        )
        .await?;
    ensure!(
        paused_after_reload == json!(true),
        "audio should be paused after reload"
    );
    page.locator(".playback-bar .pb-desktop")
        .get_by_role("button", regex("Queue"))
        .click()
        .await?;
    page.locator(".pb-side-panel").wait_for().await?;
    let restored_order = page
        .evaluate(
            "() => [...document.querySelectorAll('.pb-queue-title')].map(el => el.textContent)",
        )
        .await?;
    ensure!(
        restored_order == json!(["Halyards", "Low Fog", "Warm Light"]),
        "restored queue order mismatch: {restored_order}"
    );

    // A chapter of a book that is not loaded starts at the chapter.
    let books = session
        .get_json("/api/v1/audio/titles?kind=audiobook&query=long")
        .await?;
    let book = books["items"][0]["id"].as_str().context("book")?.to_owned();
    page.goto(&format!("{}/audio?title={book}", instance.base))
        .await?;
    page.locator(".audio-chapter-row").nth(1).click().await?;
    page.wait_for_function(
        "() => { const a = document.querySelector('#dar-audio'); return a && !a.paused && a.currentTime >= 4 && a.currentTime < 7.9; }",
    )
    .await?;

    // One sound at a time: a podcast or preview pauses the music, and the music pauses it.
    let turns = page
        .evaluate(
            "async () => { const own = document.querySelector('#dar-audio'); const other = document.createElement('audio'); other.src = own.currentSrc; document.body.append(other); await other.play(); const first = own.paused && !other.paused; own.currentTime = 0; document.querySelector('.playback-bar .pb-desktop button[aria-label=Play]').click(); await new Promise(done => own.addEventListener('playing', done, { once: true })); const second = !own.paused && other.paused; other.remove(); return [first, second]; }",
        )
        .await?;
    ensure!(turns == json!([true, true]), "two sounds at once: {turns}");

    // Someone the music folder is shared with listens, and cannot edit.
    let username = format!("listener-{}", &uuid()[..8]);
    create_user(&session, &username, "Listener", PASSWORD).await?;
    let overview = session.get_json("/api/v1/audio/overview").await?;
    let music = overview["folders"]
        .as_array()
        .context("folders")?
        .iter()
        .find(|f| f["section"] == "music")
        .and_then(|f| f["id"].as_str())
        .context("music")?
        .to_owned();
    let db = session.connect().await?;
    let (mut parent, mut revision) = (String::new(), 1);
    for name in ["audio", "music"] {
        reducer(|done| {
            db.reducers.browse_then(
                parent.clone(),
                "files".into(),
                String::new(),
                String::new(),
                done,
            )
        })
        .await?;
        let found = db
            .db
            .my_files()
            .iter()
            .find(|f| f.name == name)
            .context("folder")?;
        parent = found.id;
        revision = found.revision;
    }
    reducer(|done| {
        db.reducers.grant_access_then(
            uuid(),
            music.clone(),
            username.clone(),
            "read".into(),
            revision,
            done,
        )
    })
    .await?;
    db.disconnect();
    let theirs = Browser::shared()
        .await?
        .new_context(ContextOptions::sized(1440, 900))
        .await?;
    let other = theirs.new_page().await?;
    ui::sign_in(&other, &instance.base, &username, PASSWORD).await?;
    other.goto(&format!("{}/audio", instance.base)).await?;
    other.locator(".audio-workspace").wait_for().await?;
    other
        .screenshot(t.screenshot("audio-empty-shared.png"), false)
        .await?;
    other
        .locator(".audio-sidebar")
        .get_by_role("button", regex("Test Admin|TA|Admin"))
        .first()
        .click()
        .await?;
    other
        .get_by_role("button", regex("Harbour Songs"))
        .first()
        .click()
        .await?;
    other
        .locator(".audio-detail-actions .primary-button")
        .click()
        .await?;
    other
        .wait_for_function("() => { const a = document.querySelector('#dar-audio'); return a && !a.paused && a.currentTime > 0.25; }")
        .await?;
    other
        .screenshot(t.screenshot("audio-shared-album.png"), false)
        .await?;
    ensure!(
        other.get_by_role("button", "Edit tags").count().await? == 0,
        "a shared album offers editing"
    );
    theirs.close().await?;

    let errs = errors.lock().unwrap().clone();
    ensure!(errs.is_empty(), "unexpected browser errors: {errs:?}");
    context.close().await?;
    Ok(())
}
