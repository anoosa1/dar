//! Chat's web page beyond text: naming people while writing, link previews, polls, contacts,
//! forwarding, stars, stickers, a server's emoji and GIFs, on a wide screen and a phone's.

use crate::suites::chat_files::link;
use crate::suites::chat_more::now_ms;
use crate::suites::comms_support::{FeedServer, read_bridge_log, until, write_control};
use dar_acceptance::prelude::*;
use std::time::Duration;

pub const SUITE: Suite = Suite {
    name: "chat-more-browser",
    cases: &[case!(more_than_text_in_the_page, 300)],
};

const FAMILY: &str = "120363000000000001@g.us";
const MAMA: &str = "15550004444@s.whatsapp.net";

pub async fn more_than_text_in_the_page(t: &Ctx) -> Result<()> {
    let root = t.temp("chat-more-browser")?;
    let control = t.temp("chat-more-browser-control")?;
    let bridge = instance::fixture_command(
        &control,
        "chat-bridge",
        &[("DAR_FAKE_CHAT_CONTROL", &control.to_string_lossy())],
    )?;
    let config = InstanceConfig {
        chat_bridge: Some(bridge),
        news_allow_private_networks: true,
        ..InstanceConfig::default()
    };
    let site = FeedServer::start().await?;
    let runtime = Instance::isolated(&root, "dar-chat-more-browser", config, true).await?;
    let base = runtime.base.clone();
    session::setup_admin(&base).await?;
    let api = login(&base).await?;
    until(
        Duration::from_secs(20),
        "the bridge",
        || async {
            let reply = api.request("GET", "/api/v1/chat/overview").send().await?;
            Reply::from(reply).await?.json()
        },
        |o| o["bridge"]["available"] == json!(true),
    )
    .await?;
    let whatsapp = link(&api, &control, "whatsapp").await?;
    let discord = link(&api, &control, "discord").await?;

    let browser = Browser::shared().await?;
    let context = browser
        .new_context(ContextOptions::sized(1440, 950))
        .await?;
    let page = context.new_page().await?;
    let errors = page.collect_errors(|text| text.contains("Failed to load resource"));
    page.goto(&format!(
        "{base}/chat?account={whatsapp}&chat={whatsapp}%2F{}",
        FAMILY.replace('@', "%40")
    ))
    .await?;
    page.get_by_label("Username").fill("admin").await?;
    page.get_by_label("Password").fill(PASSWORD).await?;
    page.get_by_role("button", "Sign in").click().await?;
    let chat = page.get_by_role("complementary", contains("Family"));
    let out = chat.locator(".chat-message.is-out");
    let field = chat.get_by_label(contains("Message Family"));
    chat.get_by_text(contains("Eid mubarak"))
        .first()
        .wait_for()
        .await?;

    // Typing @ offers the group's members; Enter takes one and sends nothing yet.
    field.press_sequentially("Salam @ma").await?;
    let offered = page.get_by_role("option", contains("Mama"));
    offered.wait_for().await?;
    page.screenshot(t.screenshot("chat-mention.png"), false)
        .await?;
    field.press("Enter").await?;
    assert_eq!(field.input_value().await?, "Salam @Mama ");
    field.press_sequentially("and all").await?;
    field.press("Enter").await?;
    out.filter_has_text("Salam")
        .locator(".chat-mention")
        .filter_has_text("@Mama")
        .wait_for()
        .await?;

    // A poll: the third answer's field appears once two are written.
    chat.get_by_role("button", "Attach").click().await?;
    page.get_by_role("menuitem", "Poll").click().await?;
    let dialog = page.get_by_role("dialog", contains("New poll"));
    dialog
        .get_by_label(contains("Question"))
        .fill("Where?")
        .await?;
    dialog.get_by_label("Answer 1").fill("Home").await?;
    dialog.get_by_label("Answer 2").fill("Garden").await?;
    dialog.get_by_label("Answer 3").fill("Beach").await?;
    page.wait_for_timeout(200).await;
    page.screenshot(t.screenshot("chat-poll-dialog.png"), false)
        .await?;
    dialog.get_by_role("button", "Send poll").click().await?;
    out.filter_has_text("Garden").wait_for().await?;

    // Voting in someone else's.
    let poll = json!({ "id": "P1", "chat": FAMILY, "sender": MAMA, "senderName": "Mama", "fromMe": false, "at": now_ms(), "kind": "poll", "text": "Lunch?",
        "details": { "forwarded": 1, "poll": { "options": [{ "id": "aa", "text": "Rice and a long answer that has to break somewhere" }, { "id": "bb", "text": "Fish" }], "max": 1 } } });
    let vote = json!({ "id": "V1", "chat": FAMILY, "sender": MAMA, "senderName": "Mama", "fromMe": false, "at": now_ms(), "kind": "change", "target": "P1", "details": { "vote": { "ids": ["bb"] } } });
    let people = json!({ "id": "C1", "chat": FAMILY, "sender": MAMA, "senderName": "Mama", "fromMe": false, "at": now_ms(), "kind": "contact", "text": "Uncle Omar",
        "details": { "people": [{ "name": "Uncle Omar", "phones": ["+15550008888"] }] } });
    let place = json!({ "id": "L9", "chat": FAMILY, "sender": MAMA, "senderName": "Mama", "fromMe": false, "at": now_ms(), "kind": "location", "text": "The garden",
        "details": { "place": { "lat": 24.7, "lon": 46.6, "address": "King Fahd Road" } } });
    write_control(
        &control,
        &whatsapp,
        "incoming",
        Some(&json!({ "messages": [poll, vote, people, place] })),
    )?;
    let fish = chat.get_by_role("button", contains("Fish, 1 vote"));
    fish.click().await?;
    chat.get_by_role("button", contains("Fish, 2 votes"))
        .wait_for()
        .await?;
    chat.get_by_role("button", "Message Uncle Omar")
        .wait_for()
        .await?;
    chat.get_by_text("King Fahd Road").wait_for().await?;
    page.screenshot(t.screenshot("chat-poll.png"), false)
        .await?;

    // Star it, forward it, and find it again among the starred ones.
    let actions = |text: &str| {
        let message = chat.locator(".chat-message").filter_has_text(text);
        async move {
            message.hover().await?;
            message
                .get_by_role("button", contains("Message actions"))
                .click()
                .await
        }
    };
    actions("Eid mubarak").await?;
    page.get_by_role("menuitem", "Star").click().await?;
    chat.locator(".chat-message")
        .filter_has_text("Eid mubarak")
        .locator(".chat-mark")
        .wait_for()
        .await?;
    actions("Eid mubarak").await?;
    page.get_by_role("menuitem", contains("Forward"))
        .click()
        .await?;
    let dialog = page.get_by_role("dialog", contains("Forward to"));
    dialog
        .get_by_role("button", contains("Sara Haddad"))
        .click()
        .await?;
    dialog
        .get_by_role("button", contains("#nixos"))
        .click()
        .await?;
    page.wait_for_timeout(200).await;
    page.screenshot(t.screenshot("chat-forward.png"), false)
        .await?;
    dialog
        .get_by_role("button", "Forward to 2 chats")
        .click()
        .await?;
    page.locator(".chat-toast")
        .filter_has_text("Forwarded")
        .wait_for()
        .await?;
    let sent = read_bridge_log(&control)
        .into_iter()
        .filter(|e| e["method"] == json!("send") && e["text"] == json!("Eid mubarak"))
        .count();
    assert_eq!(sent, 2);

    // A link shows what it leads to before it is sent, and after.
    page.get_by_role("button", regex("Sara Haddad"))
        .first()
        .click()
        .await?;
    let sara = page.get_by_role("complementary", contains("Sara Haddad"));
    let field = sara.get_by_label(contains("Message Sara Haddad"));
    field
        .fill(&format!("Try {}/shared tonight", site.site))
        .await?;
    let bar = sara.locator(".chat-link-bar");
    bar.get_by_text("Soup of the day").wait_for().await?;
    page.screenshot(t.screenshot("chat-link-bar.png"), false)
        .await?;
    field.press("Enter").await?;
    let card = sara.locator(".chat-message.is-out .chat-card");
    card.get_by_text("Soup of the day").wait_for().await?;
    page.wait_for_function("() => document.querySelector('.chat-card img')?.naturalWidth === 120")
        .await?;
    assert_eq!(bar.count().await?, 0);
    page.screenshot(t.screenshot("chat-link-card.png"), false)
        .await?;

    // The starred list opens the other chat at its message.
    sara.get_by_role("button", contains("Actions for"))
        .click()
        .await?;
    page.get_by_role("menuitem", "Starred messages")
        .click()
        .await?;
    page.get_by_role("list", "Starred messages")
        .get_by_role("button", contains("Eid mubarak"))
        .click()
        .await?;
    chat.locator(".chat-message:is(.is-flash, .is-found)")
        .filter_has_text("Eid mubarak")
        .wait_for()
        .await?;

    // Discord: a server's own emoji and stickers, GIFs, and what others post.
    let at = now_ms();
    let messages = json!([
        { "id": "1300000000000000051", "chat": "911", "sender": "200", "senderName": "lina.k", "fromMe": false, "at": at, "kind": "text", "text": "See https://nixos.org @Anas :party: in #nixos",
          "details": { "refs": [{ "kind": "user", "id": "100", "name": "Anas" }, { "kind": "emoji", "id": "55", "name": "party" }, { "kind": "channel", "id": "912", "name": "nixos" }],
            "cards": [{ "kind": "link", "url": "https://nixos.org", "site": "NixOS", "title": "Declarative builds and deployments", "text": "Nix is a tool that takes a unique approach to package management and system configuration.", "image": format!("{}/shared.png", site.site), "width": 120, "height": 90 }] } },
        { "id": "1300000000000000052", "chat": "911", "sender": "300", "senderName": "tarek", "fromMe": false, "at": at + 1, "kind": "text", "text": format!("{}/shared.png", site.site),
          "details": { "cards": [{ "kind": "image", "url": format!("{}/shared.png", site.site), "image": format!("{}/shared.png", site.site), "width": 120, "height": 90 }] } }
    ]);
    write_control(
        &control,
        &discord,
        "incoming",
        Some(&json!({ "messages": messages })),
    )?;
    page.goto(&format!(
        "{base}/chat?account={discord}&chat={discord}%2F911"
    ))
    .await?;
    let chat = page.get_by_role("complementary", contains("general"));
    let field = chat.get_by_label(contains("Message #general"));
    chat.locator(".chat-mention")
        .filter_has_text("#nixos")
        .wait_for()
        .await?;
    page.wait_for_function(
        "() => document.querySelector('.chat-photo img[src*=\"/picture\"]')?.naturalWidth === 120",
    )
    .await?;
    page.screenshot(t.screenshot("chat-discord-cards.png"), false)
        .await?;
    chat.get_by_role("button", "Insert emoji").click().await?;
    let picker = chat.get_by_role("group", "Emoji picker");
    picker.get_by_role("button", ":party:").click().await?;
    assert_eq!(field.input_value().await?, ":party: ");
    field.fill("").await?;
    for (tab, pick, shot) in [
        ("Stickers", "Send Nix hug", "chat-stickers.png"),
        ("GIFs", "Send Yes", "chat-gifs.png"),
    ] {
        chat.get_by_role("button", "Insert emoji").click().await?;
        picker.get_by_role("tab", tab).click().await?;
        let choice = picker.get_by_role("button", pick);
        choice.wait_for().await?;
        page.screenshot(t.screenshot(shot), false).await?;
        choice.click().await?;
    }
    until(
        Duration::from_secs(20),
        "the GIF and the sticker",
        || async { Ok(read_bridge_log(&control)) },
        |log| {
            let sent = |f: &dyn Fn(&Value) -> bool| {
                log.iter().any(|e| e["method"] == json!("send") && f(e))
            };
            sent(&|e| e["sticker"] == json!("66"))
                && sent(&|e| e["text"] == json!("https://tenor.com/view/yes-1"))
        },
    )
    .await?;

    // A phone has room for all of it.
    page.set_viewport_size(390, 844).await?;
    page.wait_for_timeout(300).await;
    page.screenshot(t.screenshot("chat-more-phone-discord.png"), false)
        .await?;
    chat.get_by_role("button", "Insert emoji").click().await?;
    page.wait_for_timeout(200).await;
    page.screenshot(t.screenshot("chat-more-phone-picker.png"), false)
        .await?;
    page.goto(&format!(
        "{base}/chat?account={whatsapp}&chat={whatsapp}%2F{}",
        FAMILY.replace('@', "%40")
    ))
    .await?;
    page.get_by_role("button", contains("Fish, 2 votes"))
        .wait_for()
        .await?;
    page.wait_for_timeout(300).await;
    page.screenshot(t.screenshot("chat-more-phone.png"), false)
        .await?;
    let wide = page
        .evaluate("() => document.documentElement.scrollWidth > innerWidth")
        .await?;
    assert_eq!(wide, json!(false), "nothing scrolls sideways at 390 px");
    assert_eq!(*errors.lock().unwrap(), Vec::<String>::new());
    site.close();
    Ok(())
}
