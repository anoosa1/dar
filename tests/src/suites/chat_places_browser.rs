//! Chat's web page around the chats: a new group and what its admins change, status updates,
//! blocking, and Discord's threads, forums, members, profiles, requests and server settings.

use crate::suites::chat_files::link;
use crate::suites::chat_more::{last, now_ms};
use crate::suites::comms_support::{until, write_control};
use dar_acceptance::prelude::*;
use std::time::Duration;

pub const SUITE: Suite = Suite {
    name: "chat-places-browser",
    cases: &[case!(groups_servers_and_people_in_the_page, 300)],
};

pub async fn groups_servers_and_people_in_the_page(t: &Ctx) -> Result<()> {
    let root = t.temp("chat-places-browser")?;
    let control = t.temp("chat-places-browser-control")?;
    let bridge = instance::fixture_command(
        &control,
        "chat-bridge",
        &[("DAR_FAKE_CHAT_CONTROL", &control.to_string_lossy())],
    )?;
    let config = InstanceConfig {
        chat_bridge: Some(bridge),
        ..InstanceConfig::default()
    };
    let runtime = Instance::isolated(&root, "dar-chat-places-browser", config, true).await?;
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
    let asked = |action: &'static str| {
        let control = control.clone();
        async move {
            until(
                Duration::from_secs(20),
                action,
                || async { Ok(last(&control, "manage")) },
                |e| e["action"] == json!(action),
            )
            .await
        }
    };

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

    // A new group with a number typed by hand opens at once, and says who could not be added.
    page.get_by_role("button", "New chat").click().await?;
    page.get_by_role("button", contains("New group"))
        .click()
        .await?;
    let pane = page.locator("[data-editor-pane]");
    pane.get_by_label("Group name").fill("Trip").await?;
    pane.get_by_label("People").fill("+1 555 000 4444").await?;
    pane.get_by_role("button", contains("Number as typed"))
        .click()
        .await?;
    pane.get_by_role("list", "Chosen people")
        .get_by_text("+1 555 000 4444")
        .wait_for()
        .await?;
    page.screenshot(t.screenshot("chat-new-group.png"), false)
        .await?;
    pane.get_by_role("button", "Create group").click().await?;
    page.get_by_role("complementary", contains("Trip"))
        .wait_for()
        .await?;
    page.locator(".chat-toast")
        .filter_has_text("Baba could not be added")
        .wait_for()
        .await?;

    // Its info: the invite link, the rules, and what an admin can do about the members.
    page.get_by_role("button", "Chat info").click().await?;
    let info = page.locator(".chat-info");
    info.get_by_role("button", "Invite link").click().await?;
    info.get_by_text("https://chat.whatsapp.com/AbCdEfGhIjKl")
        .wait_for()
        .await?;
    info.get_by_label("Only admins write").click().await?;
    assert_eq!(asked("announce").await?["on"], json!(true));
    info.get_by_role("button", "Edit name and description")
        .click()
        .await?;
    info.get_by_label("Name").fill("Trip north").await?;
    info.get_by_role("button", "Save").click().await?;
    // The stand-in group is called Family, so only what was changed is sent.
    until(
        Duration::from_secs(20),
        "the new name",
        || async { Ok(last(&control, "manage")) },
        |e| e["name"] == json!("Trip north"),
    )
    .await?;
    page.wait_for_timeout(300).await;
    page.screenshot(t.screenshot("chat-group-info.png"), false)
        .await?;
    info.get_by_role("tab", "Members").click().await?;
    info.get_by_role("button", "Add people").wait_for().await?;
    info.get_by_role("button", "Actions for Baba")
        .click()
        .await?;
    page.get_by_role("menuitem", "Make admin").click().await?;
    assert_eq!(
        asked("promote").await?["people"],
        json!(["15550005555@s.whatsapp.net"])
    );
    page.screenshot(t.screenshot("chat-group-members.png"), false)
        .await?;

    // What contacts share for a day; an answer goes to the one who shared it.
    let sara = "15550002222@s.whatsapp.net";
    let shared = json!({ "messages": [{ "id": "STATUS1", "chat": "status@broadcast", "sender": sara, "senderName": "Sara Haddad", "fromMe": false,
        "at": now_ms(), "kind": "text", "text": "At the sea", "details": { "expires": now_ms() + 80_000_000 } }] });
    write_control(&control, &whatsapp, "incoming", Some(&shared))?;
    page.get_by_role("navigation", "Chat views")
        .get_by_role("button", contains("Status"))
        .click()
        .await?;
    let status = page.get_by_role("complementary", contains("Status"));
    let message = status
        .locator(".chat-message")
        .filter_has_text("At the sea");
    message.wait_for().await?;
    message.hover().await?;
    message
        .get_by_role("button", contains("Message actions"))
        .click()
        .await?;
    page.get_by_role("menuitem", "Reply").click().await?;
    let field = status.get_by_label(contains("Message Status"));
    field.fill("Enjoy it").await?;
    page.screenshot(t.screenshot("chat-status.png"), false)
        .await?;
    field.press("Enter").await?;
    page.locator(".chat-toast")
        .filter_has_text("Sent to Sara Haddad alone")
        .wait_for()
        .await?;
    assert_eq!(last(&control, "send")["chat"], json!(sara));

    // Blocking asks first.
    page.get_by_role("button", regex("Sara Haddad"))
        .first()
        .click()
        .await?;
    info.get_by_role("button", contains("Block"))
        .click()
        .await?;
    let sure = page.get_by_role("dialog", contains("Block this person?"));
    sure.get_by_role("button", "Block").click().await?;
    assert_eq!(asked("block").await?["user"], json!(sara));

    // Discord: who is here, and one of them.
    page.goto(&format!(
        "{base}/chat?account={discord}&chat={discord}%2F911"
    ))
    .await?;
    let general = page.get_by_role("complementary", contains("general"));
    general.get_by_text(contains("caddy")).wait_for().await?;
    page.get_by_role("button", "Channel info").click().await?;
    info.get_by_role("tab", "Members").click().await?;
    info.get_by_text("and 1198 more in this server")
        .wait_for()
        .await?;
    page.screenshot(t.screenshot("chat-server-members.png"), false)
        .await?;
    info.get_by_role("button", contains("Lina K"))
        .click()
        .await?;
    pane.get_by_text("Homelab Club").wait_for().await?;
    page.screenshot(t.screenshot("chat-profile.png"), false)
        .await?;
    page.keyboard().press("Escape").await?;
    pane.wait_for_state(State::Hidden).await?;

    // The server's settings, and a search that reaches what Dar does not have.
    info.get_by_role("tab", "Overview").click().await?;
    info.get_by_role("button", contains("Server notifications"))
        .click()
        .await?;
    pane.get_by_text("Only mentions").first().wait_for().await?;
    pane.get_by_label("Search on Discord").fill("back").await?;
    pane.get_by_role("button", "Search").click().await?;
    pane.get_by_text("Far back").wait_for().await?;
    page.screenshot(t.screenshot("chat-server.png"), false)
        .await?;
    pane.get_by_role("button", "Save").click().await?;
    assert_eq!(asked("serverSettings").await?["notify"], json!("mentions"));

    // A thread below a message becomes a chat below its channel.
    let message = general.locator(".chat-message").filter_has_text("caddy");
    message.hover().await?;
    message
        .get_by_role("button", contains("Message actions"))
        .click()
        .await?;
    page.get_by_role("menuitem", contains("New thread"))
        .click()
        .await?;
    pane.get_by_label(contains("Name")).fill("Lunch").await?;
    pane.get_by_role("button", "Create").click().await?;
    page.get_by_role("complementary", contains("Lunch"))
        .wait_for()
        .await?;
    assert_eq!(
        asked("createThread").await?["message"],
        json!("1300000000000000011")
    );
    page.get_by_role("button", regex("^Thread Lunch"))
        .wait_for()
        .await?;

    // A forum shows its posts in place of messages.
    page.get_by_role("button", regex("^Forum help"))
        .click()
        .await?;
    let forum = page.get_by_role("complementary", contains("help"));
    forum
        .get_by_role("list", "Posts")
        .get_by_text("Where?")
        .wait_for()
        .await?;
    page.wait_for_timeout(200).await;
    page.screenshot(t.screenshot("chat-forum.png"), false)
        .await?;
    forum.get_by_role("button", "New post").click().await?;
    forum.get_by_label("Title").fill("No sound").await?;
    forum.get_by_label("Text").fill("Which driver?").await?;
    forum.get_by_role("button", "Post").click().await?;
    assert_eq!(asked("createPost").await?["text"], json!("Which driver?"));

    // Requests of people who want to be friends.
    page.get_by_role("button", "New message").click().await?;
    page.get_by_role("button", contains("Add a friend"))
        .click()
        .await?;
    pane.get_by_text("omar").wait_for().await?;
    pane.get_by_role("button", "Accept").click().await?;
    assert_eq!(asked("acceptFriend").await?["user"], json!("400"));
    page.screenshot(t.screenshot("chat-requests.png"), false)
        .await?;

    // On a phone's width too.
    page.set_viewport_size(390, 844).await?;
    page.goto(&format!(
        "{base}/chat?account={discord}&chat={discord}%2F952"
    ))
    .await?;
    page.get_by_role("list", "Posts").wait_for().await?;
    page.screenshot(t.screenshot("chat-forum-phone.png"), false)
        .await?;
    page.goto(&format!(
        "{base}/chat?account={whatsapp}&chat={whatsapp}%2F120363000000000001%40g.us"
    ))
    .await?;
    page.get_by_role("button", "Chat info").click().await?;
    info.get_by_role("button", "Invite link").click().await?;
    info.get_by_text(contains("AbCdEfGhIjKl"))
        .wait_for()
        .await?;
    page.wait_for_timeout(300).await;
    page.screenshot(t.screenshot("chat-group-phone.png"), true)
        .await?;
    let wide = page
        .evaluate("() => document.documentElement.scrollWidth > innerWidth")
        .await?;
    assert_eq!(wide, json!(false), "nothing scrolls sideways at 390 px");
    assert_eq!(*errors.lock().unwrap(), Vec::<String>::new());
    Ok(())
}
