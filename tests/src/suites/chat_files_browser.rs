//! Files in Chat's composer: choosing, dropping, taking one from Dar's Files, removing, the grid of
//! several photos on Discord, recording a voice note, and the phone layout.

use crate::suites::chat_files::link;
use crate::suites::comms_support::{make_png, read_bridge_log};
use dar_acceptance::prelude::*;

pub const SUITE: Suite = Suite {
    name: "chat-files-browser",
    cases: &[case!(files_in_the_composer, 240)],
};

pub async fn files_in_the_composer(t: &Ctx) -> Result<()> {
    let fixture = t.fixture().await?;
    let base = fixture.base.clone();
    let control = fixture.chat_control.clone().context("chat control")?;
    let api = login(&base).await?;
    let whatsapp = link(&api, &control, "whatsapp").await?;
    let discord = link(&api, &control, "discord").await?;
    session::upload(&api, "from-files.txt", b"kept in Files").await?;

    let browser = Browser::shared().await?;
    let context = browser
        .new_context(ContextOptions {
            permissions: vec!["microphone".into()],
            ..ContextOptions::sized(1440, 950)
        })
        .await?;
    let page = context.new_page().await?;
    let errors = page.collect_errors(|text| text.contains("Failed to load resource"));
    page.goto(&format!("{base}/chat")).await?;
    page.get_by_label("Username").fill("admin").await?;
    page.get_by_label("Password").fill(PASSWORD).await?;
    page.get_by_role("button", "Sign in").click().await?;
    page.get_by_role("tab", regex("WhatsApp|Personal"))
        .first()
        .click()
        .await?;
    page.get_by_role("button", regex("Sara Haddad"))
        .first()
        .click()
        .await?;
    let chat = page.get_by_role("complementary", contains("Sara Haddad"));
    let log = chat.get_by_role("log", contains("Messages in Sara Haddad"));
    let waiting = chat.get_by_role("list", "Files to send");
    let out = log.locator(".chat-message.is-out");
    log.get_by_text(contains("Yes!")).first().wait_for().await?;

    // The menu offers three sources.
    chat.get_by_role("button", "Attach").click().await?;
    page.get_by_role("menuitem", contains("Photos and videos"))
        .wait_for()
        .await?;
    page.wait_for_timeout(200).await;
    page.screenshot(t.screenshot("chat-attach-menu.png"), false)
        .await?;
    page.get_by_role("menuitem", contains("From Dar's Files"))
        .click()
        .await?;
    let dialog = page.get_by_role("dialog", contains("Attach from Files"));
    dialog
        .get_by_role("button", regex("from-files.txt"))
        .click()
        .await?;
    dialog.get_by_role("button", "Attach").click().await?;
    waiting
        .get_by_text(contains("from-files.txt"))
        .wait_for()
        .await?;

    // Chosen photos show themselves; one is taken out again.
    chat.get_by_label("Choose photos and videos")
        .set_input_files(vec![
            FilePayload::new("one.png", "image/png", make_png(300, 200)),
            FilePayload::new("two.png", "image/png", make_png(200, 300)),
        ])
        .await?;
    waiting
        .get_by_role("button", "Remove two.png")
        .click()
        .await?;
    page.wait_for_function(
        "() => document.querySelectorAll('.chat-outbox li').length === 2 && !document.querySelector('.chat-outbox progress')",
    )
    .await?;
    let field = chat.get_by_label(contains("Message Sara Haddad"));
    field.fill("Two things").await?;
    page.screenshot(t.screenshot("chat-files-ready.png"), false)
        .await?;
    field.press("Enter").await?;
    let photo = out.filter_has_text("Two things");
    photo.get_by_text(contains("Sent")).wait_for().await?;
    out.filter_has_text("from-files.txt")
        .get_by_text(contains("Sent"))
        .wait_for()
        .await?;
    page.wait_for_function(
        "() => document.querySelector('.chat-message.is-out .chat-photo img')?.naturalWidth === 300",
    )
    .await?;
    assert_eq!(waiting.count().await?, 0);
    assert_eq!(field.input_value().await?, "");

    // A dropped file joins the message.
    page.evaluate(
        "() => {
            const data = new DataTransfer();
            data.items.add(new File(['dropped'], 'dropped.txt', { type: 'text/plain' }));
            const chat = document.querySelector('.chat-conversation');
            for (const kind of ['dragover', 'drop'])
                chat.dispatchEvent(new DragEvent(kind, { dataTransfer: data, bubbles: true, cancelable: true }));
        }",
    )
    .await?;
    waiting
        .get_by_text(contains("dropped.txt"))
        .wait_for()
        .await?;
    waiting
        .get_by_role("button", "Remove dropped.txt")
        .click()
        .await?;

    // With nothing written, the button records; what is said goes out as a voice note.
    chat.get_by_role("button", "Record voice message")
        .click()
        .await?;
    chat.get_by_text(contains("Recording 0:01"))
        .wait_for()
        .await?;
    page.screenshot(t.screenshot("chat-recording.png"), false)
        .await?;
    chat.get_by_role("button", "Discard recording")
        .click()
        .await?;
    chat.get_by_role("button", "Record voice message")
        .click()
        .await?;
    chat.get_by_text(contains("Recording 0:01"))
        .wait_for()
        .await?;
    chat.get_by_role("button", "Send voice message")
        .click()
        .await?;
    out.filter_has(&page.get_by_role("group", "Voice message"))
        .get_by_text(contains("Sent"))
        .wait_for()
        .await?;
    let sent: Vec<Value> = read_bridge_log(&control)
        .into_iter()
        .filter(|e| e["method"] == json!("send"))
        .collect();
    let voice = &sent.last().context("voice")?["files"][0];
    assert_eq!(
        (&voice["mime"], &voice["starts"], &voice["account"]),
        (&json!("audio/ogg"), &json!("4f676753"), &Value::Null)
    );
    assert_eq!(sent.last().context("voice")?["account"], json!(whatsapp));

    // Discord: three photos and a file are one message, the photos in a grid.
    page.goto(&format!(
        "{base}/chat?account={discord}&chat={discord}%2F700"
    ))
    .await?;
    let chat = page.get_by_role("complementary", contains("Lina K"));
    chat.get_by_label("Choose files")
        .set_input_files(vec![
            FilePayload::new("a.png", "image/png", make_png(300, 200)),
            FilePayload::new("b.png", "image/png", make_png(200, 300)),
            FilePayload::new("c.png", "image/png", make_png(400, 200)),
            FilePayload::new("plan.txt", "text/plain", b"plan".to_vec()),
        ])
        .await?;
    page.wait_for_function(
        "() => document.querySelectorAll('.chat-outbox li').length === 4 && !document.querySelector('.chat-outbox progress')",
    )
    .await?;
    chat.get_by_role("button", "Send").click().await?;
    page.wait_for_function(
        "() => document.querySelectorAll('.chat-photo-grid .chat-photo img').length === 3 && document.querySelector('.chat-photo-grid').parentElement.querySelector('.chat-file')",
    )
    .await?;
    let grid = chat.locator(".chat-message.is-out");
    grid.hover().await?;
    grid.get_by_role("button", contains("Message actions"))
        .click()
        .await?;
    page.get_by_role("menuitem", "Download").click().await?;
    page.get_by_role("menuitem", "plan.txt").wait_for().await?;
    page.keyboard().press("Escape").await?;
    page.wait_for_timeout(200).await;
    page.screenshot(t.screenshot("chat-files-discord.png"), false)
        .await?;

    // A phone has room for all of it.
    page.set_viewport_size(390, 844).await?;
    chat.get_by_label("Choose files")
        .set_input_files(vec![
            FilePayload::new(
                "a-rather-long-name-of-a-file.pdf",
                "application/pdf",
                b"%PDF".to_vec(),
            ),
            FilePayload::new("b.png", "image/png", make_png(200, 300)),
        ])
        .await?;
    page.wait_for_function("() => document.querySelectorAll('.chat-outbox li').length === 2")
        .await?;
    page.wait_for_timeout(300).await;
    page.screenshot(t.screenshot("chat-files-phone.png"), false)
        .await?;
    let wide = page
        .evaluate("() => document.documentElement.scrollWidth > innerWidth")
        .await?;
    assert_eq!(wide, json!(false), "nothing scrolls sideways at 390 px");
    assert_eq!(*errors.lock().unwrap(), Vec::<String>::new());
    Ok(())
}
