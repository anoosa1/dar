//! Groups, status updates, disappearing messages, threads, forums, members and friend requests:
//! what the runtime lets through to WhatsApp and Discord, and to whom.

use crate::suites::chat_app::App;
use crate::suites::chat_files::link;
use crate::suites::chat_live::WAIT;
use crate::suites::chat_more::{encode, get, last, now_ms, post, raw};
use crate::suites::comms_support::{until, write_control};
use dar_acceptance::prelude::*;
use std::time::Duration;

pub const SUITE: Suite = Suite {
    name: "chat-places",
    cases: &[case!(groups_servers_and_people, 240)],
};

pub async fn groups_servers_and_people(t: &Ctx) -> Result<()> {
    let root = t.temp("chat-places")?;
    let control = t.temp("chat-places-control")?;
    let bridge = instance::fixture_command(
        &control,
        "chat-bridge",
        &[("DAR_FAKE_CHAT_CONTROL", &control.to_string_lossy())],
    )?;
    let config = InstanceConfig {
        chat_bridge: Some(bridge),
        ..InstanceConfig::default()
    };
    let runtime = Instance::isolated(&root, "dar-chat-places", config, true).await?;
    session::setup_admin(&runtime.base).await?;
    let session = login(&runtime.base).await?;
    until(
        WAIT,
        "the bridge",
        || get(&session, "/overview"),
        |o| o["bridge"]["available"] == json!(true),
    )
    .await?;
    let whatsapp = link(&session, &control, "whatsapp").await?;
    let family = format!("{whatsapp}/120363000000000001@g.us");
    let manage = |body: Value| {
        let session = session.clone();
        async move { post(&session, "/manage", body).await }
    };

    // A new group: people by number or ID, and the chat is there at once.
    let people = json!(["+1 555 000 4444", "15550005555@s.whatsapp.net"]);
    let made = manage(
        json!({ "accountId": whatsapp, "action": "createGroup", "name": "Trip", "people": people }),
    )
    .await?;
    assert_eq!(made["thread"]["name"], json!("Trip"));
    assert_eq!(made["left"], json!(["Baba"]));
    let asked = last(&control, "manage");
    assert_eq!(
        asked["people"],
        json!(["15550004444@s.whatsapp.net", "15550005555@s.whatsapp.net"])
    );
    let groups = format!("/threads?accountId={whatsapp}&view=groups");
    let groups = get(&session, &groups).await?;
    assert_eq!(groups["threads"][0]["id"], made["thread"]["id"]);
    manage(json!({ "threadId": family, "action": "promote", "people": people })).await?;
    let asked = last(&control, "manage");
    assert_eq!(asked["chat"], json!("120363000000000001@g.us"));
    let what = format!("/look?threadId={}&what=invite", encode(&family));
    let link_to = get(&session, &what).await?;
    assert!(
        link_to["link"]
            .as_str()
            .is_some_and(|l| l.contains("chat.whatsapp.com"))
    );
    // What the platform refuses is said, and what does not exist is not asked for.
    let leave = json!({ "threadId": family, "action": "leaveGroup" });
    let refused = raw(&session, "POST", "/manage", Some(&leave)).await?;
    assert!(refused.text().contains("Only the group's admins"));
    for wrong in [
        json!({ "threadId": family, "action": "logout" }),
        json!({ "threadId": "someone/else", "action": "rename", "name": "x" }),
        json!({ "accountId": whatsapp, "action": "createGroup", "name": "x", "people": ["12"] }),
    ] {
        let reply = raw(&session, "POST", "/manage", Some(&wrong)).await?;
        assert!((400..500).contains(&reply.status), "{wrong}");
    }

    // Dar's contacts name who is blocked; the bridge only knows the number here.
    let blocked = format!("/look?accountId={whatsapp}&what=blocked");
    let blocked = get(&session, &blocked).await?;
    assert_eq!(blocked["items"][0]["name"], json!("+15550003333"));

    // Status updates are a chat of their own, outside the lists and without notifications.
    let opened = manage(json!({ "accountId": whatsapp, "action": "openStatus" })).await?;
    let status = format!("{whatsapp}/status@broadcast");
    assert_eq!(opened["thread"]["id"], json!(status));
    let sara = "15550002222@s.whatsapp.net";
    let news = |id: &str, chat: &str, expires: i64| {
        json!({ "id": id, "chat": chat, "sender": sara, "senderName": "Sara", "fromMe": false,
            "at": now_ms(), "kind": "text", "text": id, "details": { "expires": expires } })
    };
    let soon = now_ms() + 4_000;
    let later = now_ms() + 86_400_000;
    let messages = json!({ "messages": [
        news("STATUS1", "status@broadcast", later), news("KEPT", sara, later), news("SHORT", sara, soon),
    ] });
    write_control(&control, &whatsapp, "incoming", Some(&messages))?;
    let has = |thread: String, id: &'static str| {
        let session = session.clone();
        async move {
            let route = format!("/messages?threadId={}", encode(&thread));
            let page = get(&session, &route).await?;
            let list = page["messages"].as_array().cloned().unwrap_or_default();
            Ok::<_, Error>(list.iter().any(|m| m["messageId"] == id))
        }
    };
    until(
        WAIT,
        "the status",
        || has(status.clone(), "STATUS1"),
        |x| *x,
    )
    .await?;
    let overview = get(&session, "/overview").await?;
    assert_eq!(overview["accounts"][0]["status"]["unread"], json!(1));
    let chats = get(&session, &format!("/threads?accountId={whatsapp}")).await?;
    assert!(!chats.to_string().contains("status@broadcast"));
    // A message that disappears is gone on time.
    let direct = format!("{whatsapp}/{sara}");
    assert!(has(direct.clone(), "SHORT").await?);
    until(
        WAIT,
        "it to disappear",
        || has(direct.clone(), "SHORT"),
        |x| !*x,
    )
    .await?;
    assert!(has(direct.clone(), "KEPT").await?);
    manage(json!({ "threadId": direct, "action": "disappearing", "seconds": 604_800 })).await?;
    assert_eq!(last(&control, "manage")["seconds"], json!(604_800));

    // An answer to a status update goes to the person who shared it, and to nobody else.
    let answer = json!({ "threadId": status, "text": "Nice", "quotedId": "STATUS1" });
    let answer = post(&session, "/send", answer).await?;
    let sent = last(&control, "send");
    assert_eq!(
        (&sent["chat"], &sent["quotedChat"]),
        (&json!(sara), &json!("status@broadcast"))
    );
    let id = answer["messageId"].as_str().unwrap_or_default().to_owned();
    let page = format!("/messages?threadId={}", encode(&direct));
    let page = get(&session, &page).await?;
    let list = page["messages"].as_array().cloned().unwrap_or_default();
    let there = list.iter().find(|m| m["messageId"] == json!(id));
    assert_eq!(there.map(|m| &m["quotedText"]), Some(&json!("STATUS1")));
    let shared = json!({ "threadId": status, "text": "At home" });
    post(&session, "/send", shared).await?;
    let sent = last(&control, "send");
    assert_eq!(sent["chat"], json!("status@broadcast"));
    assert!(sent["quotedChat"].is_null());

    // Discord: a thread becomes a chat below its channel; the rest is only read.
    let discord = link(&session, &control, "discord").await?;
    let general = format!("{discord}/911");
    let posts = format!("/look?threadId={}&what=posts", encode(&general));
    let posts = get(&session, &posts).await?;
    let open = json!({ "accountId": discord, "action": "openThread", "chat": "940" });
    assert_eq!(posts["items"][0]["name"], json!("Lunch"));
    let thread = manage(open).await?;
    assert_eq!(
        (&thread["thread"]["kind"], &thread["thread"]["topic"]),
        (&json!("thread"), &json!("#general"))
    );
    let members = format!("/look?threadId={}&what=members", encode(&general));
    let members = get(&session, &members).await?;
    assert_eq!(members["groups"][0]["people"][0]["name"], json!("Lina K"));
    assert_eq!(last(&control, "look")["server"], json!("900"));
    let found = format!("/look?threadId={}&what=search&text=back", encode(&general));
    let found = get(&session, &found).await?;
    assert_eq!(found["items"][0]["stored"], json!(false));
    assert_eq!(found["items"][0]["threadId"], json!(general));

    // An app needs the permission to write for changes, and none for looking.
    let reader = App::new(&session, "v2 chat:read").await?;
    let ask = format!("/look?accountId={discord}&what=requests");
    let (code, requests) = reader.ask("GET", &ask, None).await?;
    assert_eq!(
        (code, &requests["incoming"][0]["name"]),
        (200, &json!("omar"))
    );
    let accept = json!({ "accountId": discord, "action": "acceptFriend", "user": "400" });
    assert_eq!(
        reader.ask("POST", "/manage", Some(accept.clone())).await?.0,
        403
    );
    let writer = App::new(&session, "v2 chat:read chat:write").await?;
    assert_eq!(writer.ask("POST", "/manage", Some(accept)).await?.0, 200);
    let people = json!(["15550004444@s.whatsapp.net"]);
    let add = json!({ "threadId": family, "action": "add", "people": people });
    assert_eq!(writer.ask("POST", "/manage", Some(add)).await?.0, 200);
    tokio::time::sleep(Duration::from_millis(50)).await;
    Ok(())
}
