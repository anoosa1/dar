//! What a chat message has besides text and files: mentions, link previews, polls, places, contacts,
//! stickers, stars and pins, on both platforms, and passing messages on between them.

use crate::suites::chat_files::link;
use crate::suites::comms_support::{FeedServer, read_bridge_log, until, write_control};
use dar_acceptance::prelude::*;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const SUITE: Suite = Suite {
    name: "chat-more",
    cases: &[case!(messages_have_more_than_text, 240)],
};

const WAIT: Duration = Duration::from_secs(20);
const MAMA: &str = "15550004444@s.whatsapp.net";
const FAMILY: &str = "120363000000000001@g.us";

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

pub fn encode(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

pub async fn raw(
    session: &Session,
    method: &str,
    route: &str,
    body: Option<&Value>,
) -> Result<Reply> {
    let path = format!("/api/v1/chat{route}");
    match body {
        Some(b) => session.send_json(method, &path, b).await,
        None => Reply::from(session.request(method, &path).send().await?).await,
    }
}

pub async fn get(session: &Session, route: &str) -> Result<Value> {
    let reply = raw(session, "GET", route, None).await?;
    ensure!(
        reply.status == 200,
        "{route}: {} {}",
        reply.status,
        reply.text()
    );
    reply.json()
}

pub async fn post(session: &Session, route: &str, body: Value) -> Result<Value> {
    let reply = raw(session, "POST", route, Some(&body)).await?;
    ensure!(
        (200..300).contains(&reply.status),
        "{route}: {} {}",
        reply.status,
        reply.text()
    );
    reply.json()
}

/// What the bridge was last asked to do.
pub fn last(control: &Path, method: &str) -> Value {
    read_bridge_log(control)
        .into_iter()
        .rfind(|e| e["method"] == json!(method))
        .unwrap_or_default()
}

pub async fn messages_have_more_than_text(t: &Ctx) -> Result<()> {
    let root = t.temp("chat-more")?;
    let control = t.temp("chat-more-control")?;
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
    let runtime = Instance::isolated(&root, "dar-chat-more", config, true).await?;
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
    let family = format!("{whatsapp}/{FAMILY}");
    let sara = format!("{whatsapp}/15550002222@s.whatsapp.net");
    let messages = |thread: &str| {
        let (session, route) = (
            session.clone(),
            format!("/messages?threadId={}", encode(thread)),
        );
        async move {
            let page = get(&session, &route).await?;
            Ok::<_, Error>(page["messages"].as_array().cloned().unwrap_or_default())
        }
    };
    let find = |thread: &str, id: &str| {
        let (all, id) = (messages(thread), id.to_owned());
        async move {
            let mut all = all.await?.into_iter();
            Ok::<_, Error>(
                all.find(|m| m["messageId"] == json!(id))
                    .unwrap_or_default(),
            )
        }
    };

    // Whom a group message can name, and what the bridge gets of it.
    let route = format!("/mentionable?threadId={}&q=ma", encode(&family));
    let named = get(&session, &route).await?;
    assert_eq!(
        named["items"],
        json!([{ "kind": "user", "id": MAMA, "name": "Mama" }])
    );
    let sent = post(
        &session,
        "/send",
        json!({ "threadId": family, "text": "Hi @Mama", "refs": named["items"] }),
    )
    .await?;
    assert_eq!(sent["text"], json!("Hi @Mama"));
    assert_eq!(sent["details"]["refs"][0]["id"], json!(MAMA));
    assert_eq!(
        last(&control, "send")["details"]["refs"][0]["name"],
        json!("Mama")
    );
    let edited = json!({ "threadId": family, "messageId": sent["messageId"], "text": "Hi all" });
    post(&session, "/edit", edited).await?;
    let now = find(&family, sent["messageId"].as_str().unwrap_or_default()).await?;
    assert_eq!(
        (&now["text"], &now["details"]["refs"]),
        (&json!("Hi all"), &Value::Null)
    );

    // Being named counts until the chat is read.
    let chats = format!("/threads?accountId={whatsapp}&view=chats");
    let ann = json!({ "id": "M1", "chat": FAMILY, "sender": MAMA, "senderName": "Mama", "fromMe": false, "at": now_ms(), "kind": "text",
        "text": "@Me come here", "mention": true, "details": { "refs": [{ "kind": "user", "id": "15550001111@s.whatsapp.net", "name": "Me" }] } });
    write_control(
        &control,
        &whatsapp,
        "incoming",
        Some(&json!({ "messages": [ann] })),
    )?;
    until(
        WAIT,
        "the mention",
        || get(&session, &chats),
        |p| {
            p["threads"]
                .as_array()
                .is_some_and(|l| l.iter().any(|t| t["mentions"] == json!(1)))
        },
    )
    .await?;

    // A link's preview: seen before sending, sent along, and its picture comes through Dar.
    let address = format!("{}/shared", site.site);
    let preview = get(&session, &format!("/preview?url={}", encode(&address))).await?;
    assert_eq!(
        (
            &preview["card"]["title"],
            &preview["card"]["site"],
            &preview["card"]["text"]
        ),
        (
            &json!("Soup of the day"),
            &json!("Recipes"),
            &json!("Lentils, cumin & lemon.")
        )
    );
    assert_eq!(preview["card"]["picture"], json!(true));
    let picture = raw(
        &session,
        "GET",
        &format!("/picture?preview={}", encode(&address)),
        None,
    )
    .await?;
    assert_eq!(picture.status, 200);
    assert!(picture.body.starts_with(b"\x89PNG"));
    let text = format!("Try {address}");
    let body = json!({ "threadId": sara, "text": text, "card": address });
    let sent = post(&session, "/send", body).await?;
    assert_eq!(
        sent["details"]["cards"][0]["title"],
        json!("Soup of the day")
    );
    assert!(sent["details"]["cards"][0].get("thumb").is_none());
    let card = last(&control, "send")["details"]["cards"][0].clone();
    assert!(
        card["thumb"].as_str().is_some_and(|t| t.starts_with("/9j")),
        "a small JPEG goes along"
    );
    let shown = format!(
        "/picture?threadId={}&messageId={}&index=0",
        encode(&sara),
        sent["messageId"].as_str().unwrap_or_default()
    );
    assert_eq!(raw(&session, "GET", &shown, None).await?.status, 200);
    let nothing = get(
        &session,
        &format!("/preview?url={}", encode(&format!("{}/gone", site.site))),
    )
    .await?;
    assert_eq!(nothing["card"], Value::Null);
    assert_eq!(
        raw(
            &session,
            "GET",
            "/picture?gif=http%3A%2F%2F127.0.0.1%2F",
            None
        )
        .await?
        .status,
        400,
        "only GIF hosts"
    );

    // Someone's poll: votes come in, and the account's own vote goes out as its whole choice.
    let poll = json!({ "id": "P1", "chat": FAMILY, "sender": MAMA, "senderName": "Mama", "fromMe": false, "at": now_ms(), "kind": "poll",
        "text": "Lunch?", "details": { "poll": { "options": [{ "id": "aa", "text": "Rice" }, { "id": "bb", "text": "Fish" }], "max": 1 } } });
    let vote = |sender: &str, name: &str, id: &str| {
        json!({ "id": format!("V-{name}"), "chat": FAMILY, "sender": sender, "senderName": name, "fromMe": false,
        "at": now_ms(), "kind": "change", "target": "P1", "details": { "vote": { "ids": [id] } } })
    };
    write_control(
        &control,
        &whatsapp,
        "incoming",
        Some(
            &json!({ "messages": [poll, vote(MAMA, "Mama", "aa"), vote("15550005555@s.whatsapp.net", "Baba", "bb")] }),
        ),
    )?;
    let counts = |m: &Value| -> Vec<(u64, bool)> {
        m["details"]["poll"]["options"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|o| {
                (
                    o["count"].as_u64().unwrap_or_default(),
                    o["me"] == json!(true),
                )
            })
            .collect()
    };
    let poll = until(
        WAIT,
        "the votes",
        || find(&family, "P1"),
        |m| counts(m) == [(1, false), (1, false)],
    )
    .await?;
    assert_eq!(
        poll["details"]["poll"]["options"][1]["names"],
        json!(["Baba"])
    );
    post(
        &session,
        "/vote",
        json!({ "threadId": family, "messageId": "P1", "ids": ["aa"] }),
    )
    .await?;
    assert_eq!(counts(&find(&family, "P1").await?), [(2, true), (1, false)]);
    let asked = last(&control, "vote");
    assert_eq!(
        (&asked["options"], &asked["answers"]),
        (&json!(["Rice"]), &json!(["aa"]))
    );
    for ids in [json!(["aa", "bb"]), json!(["cc"])] {
        let body = json!({ "threadId": family, "messageId": "P1", "ids": ids });
        assert_eq!(
            raw(&session, "POST", "/vote", Some(&body)).await?.status,
            400,
            "{body}"
        );
    }
    let body = json!({ "threadId": family, "text": "When?", "poll": { "options": ["Today", "Tomorrow"], "many": true } });
    let mine = post(&session, "/send", body).await?;
    assert_eq!(
        (
            &mine["kind"],
            &mine["details"]["poll"]["max"],
            mine["details"]["poll"]["options"].as_array().map(Vec::len)
        ),
        (&json!("poll"), &json!(0), Some(2))
    );
    let same =
        json!({ "threadId": family, "text": "When?", "poll": { "options": ["Today", "Today"] } });
    assert_eq!(
        raw(&session, "POST", "/send", Some(&same)).await?.status,
        400
    );

    // A place and a contact.
    let body =
        json!({ "threadId": sara, "text": "Office", "place": { "lat": 24.7136, "lon": 46.6753 } });
    let place = post(&session, "/send", body).await?;
    assert_eq!(
        (&place["kind"], &place["details"]["place"]["lat"]),
        (&json!("location"), &json!(24.7136))
    );
    let body = json!({ "threadId": sara, "text": "", "people": [{ "name": "Lina K", "phones": ["+15550007777"] }] });
    let contact = post(&session, "/send", body).await?;
    assert_eq!(
        (&contact["kind"], &contact["text"]),
        (&json!("contact"), &json!("Lina K"))
    );

    // Stars are the account's, pins the chat's.
    let mark = |mark: &str, on: bool| json!({ "threadId": sara, "messageId": "H1", "mark": mark, "on": on, "seconds": 86_400 });
    post(&session, "/mark", mark("star", true)).await?;
    post(&session, "/mark", mark("pin", true)).await?;
    let asked = last(&control, "mark");
    assert_eq!(
        (&asked["mark"], &asked["on"], &asked["seconds"]),
        (&json!("pin"), &json!(true), &json!(86_400))
    );
    let h1 = find(&sara, "H1").await?;
    assert_eq!(
        (&h1["starred"], &h1["pinned"]),
        (&json!(true), &json!(true))
    );
    let starred = format!("/marked?accountId={whatsapp}");
    let pinned = format!("/marked?threadId={}", encode(&sara));
    for route in [&starred, &pinned] {
        let list = get(&session, route).await?;
        assert_eq!(list["items"][0]["message"]["messageId"], json!("H1"));
        assert_eq!(list["items"][0]["thread"]["id"], json!(sara));
    }
    post(&session, "/mark", mark("star", false)).await?;
    assert_eq!(get(&session, &starred).await?["items"], json!([]));

    // Discord: names, a server's own sticker, GIFs, and pins it reports itself.
    let discord = link(&session, &control, "discord").await?;
    let general = format!("{discord}/911");
    let route = format!("/mentionable?threadId={}&q=l", encode(&general));
    let kinds: Vec<Value> = get(&session, &route).await?["items"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| r["kind"].clone())
        .collect();
    assert_eq!(kinds, [json!("user"), json!("channel")]);
    let known = get(
        &session,
        &format!("/expressions?threadId={}", encode(&general)),
    )
    .await?;
    assert_eq!(known["emoji"][0]["name"], json!("party"));
    let body =
        json!({ "threadId": general, "text": "", "sticker": { "id": "66", "name": "Nix hug" } });
    let sticker = post(&session, "/send", body).await?;
    assert_eq!(sticker["kind"], json!("sticker"));
    assert_eq!(last(&control, "send")["details"]["sticker"], json!("66"));
    let gifs = get(
        &session,
        &format!("/gifs?threadId={}&q=yes", encode(&general)),
    )
    .await?;
    assert_eq!(gifs["items"][0]["title"], json!("Yes"));
    let caddy = "1300000000000000011";
    let changed = json!({ "kind": "changes", "messages": [{ "id": caddy, "chat": "911", "sender": "200", "senderName": "lina.k", "fromMe": false, "at": now_ms(),
        "kind": "change", "target": caddy, "details": { "pinned": true, "cards": [{ "kind": "link", "url": "https://caddyserver.com", "title": "Caddy" }] } }] });
    write_control(&control, &discord, "ingest", Some(&changed))?;
    let m = until(
        WAIT,
        "the pin",
        || find(&general, caddy),
        |m| m["pinned"] == json!(true),
    )
    .await?;
    assert_eq!(
        (&m["details"]["cards"][0]["title"], &m["text"]),
        (
            &json!("Caddy"),
            &json!("Anyone moved to the new caddy module?")
        )
    );

    // Passing on: WhatsApp's photo to Discord as a file, its place in words, and Discord's own way
    // between its chats.
    let forward = |thread: &str, message: &str, chats: &[&str]| json!({ "threadId": thread, "messageId": message, "chats": chats });
    post(
        &session,
        "/forward",
        forward(&sara, "H3", &[&general, &family]),
    )
    .await?;
    let whole = |all: &Vec<Value>| {
        all.iter().any(|m| {
            m["text"] == json!("The place")
                && m["status"] == json!("sent")
                && m["files"].as_array().map(Vec::len) == Some(1)
        })
    };
    until(WAIT, "the photo on Discord", || messages(&general), whole).await?;
    let all = until(WAIT, "the photo in the group", || messages(&family), whole).await?;
    let photo = all.iter().find(|m| m["text"] == json!("The place"));
    assert_eq!(
        photo.map(|m| &m["details"]["forwarded"]),
        Some(&json!(1)),
        "someone else's message is marked"
    );
    let place_id = place["messageId"].as_str().unwrap_or_default();
    post(&session, "/forward", forward(&sara, place_id, &[&general])).await?;
    let words = last(&control, "send");
    assert!(
        words["text"]
            .as_str()
            .is_some_and(|t| t.starts_with("Office\nhttps://www.openstreetmap.org/")),
        "{words}"
    );
    let nixos = format!("{discord}/912");
    post(&session, "/forward", forward(&general, caddy, &[&nixos])).await?;
    assert_eq!(
        last(&control, "send")["forward"],
        json!({ "chat": "911", "id": caddy })
    );
    let six = vec![sara.as_str(); 6];
    let too_many = forward(&sara, "H1", &six);
    assert_eq!(
        raw(&session, "POST", "/forward", Some(&too_many))
            .await?
            .status,
        400
    );

    site.close();
    Ok(())
}
