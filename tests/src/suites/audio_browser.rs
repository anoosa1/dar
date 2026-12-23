//! The Audio app in a browser.

use super::media_support::{indexed, library, showcase};
use dar_acceptance::prelude::*;

pub const SUITE: Suite = Suite {
    name: "audio-browser",
    cases: &[case!(gallery, 300)],
};

/// The main views on a desktop and a phone, light and dark, as screenshots to look at.
pub async fn gallery(t: &Ctx) -> Result<()> {
    let instance = t.fixture().await?;
    let session = login(&instance.base).await?;
    let db = session.connect().await?;
    let dir = t.temp("media")?;
    let (mut placed, made) = library(&dir, &session, &db).await?;
    showcase(&dir, &session, &db, &mut placed, &made).await?;
    indexed(&session, "audio", 52).await?;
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
        ui::sign_in(&page, &instance.base, "admin", PASSWORD).await?;
        for (name, path) in [("home", "/audio")] {
            page.goto(&format!("{}{path}", instance.base)).await?;
            page.locator(".audio-workspace").wait_for().await?;
            page.screenshot(t.screenshot(&format!("audio-{name}-{size}.png")), false)
                .await?;
        }
        context.close().await?;
    }
    db.disconnect();
    Ok(())
}
