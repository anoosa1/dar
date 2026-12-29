//! Chat's web page while things happen: pictures, who is online or typing, what the user's own
//! writing tells others, loading only what changed, and the settings for it.

use crate::suites::chat_files::link;
use crate::suites::chat_more::{last, now_ms};
use crate::suites::comms_support::{FeedServer, read_bridge_log, until, write_control};
use dar_acceptance::prelude::*;
use std::time::Duration;

pub const SUITE: Suite = Suite {
    name: "chat-live-browser",
    cases: &[case!(the_page_shows_what_happens, 300)],
};

const WAIT: Duration = Duration::from_secs(20);
const SARA: &str = "15550002222@s.whatsapp.net";
const FAMILY: &str = "120363000000000001@g.us";
const MAMA: &str = "15550004444@s.whatsapp.net";

pub async fn the_page_shows_what_happens(t: &Ctx) -> Result<()> {
    let root = t.temp("chat-live-browser")?;
    let control = t.temp("chat-live-browser-control")?;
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
    let runtime = Instance::isolated(&root, "dar-chat-live-browser", config, true).await?;
    let base = runtime.base.clone();
    session::setup_admin(&base).await?;
    let api = login(&base).await?;
    until(
        WAIT,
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
    // One kind of control waits until the bridge took the last one of its kind.
    let tell = |account: &str, kind: &str, data: Value| {
        let (control, account, kind) = (control.clone(), account.to_owned(), kind.to_owned());
        async move {
            let file = control.join(format!("{account}.{kind}.json"));
            until(
                WAIT,
                "the bridge to listen",
                || async { Ok::<_, Error>(file.exists()) },
                |there| !there,
            )
            .await?;
            write_control(&control, &account, &kind, Some(&data))
        }
    };
    for (account, id) in [
        (&whatsapp, SARA),
        (&whatsapp, MAMA),
        (&discord, "900"),
        (&discord, "200"),
    ] {
        let picture = json!({ "id": id, "url": format!("{}/shared.png", site.site) });
        tell(account, "avatar", picture).await?;
    }
    let chat_at = |account: &str, chat: &str| {
        let chat = chat.replace('@', "%40");
        format!("{base}/chat?account={account}&chat={account}%2F{chat}")
    };

    let browser = Browser::shared().await?;
    let mut options = ContextOptions::sized(1440, 950);
    options.permissions = vec!["notifications".into()];
    let context = browser.new_context(options).await?;
    let page = context.new_page().await?;
    let errors = page.collect_errors(|text| text.contains("Failed to load resource"));
    page.goto(&chat_at(&whatsapp, SARA)).await?;
    page.get_by_label("Username").fill("admin").await?;
    page.get_by_label("Password").fill(PASSWORD).await?;
    page.get_by_role("button", "Sign in").click().await?;
    let chat = page.get_by_role("complementary", contains("Sara"));
    let head = chat.locator(".chat-who");
    let field = chat.get_by_label(contains("Message Sara"));
    chat.get_by_text(contains("The place"))
        .first()
        .wait_for()
        .await?;
    let logged = |method: &'static str, key: &'static str, value: Value| {
        let control = control.clone();
        async move {
            until(
                WAIT,
                &format!("{method} {key}={value}"),
                || async { Ok::<_, Error>(last(&control, method)) },
                |e| e[key] == value,
            )
            .await
        }
    };

    // The page in front of the user makes the accounts online and asks about Sara.
    until(
        WAIT,
        "both accounts online",
        || async { Ok::<_, Error>(read_bridge_log(&control)) },
        |log| {
            [&whatsapp, &discord].iter().all(|a| {
                log.iter().any(|e| {
                    e["method"] == json!("online")
                        && e["on"] == json!(true)
                        && e["account"] == json!(a)
                })
            })
        },
    )
    .await?;
    logged("watch", "chat", json!(SARA)).await?;

    // Pictures cover the initials, in the list and above the chat.
    chat.locator(".chat-conversation-head .chat-face.is-shown")
        .wait_for()
        .await?;
    let row = page
        .locator(".chat-row")
        .filter_has_text("Sara Haddad")
        .first();
    row.locator(".chat-face.is-shown").wait_for().await?;

    let online = |account: &str, chat: &str, state: &str, seen: f64| {
        let people = json!([{ "chat": chat, "state": state, "lastSeen": seen }]);
        let event = json!({ "event": "presence", "data": { "people": people } });
        tell(account, "event", event)
    };
    let typing = |account: &str, chat: &str, sender: &str, name: &str| {
        let data =
            json!({ "chat": chat, "sender": sender, "name": name, "on": true, "voice": false });
        tell(account, "event", json!({ "event": "typing", "data": data }))
    };
    online(&whatsapp, SARA, "online", 0.0).await?;
    head.get_by_text("Online").wait_for().await?;
    row.locator(".chat-dot").wait_for().await?;
    typing(&whatsapp, SARA, SARA, "Sara Haddad").await?;
    head.get_by_text("Typing\u{2026}").wait_for().await?;
    row.get_by_text("Typing\u{2026}").wait_for().await?;
    typing(&whatsapp, FAMILY, MAMA, "Mama").await?;
    let family = page.locator(".chat-row").filter_has_text("Family").first();
    family
        .get_by_text("Mama is typing\u{2026}")
        .wait_for()
        .await?;
    page.screenshot(t.screenshot("chat-typing.png"), false)
        .await?;

    // The message ends it, and nothing but that chat and the list loads again.
    let loads = "() => performance.getEntriesByType('resource').filter(e => e.name.includes('/chat/messages?')).length";
    let before = page.evaluate(loads).await?;
    let says = |chat: &str, sender: &str, name: &str, id: &str, text: &str| {
        let message = json!({ "id": id, "chat": chat, "sender": sender, "senderName": name,
            "fromMe": false, "at": now_ms(), "kind": "text", "text": text });
        tell(&whatsapp, "incoming", json!({ "messages": [message] }))
    };
    says(FAMILY, MAMA, "Mama", "F1", "Lunch at two").await?;
    family.get_by_text("Lunch at two").wait_for().await?;
    assert_eq!(
        page.evaluate(loads).await?,
        before,
        "the open chat is as it was"
    );
    says(SARA, SARA, "Sara Haddad", "S1", "On my way").await?;
    chat.locator(".chat-message")
        .filter_has_text("On my way")
        .wait_for()
        .await?;
    head.get_by_text("Online").wait_for().await?;

    // What the user writes is told while it lasts, and again when the field is empty.
    field.press_sequentially("See").await?;
    let told = logged("typing", "on", json!(true)).await?;
    assert_eq!(told["chat"], json!(SARA));
    field.fill("").await?;
    logged("typing", "on", json!(false)).await?;
    online(&whatsapp, SARA, "offline", now_ms() as f64 - 60_000.0).await?;
    head.get_by_text(contains("Last seen ")).wait_for().await?;

    // The group names who types and shows its members' pictures.
    family.locator(".chat-row-btn").click().await?;
    let group = page.get_by_role("complementary", contains("Family"));
    group
        .locator(".chat-message-avatar .chat-face.is-shown")
        .first()
        .wait_for()
        .await?;
    typing(&whatsapp, FAMILY, MAMA, "Mama").await?;
    group
        .locator(".chat-who")
        .get_by_text("Mama is typing\u{2026}")
        .wait_for()
        .await?;
    page.screenshot(t.screenshot("chat-typing-group.png"), false)
        .await?;

    // Settings: notifications for this browser, and what others see.
    page.get_by_role("button", "Chat settings")
        .first()
        .click()
        .await?;
    let sheet = page.get_by_role("dialog", contains("Chat settings"));
    sheet.get_by_role("tab", "Notifications").click().await?;
    sheet
        .get_by_role("switch", contains("New messages"))
        .wait_for()
        .await?;
    let types = sheet.get_by_role("switch", contains("Show when I am typing"));
    types.click().await?;
    sheet
        .get_by_text(contains("no longer see when you are typing"))
        .wait_for()
        .await?;
    page.screenshot(t.screenshot("chat-privacy.png"), false)
        .await?;
    page.keyboard().press("Escape").await?;
    let before = last(&control, "typing");
    page.wait_for_timeout(500).await;
    group
        .get_by_label(contains("Message Family"))
        .press_sequentially("Quiet")
        .await?;
    page.wait_for_timeout(700).await;
    assert_eq!(last(&control, "typing"), before);

    // Discord has more states, and servers have pictures.
    page.goto(&chat_at(&discord, "700")).await?;
    let lina = page.get_by_role("complementary", contains("Lina"));
    lina.get_by_text(contains("Hopping"))
        .first()
        .wait_for()
        .await?;
    page.locator(".chat-server-mark .chat-face.is-shown")
        .first()
        .wait_for()
        .await?;
    online(&discord, "700", "dnd", 0.0).await?;
    lina.locator(".chat-who")
        .get_by_text("Do not disturb")
        .wait_for()
        .await?;
    page.screenshot(t.screenshot("chat-live-discord.png"), false)
        .await?;

    // On a phone's screen.
    page.set_viewport_size(390, 844).await?;
    page.goto(&chat_at(&whatsapp, FAMILY)).await?;
    group
        .locator(".chat-message-avatar .chat-face.is-shown")
        .first()
        .wait_for()
        .await?;
    typing(&whatsapp, FAMILY, MAMA, "Mama").await?;
    online(&whatsapp, SARA, "online", 0.0).await?;
    group
        .locator(".chat-who")
        .get_by_text("Mama is typing\u{2026}")
        .wait_for()
        .await?;
    page.screenshot(t.screenshot("chat-live-phone.png"), false)
        .await?;
    group.get_by_role("button", "Back to chats").click().await?;
    family
        .get_by_text("Mama is typing\u{2026}")
        .wait_for()
        .await?;
    page.wait_for_timeout(300).await;
    page.screenshot(t.screenshot("chat-live-phone-list.png"), false)
        .await?;
    let wide = page
        .evaluate("() => document.documentElement.scrollWidth > innerWidth")
        .await?;
    assert_eq!(wide, json!(false), "nothing scrolls sideways at 390 px");
    assert_eq!(*errors.lock().unwrap(), Vec::<String>::new());
    site.close();
    Ok(())
}
