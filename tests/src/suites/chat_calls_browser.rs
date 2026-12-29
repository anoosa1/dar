//! Calls in Chat's page: a card while one rings, and the bar of a call in a direct message.

use crate::suites::chat_calls::ring;
use crate::suites::chat_files::link;
use crate::suites::chat_live::WAIT;
use crate::suites::chat_more::{get, last};
use crate::suites::comms_support::{until, write_control};
use dar_acceptance::prelude::*;

pub const SUITE: Suite = Suite {
    name: "chat-calls-browser",
    cases: &[case!(calls_in_the_page, 240)],
};

pub async fn calls_in_the_page(t: &Ctx) -> Result<()> {
    let root = t.temp("chat-calls-browser")?;
    let control = t.temp("chat-calls-browser-control")?;
    let bridge = instance::fixture_command(
        &control,
        "chat-bridge",
        &[("DAR_FAKE_CHAT_CONTROL", &control.to_string_lossy())],
    )?;
    let config = InstanceConfig {
        chat_bridge: Some(bridge),
        ..InstanceConfig::default()
    };
    let runtime = Instance::isolated(&root, "dar-chat-calls-browser", config, true).await?;
    let base = runtime.base.clone();
    session::setup_admin(&base).await?;
    let api = login(&base).await?;
    until(
        WAIT,
        "the bridge",
        || get(&api, "/overview"),
        |o| o["bridge"]["available"] == json!(true),
    )
    .await?;
    let whatsapp = link(&api, &control, "whatsapp").await?;
    let discord = link(&api, &control, "discord").await?;
    let sara = "15550002222@s.whatsapp.net";

    let browser = Browser::shared().await?;
    let context = browser
        .new_context(ContextOptions::sized(1440, 950))
        .await?;
    let page = context.new_page().await?;
    let errors = page.collect_errors(|text| text.contains("Failed to load resource"));
    page.goto(&format!("{base}/chat?account={whatsapp}"))
        .await?;
    page.get_by_label("Username").fill("admin").await?;
    page.get_by_label("Password").fill(PASSWORD).await?;
    page.get_by_role("button", "Sign in").click().await?;
    page.get_by_role("button", "New chat").wait_for().await?;

    // Two calls at once; the one on WhatsApp has nothing to answer it with.
    write_control(&control, &whatsapp, "ring", Some(&ring("W1", sara, "Sara")))?;
    write_control(
        &control,
        &discord,
        "ring",
        Some(&ring("700", "700", "Lina K")),
    )?;
    let card = page.get_by_role("alertdialog", contains("Sara"));
    card.get_by_text(contains("answer it on your phone"))
        .wait_for()
        .await?;
    let lina = page.get_by_role("alertdialog", contains("Lina K"));
    lina.get_by_role("button", "Answer").wait_for().await?;
    page.wait_for_timeout(300).await;
    page.screenshot(t.screenshot("chat-rings.png"), false)
        .await?;
    card.get_by_role("button", "Decline").click().await?;
    card.wait_for_state(State::Hidden).await?;
    until(
        WAIT,
        "declining",
        || async { Ok::<_, Error>(last(&control, "callDecline")) },
        |e| e["id"] == json!("W1"),
    )
    .await?;

    // Answering opens the chat with the call at its top.
    lina.get_by_role("button", "Answer").click().await?;
    lina.wait_for_state(State::Hidden).await?;
    let bar = page.get_by_role("region", "Call").first();
    bar.get_by_text("Voice connected").wait_for().await?;
    bar.get_by_text("Lina K").wait_for().await?;
    page.wait_for_timeout(300).await;
    page.screenshot(t.screenshot("chat-direct-call.png"), false)
        .await?;

    // Lina's screen and camera are shown side by side.
    let drawn = "() => [...document.querySelectorAll('.chat-voice-video canvas')].filter(c => \
        c.width === 480 && c.getContext('2d').getImageData(200, 100, 1, 1).data[3] === 255).length";
    for (what, count) in [("screen", 1), ("camera", 2)] {
        let label = format!("Watch Lina K\u{2019}s {what}");
        bar.get_by_role("button", label.as_str()).click().await?;
        let title = format!("Lina K\u{2019}s {what}");
        page.get_by_role("figure", title.as_str())
            .wait_for()
            .await?;
        until(
            WAIT,
            "the pictures",
            || async { page.evaluate(drawn).await },
            |n| *n == json!(count),
        )
        .await?;
    }
    page.screenshot(t.screenshot("chat-watching.png"), false)
        .await?;
    let screen = page.get_by_role("figure", contains("screen"));
    screen
        .get_by_role("button", "Stop watching")
        .click()
        .await?;
    screen.wait_for_state(State::Hidden).await?;
    page.set_viewport_size(390, 844).await?;
    page.wait_for_timeout(300).await;
    page.screenshot(t.screenshot("chat-watching-phone.png"), false)
        .await?;
    page.set_viewport_size(1440, 950).await?;
    bar.get_by_role("button", "Leave voice").click().await?;

    // The same in a voice channel, which has a page of its own.
    page.get_by_role("button", contains("Lounge"))
        .first()
        .click()
        .await?;
    page.get_by_role("button", "Join voice").click().await?;
    page.get_by_role("button", "Watch Lina K\u{2019}s camera")
        .click()
        .await?;
    until(
        WAIT,
        "the camera",
        || async { page.evaluate(drawn).await },
        |n| *n == json!(1),
    )
    .await?;
    page.screenshot(t.screenshot("chat-watching-channel.png"), false)
        .await?;
    page.get_by_role("button", "Leave voice")
        .first()
        .click()
        .await?;
    page.goto(&format!("{base}/chat?account={discord}")).await?;
    page.get_by_text(contains("Hopping into Lounge later?"))
        .first()
        .click()
        .await?;
    let start = page.get_by_role("button", "Call");
    start.wait_for().await?;

    // Calling someone shows that they are being called, until they answer.
    start.click().await?;
    let waits = bar.get_by_text(contains("ringing"));
    waits.wait_for().await?;
    assert_eq!(last(&control, "voiceJoin")["start"], json!(true));
    page.set_viewport_size(390, 844).await?;
    page.wait_for_timeout(300).await;
    page.screenshot(t.screenshot("chat-direct-call-phone.png"), false)
        .await?;
    write_control(&control, &discord, "answered", None)?;
    waits.wait_for_state(State::Hidden).await?;
    let wide = page
        .evaluate("() => document.documentElement.scrollWidth > innerWidth")
        .await?;
    assert_eq!(wide, json!(false), "nothing scrolls sideways at 390 px");
    assert_eq!(*errors.lock().unwrap(), Vec::<String>::new());
    Ok(())
}
