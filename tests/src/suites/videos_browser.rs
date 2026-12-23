//! The Videos app in a browser: full visual gallery (desktop light, desktop dark, phone) and
//! end-to-end playback, catalog, watchlist, collections, editing, Fix match, and reload journey.

use super::media_support::{call, indexed, library, read, showcase};
use super::photos_books_apps_support::ffmpeg;
use dar_acceptance::prelude::*;
use dar_acceptance::session::Upload;

pub const SUITE: Suite = Suite {
    name: "videos-browser",
    cases: &[case!(gallery, 480), case!(journey, 360)],
};

async fn ensure_library(t: &Ctx, session: &Session) -> Result<()> {
    let ov = read(session, "videos/overview").await?;
    if ov["files"].as_u64().unwrap_or(0) >= 40 {
        return Ok(());
    }
    let db = session.connect().await?;
    let dir = t.temp("media")?;
    let (mut placed, made) = library(&dir, session, &db).await?;
    showcase(&dir, session, &db, &mut placed, &made).await?;
    indexed(session, "videos", 40).await?;
    db.disconnect();
    Ok(())
}

async fn settle_visuals(page: &Page) -> Result<()> {
    page.wait_for_function(
        "() => !document.querySelector('.vid-state-box .vid-spinner') && [...document.querySelectorAll('.videos-workspace img')].every(img => { if (img.offsetParent === null) return true; const r = img.getBoundingClientRect(); if (r.bottom <= 0 || r.top >= window.innerHeight || r.right <= 0 || r.left >= window.innerWidth) return true; return img.complete; })",
    )
    .await?;
    page.wait_for_function(
        "() => document.getAnimations().every(a => a.playState === 'finished' || a.effect?.getTiming?.().iterations === Infinity)",
    )
    .await?;
    Ok(())
}

/// The main views on a desktop (light and dark) and a phone (390×844), as screenshots to inspect.
pub async fn gallery(t: &Ctx) -> Result<()> {
    let instance = t.fixture().await?;
    let session = login(&instance.base).await?;
    ensure_library(t, &session).await?;

    let movies = read(&session, "videos/titles?kind=movie").await?;
    let tidewater_id = movies["items"]
        .as_array()
        .and_then(|a| a.iter().find(|t| t["name"] == "Tidewater"))
        .and_then(|t| t["id"].as_str())
        .context("Tidewater movie")?
        .to_owned();
    let glass_orchard_id = movies["items"]
        .as_array()
        .and_then(|a| a.iter().find(|t| t["name"] == "Glass Orchard"))
        .and_then(|t| t["id"].as_str())
        .context("Glass Orchard movie")?
        .to_owned();
    let glass_file_id = movies["items"]
        .as_array()
        .and_then(|a| a.iter().find(|t| t["name"] == "Glass Orchard"))
        .and_then(|t| t["fileId"].as_str())
        .context("Glass Orchard fileId")?
        .to_owned();

    let series = read(&session, "videos/titles?kind=series").await?;
    let cartographers_id = series["items"]
        .as_array()
        .and_then(|a| a.iter().find(|t| t["name"] == "The Cartographers"))
        .and_then(|t| t["id"].as_str())
        .context("The Cartographers series")?
        .to_owned();
    let harbor_id = series["items"]
        .as_array()
        .and_then(|a| a.iter().find(|t| t["name"] == "Harbor Lights"))
        .and_then(|t| t["id"].as_str())
        .context("Harbor Lights series")?
        .to_owned();

    // Seed playback progress so Home's resume banner, Continue watching, and Next up are populated.
    call(
        &session,
        "PUT",
        &format!("videos/items/{glass_file_id}/state"),
        json!({ "position": 14.0, "duration": 30.0, "startedAt": 1_798_045_063_000.0, "device": "gallery" }),
    )
    .await?;
    let harbor_detail = read(&session, &format!("videos/titles/{harbor_id}")).await?;
    let harbor_ep1 = harbor_detail["files"]
        .as_array()
        .and_then(|a| a.first())
        .and_then(|f| f["id"].as_str())
        .context("Harbor Lights ep 1")?
        .to_owned();
    let cart_detail = read(&session, &format!("videos/titles/{cartographers_id}")).await?;
    let cart_ep1 = cart_detail["files"]
        .as_array()
        .and_then(|a| a.first())
        .and_then(|f| f["id"].as_str())
        .context("The Cartographers ep 1")?
        .to_owned();
    call(
        &session,
        "POST",
        "videos/watched",
        json!({ "ids": [cart_ep1], "watched": true }),
    )
    .await?;

    // Seed Watchlist and a Collection.
    call(
        &session,
        "POST",
        "videos/watchlist",
        json!({ "titleId": tidewater_id, "listed": true }),
    )
    .await?;
    let col_reply = call(
        &session,
        "POST",
        "videos/lists",
        json!({
            "name": "Coastal Stories",
            "description": "Lighthouses, ferries, and quiet islands.",
            "ids": [tidewater_id, glass_orchard_id, cartographers_id]
        }),
    )
    .await?;
    let col_id = col_reply.json()?["id"]
        .as_str()
        .context("created collection id")?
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

        for (name, path) in [
            ("home", "/videos"),
            ("movies", "/videos?view=movies"),
            ("series", "/videos?view=series"),
            ("home-videos", "/videos?view=home"),
            ("collections", "/videos?view=collections"),
            ("watchlist", "/videos?view=watchlist"),
            ("collection", &format!("/videos?list={col_id}")),
            ("movie", &format!("/videos?title={tidewater_id}")),
            (
                "series-detail",
                &format!("/videos?title={cartographers_id}"),
            ),
        ] {
            page.goto(&format!("{}{path}", instance.base)).await?;
            page.locator(".videos-workspace").wait_for().await?;
            settle_visuals(&page).await?;
            page.screenshot(t.screenshot(&format!("videos-{name}-{size}.png")), false)
                .await?;
        }

        // Open Edit details and Fix match panes on Tidewater.
        page.goto(&format!("{}/videos?title={tidewater_id}", instance.base))
            .await?;
        page.locator(".vid-detail-backdrop").wait_for().await?;
        settle_visuals(&page).await?;

        page.get_by_role("button", "Edit details").click().await?;
        page.locator("[data-editor-pane]").wait_for().await?;
        settle_visuals(&page).await?;
        page.screenshot(t.screenshot(&format!("videos-edit-{size}.png")), false)
            .await?;
        page.locator("[data-editor-pane]")
            .get_by_role("button", "Close editor")
            .click()
            .await?;
        page.locator("[data-editor-pane]")
            .wait_for_state(State::Detached)
            .await?;

        page.get_by_role("button", "Fix match").click().await?;
        page.locator("[data-editor-pane]").wait_for().await?;
        settle_visuals(&page).await?;
        page.screenshot(t.screenshot(&format!("videos-fix-match-{size}.png")), false)
            .await?;
        page.locator("[data-editor-pane]")
            .get_by_role("button", "Close editor")
            .click()
            .await?;
        page.locator("[data-editor-pane]")
            .wait_for_state(State::Detached)
            .await?;

        // Open Settings sheet.
        if size == "phone" {
            page.get_by_role("button", "Open navigation")
                .click()
                .await?;
            page.locator(".videos-sidebar")
                .get_by_role("button", "Settings")
                .click()
                .await?;
        } else {
            page.get_by_role("button", "Videos settings")
                .click()
                .await?;
        }
        page.locator("[data-settings-sheet]").wait_for().await?;
        settle_visuals(&page).await?;
        page.screenshot(t.screenshot(&format!("videos-settings-{size}.png")), false)
            .await?;
        page.locator("[data-settings-sheet]")
            .get_by_role("button", "Close settings")
            .click()
            .await?;
        page.locator("[data-settings-sheet]")
            .wait_for_state(State::Detached)
            .await?;

        // Open Player on Tidewater (remux/transcode), capture controls & subtitles menu.
        page.locator(".vid-play-cta").click().await?;
        page.locator(".vp-overlay").wait_for().await?;
        page.wait_for_function(
            "() => { const v = document.querySelector('.vp-video'); return v && v.readyState >= 2; }",
        )
        .await?;
        // Pause so controls stay visible and frame is crisp.
        page.evaluate("() => { const v = document.querySelector('.vp-video'); if (v && !v.paused) v.pause(); }")
            .await?;
        page.locator(".vp-controls").wait_for().await?;
        page.screenshot(t.screenshot(&format!("videos-player-{size}.png")), false)
            .await?;

        page.locator(".vp-controls")
            .get_by_role("button", "Subtitles")
            .click()
            .await?;
        page.locator(".vp-menu").wait_for().await?;
        page.screenshot(
            t.screenshot(&format!("videos-player-menu-{size}.png")),
            false,
        )
        .await?;
        page.locator(".vp-back-btn").click().await?;
        page.locator(".vp-overlay")
            .wait_for_state(State::Detached)
            .await?;

        // Capture Next episode card on Harbor Lights S01E01 at end of episode.
        page.goto(&format!("{}/videos?play={harbor_ep1}", instance.base))
            .await?;
        page.locator(".vp-overlay").wait_for().await?;
        page.wait_for_function(
            "() => { const v = document.querySelector('.vp-video'); return v && v.readyState >= 1 && v.duration > 0; }",
        )
        .await?;
        page.evaluate(
            "() => { const v = document.querySelector('.vp-video'); if (v) { v.pause(); v.currentTime = Math.max(0, v.duration - 0.15); v.dispatchEvent(new Event('ended')); } }",
        )
        .await?;
        page.locator(".vp-next-card").wait_for().await?;
        page.screenshot(
            t.screenshot(&format!("videos-player-next-{size}.png")),
            false,
        )
        .await?;
        page.locator(".vp-back-btn").click().await?;
        page.locator(".vp-overlay")
            .wait_for_state(State::Detached)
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

/// End-to-end journey: remux/transcode playback via Media Source (Tidewater), seeking far ahead,
/// changing quality & audio, text subtitles rendering, Resume state after close, direct MP4,
/// episode end -> next episode auto-start, mark watched, watchlist, new collection, edit title,
/// Fix match without online lookup, and reloads on `/videos?title=` and `/videos?play=`.
pub async fn journey(t: &Ctx) -> Result<()> {
    let instance = t.fixture().await?;
    let session = login(&instance.base).await?;
    ensure_library(t, &session).await?;

    // Add a short 720p movie so the quality menu offers multiple resolutions (Original + 480p + 360p).
    let hd_dir = t.temp("videos-hd")?;
    let hd_path = hd_dir.join("hd.mkv");
    ffmpeg(&[
        "-f",
        "lavfi",
        "-i",
        "testsrc2=s=1280x720:r=24",
        "-f",
        "lavfi",
        "-i",
        "sine=440",
        "-t",
        "12",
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
        &hd_path.to_string_lossy(),
    ])
    .await?;
    let db = session.connect().await?;
    let ov_folders = read(&session, "videos/overview").await?;
    let movies_folder_id = ov_folders["folders"]
        .as_array()
        .and_then(|a| a.iter().find(|f| f["section"] == "movies"))
        .and_then(|f| f["id"].as_str())
        .filter(|s| !s.is_empty())
        .context("movies folder id")?
        .to_owned();
    let existing_movies = read(&session, "videos/titles?kind=movie").await?;
    if !existing_movies["items"]
        .as_array()
        .is_some_and(|a| a.iter().any(|t| t["name"] == "Beacon Hill"))
    {
        let bh_folder_id = uuid();
        reducer(|done| {
            db.reducers.create_folder_then(
                bh_folder_id.clone(),
                movies_folder_id.clone(),
                "Beacon Hill (2023)".into(),
                done,
            )
        })
        .await?;
        upload_with(
            &session,
            "Beacon Hill (2023).mkv",
            std::fs::read(&hd_path)?,
            Upload {
                parent_id: &bh_folder_id,
                media_type: "application/octet-stream",
                ..Upload::default()
            },
        )
        .await?;
        indexed(&session, "videos", 41).await?;
    }
    db.disconnect();

    let movies = read(&session, "videos/titles?kind=movie").await?;
    let find_movie = |name: &str| -> Result<(String, String)> {
        let row = movies["items"]
            .as_array()
            .and_then(|a| a.iter().find(|t| t["name"] == name))
            .context(format!("movie {name}"))?;
        Ok((
            row["id"].as_str().unwrap_or_default().to_owned(),
            row["fileId"].as_str().unwrap_or_default().to_owned(),
        ))
    };
    let (tidewater_id, _) = find_movie("Tidewater")?;
    let (paper_id, paper_file_id) = find_movie("Paper Lanterns")?;
    let (beacon_id, _) = find_movie("Beacon Hill")?;
    let (glass_id, _) = find_movie("Glass Orchard")?;
    let (old_reel_id, _) = find_movie("Old Reel")?;

    let series = read(&session, "videos/titles?kind=series").await?;
    let harbor_id = series["items"]
        .as_array()
        .and_then(|a| a.iter().find(|t| t["name"] == "Harbor Lights"))
        .and_then(|t| t["id"].as_str())
        .context("Harbor Lights series")?
        .to_owned();
    let harbor_detail = read(&session, &format!("videos/titles/{harbor_id}")).await?;
    let harbor_ep2_id = harbor_detail["files"]
        .as_array()
        .and_then(|a| a.get(1))
        .and_then(|f| f["id"].as_str())
        .context("Harbor Lights ep 2")?
        .to_owned();

    let context = Browser::shared()
        .await?
        .new_context(ContextOptions::sized(1440, 900))
        .await?;
    let page = context.new_page().await?;
    let errors = page.collect_errors(|text| {
        (text.contains("401") && text.contains("Unauthorized")) || text.contains("status of 404")
    });

    ui::sign_in(&page, &instance.base, "admin", PASSWORD).await?;

    // Check what codecs test Chromium reports via MediaSource / HTMLVideoElement.
    let probe = page
        .evaluate(
            r#"() => {
                const v = document.createElement('video');
                const mse = typeof MediaSource !== 'undefined';
                const check = m => (mse && MediaSource.isTypeSupported(m)) || v.canPlayType(m) !== '';
                return {
                    mse,
                    h264: check('video/mp4; codecs="avc1.640028"'),
                    vp9: check('video/mp4; codecs="vp09.00.41.08"'),
                    aac: check('audio/mp4; codecs="mp4a.40.2"'),
                    opus: check('audio/mp4; codecs="opus"'),
                    mp4: check('video/mp4'),
                    webm: check('video/webm'),
                    mkv: check('video/x-matroska'),
                };
            }"#,
        )
        .await?;
    eprintln!("videos-browser chromium codec probe: {probe}");

    // 1. Play Tidewater (.mkv with AC-3 -> remux or transcode through Media Source).
    page.goto(&format!("{}/videos?title={tidewater_id}", instance.base))
        .await?;
    page.locator(".vid-detail-backdrop").wait_for().await?;
    page.locator(".vid-play-cta").click().await?;
    page.locator(".vp-overlay").wait_for().await?;

    // Verify stream route is Repackaged or Converting (never Direct play for MKV/AC-3).
    page.locator(".vp-stream-line").wait_for().await?;
    let tidewater_mode = page
        .evaluate("() => document.querySelector('.vp-stream-line')?.textContent?.trim() || ''")
        .await?;
    ensure!(
        tidewater_mode == json!("Repackaged") || tidewater_mode == json!("Converting"),
        "expected Tidewater to play via Repackaged or Converting, got: {tidewater_mode}"
    );

    // Assert currentTime advances on real playback.
    page.wait_for_function(
        "() => { const v = document.querySelector('.vp-video'); return v && !v.paused && v.currentTime > 0.4; }",
    )
    .await?;

    // Seek far ahead (to 24s of 40s) and verify it keeps playing past 24.5s.
    page.evaluate(
        "() => { const v = document.querySelector('.vp-video'); if (v) v.currentTime = 24.0; }",
    )
    .await?;
    page.wait_for_function(
        "() => { const v = document.querySelector('.vp-video'); return v && !v.paused && v.currentTime >= 24.5; }",
    )
    .await?;

    // Switch audio track mid-play (Tidewater has eng AC-3 + deu AAC).
    let before_variant = page
        .evaluate("() => document.querySelector('.vp-overlay')?.dataset?.variant || ''")
        .await?;
    page.locator(".vp-controls")
        .get_by_role("button", "Audio tracks")
        .click()
        .await?;
    page.locator(".vp-menu").wait_for().await?;
    page.locator(".vp-menu .vp-menu-item")
        .nth(1)
        .click()
        .await?;
    let before_str = before_variant.as_str().unwrap_or("");
    page.wait_for_function(&format!(
        "() => {{ const ov = document.querySelector('.vp-overlay'); const v = document.querySelector('.vp-video'); return ov && ov.dataset.variant !== '{before_str}' && v && !v.paused && v.readyState >= 2 && v.currentTime >= 22.0; }}"
    ))
    .await?;

    // Turn on a text subtitle and seek to 1.8s to verify the cue renders.
    page.locator(".vp-controls")
        .get_by_role("button", "Subtitles")
        .click()
        .await?;
    page.locator(".vp-menu").wait_for().await?;
    // Pick the first subtitle after "Off" (German sidecar SRT, same cues as embedded SRT).
    page.locator(".vp-menu .vp-menu-item")
        .nth(1)
        .click()
        .await?;
    page.evaluate(
        "() => { const v = document.querySelector('.vp-video'); if (v) v.currentTime = 1.8; }",
    )
    .await?;
    page.wait_for_function(
        "() => { const c = document.querySelector('[data-subtitle-cue]'); return c && c.textContent.includes('The tide is early.'); }",
    )
    .await?;

    // Seek to 15s and close player -> Tidewater detail page must show Resume with saved progress.
    page.evaluate(
        "() => { const v = document.querySelector('.vp-video'); if (v) v.currentTime = 15.0; }",
    )
    .await?;
    page.wait_for_function(
        "() => { const v = document.querySelector('.vp-video'); return v && v.currentTime >= 15.0; }",
    )
    .await?;
    page.locator(".vp-back-btn").click().await?;
    page.locator(".vp-overlay")
        .wait_for_state(State::Detached)
        .await?;
    page.locator(".vid-play-cta")
        .get_by_text(regex("Resume"))
        .wait_for()
        .await?;

    // 2. Change quality mid-play on the 720p movie (Beacon Hill: Original -> 360p).
    page.goto(&format!("{}/videos?title={beacon_id}", instance.base))
        .await?;
    page.locator(".vid-play-cta").click().await?;
    page.locator(".vp-overlay").wait_for().await?;
    page.wait_for_function(
        "() => { const v = document.querySelector('.vp-video'); return v && !v.paused && v.currentTime > 0.3; }",
    )
    .await?;
    page.locator(".vp-controls")
        .get_by_role("button", "Quality")
        .click()
        .await?;
    page.locator(".vp-menu").wait_for().await?;
    page.locator(".vp-menu")
        .get_by_role("menuitemradio", regex("360p"))
        .click()
        .await?;
    page.wait_for_function(
        "() => document.querySelector('.vp-stream-line')?.textContent?.trim() === 'Converting'",
    )
    .await?;
    page.wait_for_function(
        "() => { const v = document.querySelector('.vp-video'); return v && !v.paused && v.readyState >= 2 && v.currentTime > 0.3; }",
    )
    .await?;
    page.locator(".vp-back-btn").click().await?;
    page.locator(".vp-overlay")
        .wait_for_state(State::Detached)
        .await?;

    // 3. Direct MP4 plays (Paper Lanterns).
    page.goto(&format!("{}/videos?title={paper_id}", instance.base))
        .await?;
    page.locator(".vid-play-cta").click().await?;
    page.locator(".vp-overlay").wait_for().await?;
    page.locator(".vp-stream-line").wait_for().await?;
    let direct_mode = page
        .evaluate("() => document.querySelector('.vp-stream-line')?.textContent?.trim() || ''")
        .await?;
    eprintln!("videos-browser Paper Lanterns (direct.mp4) mode: {direct_mode}");
    ensure!(
        direct_mode == json!("Direct play"),
        "expected Paper Lanterns (direct.mp4) to Direct play, got: {direct_mode}"
    );
    page.wait_for_function(
        "() => { const v = document.querySelector('.vp-video'); return v && !v.paused && v.currentTime > 0.3; }",
    )
    .await?;
    page.locator(".vp-back-btn").click().await?;
    page.locator(".vp-overlay")
        .wait_for_state(State::Detached)
        .await?;

    // 4. Episode ends and the next one starts automatically (Harbor Lights S01E01 -> S01E02).
    // Reset Harbor Lights watched state in case gallery ran earlier in the same fixture.
    call(
        &session,
        "POST",
        "videos/watched",
        json!({ "titleId": harbor_id, "watched": false }),
    )
    .await?;
    page.goto(&format!("{}/videos?title={harbor_id}", instance.base))
        .await?;
    page.locator(".vid-episode-row").first().wait_for().await?;
    page.locator(".vid-episode-row")
        .first()
        .locator(".vid-ep-thumb-btn")
        .click()
        .await?;
    page.locator(".vp-overlay").wait_for().await?;
    page.wait_for_function(
        "() => { const v = document.querySelector('.vp-video'); return v && v.readyState >= 2 && v.duration > 5; }",
    )
    .await?;
    // Jump near the end of the 12s episode so it finishes naturally and triggers Next episode countdown.
    page.evaluate(
        "() => { const v = document.querySelector('.vp-video'); if (v) { v.currentTime = Math.max(0, v.duration - 0.6); } }",
    )
    .await?;
    page.locator(".vp-next-card").wait_for().await?;
    // Wait for the 10s autoplay countdown to start episode 2 automatically.
    page.wait_for_function(&format!(
        "() => location.search.includes('play={harbor_ep2_id}') && document.querySelector('.vp-title-wrap')?.textContent?.includes('Second Bell')"
    ))
    .await?;
    page.wait_for_function(
        "() => { const v = document.querySelector('.vp-video'); return v && !v.paused && v.currentTime > 0.25; }",
    )
    .await?;
    page.locator(".vp-back-btn").click().await?;
    page.locator(".vp-overlay")
        .wait_for_state(State::Detached)
        .await?;

    let started = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_millis() as f64;
    // Going on to an episode halfway through one keeps both places.
    call(
        &session,
        "PUT",
        &format!("videos/items/{harbor_ep2_id}/state"),
        json!({ "position": 5.0, "duration": 12.0, "startedAt": started, "device": "other" }),
    )
    .await?;
    page.goto(&format!("{}/videos?title={harbor_id}", instance.base))
        .await?;
    page.locator(".vid-episode-row")
        .first()
        .locator(".vid-ep-thumb-btn")
        .click()
        .await?;
    page.wait_for_function(
        "() => { const v = document.querySelector('.vp-video'); return v && !v.paused && v.currentTime > 0.5; }",
    )
    .await?;
    page.keyboard().press("n").await?;
    page.wait_for_function(&format!(
        "() => {{ const v = document.querySelector('.vp-video'); return location.search.includes('play={harbor_ep2_id}') && v && !v.paused && v.currentTime > 5.2; }}"
    ))
    .await?;
    page.locator(".vp-back-btn").click().await?;
    page.locator(".vp-overlay")
        .wait_for_state(State::Detached)
        .await?;
    dar_acceptance::eventually(
        std::time::Duration::from_secs(10),
        "keeping the place of the second episode",
        || async {
            let state = session
                .get_json(&format!("/api/v1/videos/items/{harbor_ep2_id}"))
                .await?["state"]
                .clone();
            Ok((state["position"]
                .as_f64()
                .is_some_and(|p| p > 5.2 && p < 12.0)
                && state["finished"] == false)
                .then_some(()))
        },
    )
    .await?;

    // 5. Mark watched, add to watchlist, and add to a new collection on Glass Orchard.
    page.goto(&format!("{}/videos?title={glass_id}", instance.base))
        .await?;
    page.locator(".vid-detail-backdrop").wait_for().await?;

    page.get_by_role("button", "Mark watched").click().await?;
    page.get_by_role("button", "Mark unwatched")
        .wait_for()
        .await?;

    page.get_by_role("button", "Watchlist").click().await?;
    page.get_by_role("button", "In watchlist")
        .wait_for()
        .await?;

    page.get_by_role("button", "Add to collection")
        .click()
        .await?;
    let col_dlg = page.get_by_role("dialog", "Add to collection");
    col_dlg.wait_for().await?;
    col_dlg
        .get_by_label("Or create a new collection")
        .fill("Evening Watch")
        .await?;
    col_dlg
        .get_by_role("button", "Create and add")
        .click()
        .await?;
    col_dlg.wait_for_state(State::Detached).await?;

    // Verify Watchlist and new collection in sidebar/views.
    page.locator(".videos-sidebar")
        .get_by_role("button", regex("Watchlist"))
        .click()
        .await?;
    page.locator(".vid-poster-grid")
        .get_by_text("Glass Orchard")
        .wait_for()
        .await?;
    page.locator(".videos-sidebar")
        .get_by_role("button", regex("Evening Watch"))
        .click()
        .await?;
    page.locator(".vid-poster-grid")
        .get_by_text("Glass Orchard")
        .wait_for()
        .await?;

    // 6. Edit a title (Paper Lanterns).
    page.goto(&format!("{}/videos?title={paper_id}", instance.base))
        .await?;
    page.locator(".vid-detail-backdrop").wait_for().await?;
    page.get_by_role("button", "Edit details").click().await?;
    let editor = page.locator("[data-editor-pane]");
    editor.wait_for().await?;
    editor
        .get_by_label("Tagline")
        .fill("Paper glows at dusk.")
        .await?;
    editor.get_by_role("button", "Save details").click().await?;
    editor.wait_for_state(State::Detached).await?;
    page.locator(".vid-detail-backdrop")
        .get_by_text("Paper glows at dusk.")
        .wait_for()
        .await?;

    // 7. Fix match without online lookup (Old Reel).
    page.goto(&format!("{}/videos?title={old_reel_id}", instance.base))
        .await?;
    page.locator(".vid-detail-backdrop").wait_for().await?;
    page.get_by_role("button", "Fix match").click().await?;
    let fix_pane = page.locator("[data-editor-pane]");
    fix_pane.wait_for().await?;
    fix_pane
        .get_by_text(regex("Online lookup is turned off"))
        .wait_for()
        .await?;
    fix_pane
        .get_by_label("Name")
        .fill("Old Harbour Reel")
        .await?;
    fix_pane.get_by_label("Year").fill("1999").await?;
    fix_pane.get_by_role("button", "Save match").click().await?;
    fix_pane.wait_for_state(State::Detached).await?;
    page.locator(".vid-detail-head-copy")
        .get_by_text("Old Harbour Reel")
        .wait_for()
        .await?;

    // 8. Reload on `/videos?title=<id>` and `/videos?play=<file>`.
    page.goto(&format!("{}/videos?title={tidewater_id}", instance.base))
        .await?;
    page.locator(".vid-detail-head-copy")
        .get_by_text("Tidewater")
        .wait_for()
        .await?;
    page.reload().await?;
    page.locator(".vid-detail-head-copy")
        .get_by_text("Tidewater")
        .wait_for()
        .await?;

    page.goto(&format!("{}/videos?play={paper_file_id}", instance.base))
        .await?;
    page.locator(".vp-overlay").wait_for().await?;
    page.reload().await?;
    page.locator(".vp-overlay").wait_for().await?;
    page.locator(".vp-title-wrap")
        .get_by_text("Paper Lanterns")
        .wait_for()
        .await?;
    page.locator(".vp-back-btn").click().await?;
    page.locator(".vp-overlay")
        .wait_for_state(State::Detached)
        .await?;

    let errs = errors.lock().unwrap().clone();
    ensure!(errs.is_empty(), "unexpected browser errors: {errs:?}");
    context.close().await?;
    Ok(())
}
