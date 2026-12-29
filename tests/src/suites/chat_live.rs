//! What happens in Chat right now: who is online or typing, both ways, people's pictures, what
//! changed since a moment, and notifications for new messages.

use crate::suites::agent_pc::service;
use crate::suites::chat_files::link;
use crate::suites::chat_more::{encode, get, last, now_ms, post, raw};
use crate::suites::comms_support::{FeedServer, until, write_control};
use dar_acceptance::prelude::*;
use futures_util::{SinkExt, StreamExt};
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::{
    Message, client::IntoClientRequest, handshake::client::Request,
};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

pub const SUITE: Suite = Suite {
    name: "chat-live",
    cases: &[case!(pages_and_devices_hear_what_happens, 240)],
};

pub const WAIT: Duration = Duration::from_secs(20);

pub struct Live(WebSocketStream<MaybeTlsStream<TcpStream>>);

impl Live {
    async fn open(session: &Session) -> Result<Self> {
        let address = session.url("/api/v1/chat/live").replacen("http", "ws", 1);
        let mut request = address.into_client_request()?;
        let headers = request.headers_mut();
        headers.insert("cookie", session.cookie.parse()?);
        headers.insert("origin", session.base.parse()?);
        Self::with(request).await
    }

    pub async fn with(request: Request) -> Result<Self> {
        Ok(Self(tokio_tungstenite::connect_async(request).await?.0))
    }

    pub async fn say(&mut self, value: Value) -> Result<()> {
        Ok(self.0.send(Message::text(value.to_string())).await?)
    }

    /// Something like what a microphone hears.
    pub async fn speak(&mut self, frame: &[u8]) -> Result<()> {
        Ok(self.0.send(Message::binary(frame.to_vec())).await?)
    }

    pub async fn sound(&mut self) -> Result<Vec<u8>> {
        let heard = async {
            loop {
                if let Message::Binary(sound) = self.0.next().await.context("the end")?? {
                    return Ok::<_, Error>(sound.to_vec());
                }
            }
        };
        tokio::time::timeout(WAIT, heard)
            .await
            .context("no sound")?
    }

    /// The next thing it hears of a kind.
    pub async fn hears(&mut self, kind: &str) -> Result<Value> {
        let heard = async {
            loop {
                if let Message::Text(text) = self.0.next().await.context("the end")?? {
                    let value: Value = serde_json::from_str(&text)?;
                    if value["type"] == json!(kind) {
                        return Ok::<_, Error>(value);
                    }
                }
            }
        };
        tokio::time::timeout(WAIT, heard)
            .await
            .context(&format!("nothing of {kind}"))?
    }
}

pub async fn pages_and_devices_hear_what_happens(t: &Ctx) -> Result<()> {
    let root = t.temp("chat-live")?;
    let control = t.temp("chat-live-control")?;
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
    let runtime = Instance::isolated(&root, "dar-chat-live", config, true).await?;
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
    let sara_jid = "15550002222@s.whatsapp.net";
    let sara = format!("{whatsapp}/{sara_jid}");
    let family = format!("{whatsapp}/120363000000000001@g.us");
    let event = |name: &str, data: Value| json!({ "event": name, "data": data });
    let happens = |name: &str, data: Value| {
        write_control(&control, &whatsapp, "event", Some(&event(name, data)))
    };
    let asked = |method: &str, wanted: Value| {
        let (control, method) = (control.clone(), method.to_owned());
        async move {
            until(
                WAIT,
                &format!("{method} {wanted}"),
                || async { Ok::<_, Error>(last(&control, &method)) },
                |e| {
                    wanted
                        .as_object()
                        .is_some_and(|w| w.iter().all(|(k, v)| &e[k] == v))
                },
            )
            .await
        }
    };

    // A page that is open but not looked at tells nobody anything.
    let mut page = Live::open(&session).await?;
    page.hears("presence").await?;
    page.say(json!({ "type": "here", "active": false, "threadId": sara }))
        .await?;
    page.say(json!({ "type": "typing", "threadId": sara, "on": true }))
        .await?;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(last(&control, "online"), Value::Null);
    assert_eq!(last(&control, "typing"), Value::Null);

    // Looked at, the account is online and asks about the person in the open chat.
    page.say(json!({ "type": "here", "active": true, "threadId": sara }))
        .await?;
    asked("online", json!({ "account": whatsapp, "on": true })).await?;
    asked("watch", json!({ "chat": sara_jid })).await?;
    page.say(json!({ "type": "typing", "threadId": sara, "on": true }))
        .await?;
    asked(
        "typing",
        json!({ "chat": sara_jid, "on": true, "voice": false }),
    )
    .await?;
    // Only of the chat that is open.
    page.say(json!({ "type": "typing", "threadId": family, "on": false }))
        .await?;

    happens(
        "presence",
        json!({ "people": [{ "chat": sara_jid, "state": "online", "lastSeen": 0 }] }),
    )?;
    let heard = page.hears("presence").await?;
    assert_eq!(heard["people"][&sara]["state"], json!("online"));
    happens(
        "typing",
        json!({ "chat": sara_jid, "sender": sara_jid, "name": "Sara", "on": true, "voice": true }),
    )?;
    let heard = page.hears("typing").await?;
    assert_eq!(
        (&heard["threadId"], &heard["name"], &heard["voice"]),
        (&json!(sara), &json!("Sara"), &json!(true))
    );
    // The message itself ends it.
    write_control(
        &control,
        &whatsapp,
        "incoming",
        Some(
            &json!({ "messages": [{ "id": "T1", "chat": sara_jid, "sender": sara_jid, "senderName": "Sara", "fromMe": false, "at": now_ms(), "kind": "text", "text": "Here" }] }),
        ),
    )?;
    let heard = page.hears("typing").await?;
    assert_eq!(
        (&heard["threadId"], &heard["on"]),
        (&json!(sara), &json!(false))
    );
    assert_eq!(last(&control, "typing")["chat"], json!(sara_jid));
    // A page that opens later knows it too.
    let mut second = Live::open(&session).await?;
    let heard = second.hears("presence").await?;
    assert_eq!(heard["people"][&sara]["state"], json!("online"));

    // Both can be turned off.
    let preferences = "/api/v1/pim/preferences";
    let reply = Reply::from(session.request("GET", preferences).send().await?).await?;
    let etag = reply.header("etag").context("etag")?.to_owned();
    let off = json!({ "chatShowOnline": false, "chatShowTyping": false });
    let saved = session
        .request("PUT", preferences)
        .header("if-match", etag)
        .json(&off)
        .send()
        .await?;
    assert_eq!(saved.status().as_u16(), 200);
    page.say(json!({ "type": "here", "active": true, "threadId": sara }))
        .await?;
    asked("online", json!({ "on": false })).await?;
    let before = last(&control, "typing");
    page.say(json!({ "type": "typing", "threadId": sara, "on": false }))
        .await?;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(last(&control, "typing"), before);

    // Pictures: asked for once, none is not an error, and a new one replaces the old.
    let picture = |id: &str| format!("/picture?accountId={whatsapp}&person={}", encode(id));
    assert_eq!(
        raw(&session, "GET", &picture(sara_jid), None).await?.status,
        204
    );
    write_control(
        &control,
        &whatsapp,
        "avatar",
        Some(&json!({ "id": sara_jid, "url": format!("{}/shared.png", site.site) })),
    )?;
    happens("picture", json!({ "id": sara_jid }))?;
    let heard = page.hears("picture").await?;
    assert_eq!(heard["id"], json!(sara_jid));
    let reply = raw(&session, "GET", &picture(sara_jid), None).await?;
    assert_eq!(reply.status, 200);
    assert_eq!(reply.header("content-type"), Some("image/png"));
    let other = picture(sara_jid).replace(&whatsapp, "11111111-1111-4111-8111-111111111111");
    assert_eq!(raw(&session, "GET", &other, None).await?.status, 404);

    let get_at = |route: String| {
        let session = session.clone();
        async move { get(&session, &route).await }
    };
    // What changed: only the chat with the new message.
    let known = get(&session, "/changes").await?;
    assert_eq!(known["reset"], json!(true));
    let since = |at: &Value| format!("/changes?after={}", at["revision"]);
    assert_eq!(get(&session, &since(&known)).await?["chats"], json!([]));
    let writes = |chat: &str, id: &str, text: &str| {
        let message = json!({ "id": id, "chat": chat, "sender": "15550004444@s.whatsapp.net", "senderName": "Mama",
            "fromMe": false, "at": now_ms(), "kind": "text", "text": text });
        write_control(
            &control,
            &whatsapp,
            "incoming",
            Some(&json!({ "messages": [message] })),
        )
    };
    writes("120363000000000001@g.us", "N1", "Not muted yet?")?;
    let changed = until(
        WAIT,
        "the change",
        || get_at(since(&known)),
        |c| c["chats"].as_array().is_some_and(|l| !l.is_empty()),
    )
    .await?;
    assert_eq!(
        changed["chats"],
        json!([{ "threadId": family, "older": false, "messages": ["N1"] }])
    );

    // Notifications: a browser that asked hears of new messages, but not of a muted chat (Family)
    // or the one in front of the user.
    let (endpoint, mut sent) = service().await?;
    let key = get(&session, "/push").await?;
    assert_eq!(key["key"].as_str().map(str::len), Some(87));
    let device = json!({ "endpoint": endpoint, "keys": { "auth": "BTBZMqHH6r4Tts7J_aSIgg",
        "p256dh": "BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4" } });
    post(&session, "/push", device.clone()).await?;
    writes("120363000000000001@g.us", "N2", "Quiet")?;
    writes(sara_jid, "N3", "In front of you")?;
    let baba = "15550005555@s.whatsapp.net";
    writes(baba, "N4", "Call me")?;
    let (head, _) = tokio::time::timeout(WAIT, sent.recv())
        .await
        .context("a notification")?
        .context("the service")?;
    assert!(head.contains("content-encoding: aes128gcm"), "{head}");
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(sent.try_recv().is_err(), "only one of the three is news");
    let unmute = json!({ "threadId": family, "mutedUntil": 0 });
    post(&session, "/chatSetting", unmute).await?;
    writes("120363000000000001@g.us", "N5", "Now it is news")?;
    tokio::time::timeout(WAIT, sent.recv())
        .await
        .context("a second notification")?;
    let gone = raw(&session, "DELETE", "/push", Some(&device)).await?;
    assert_eq!(
        (gone.status, gone.json()?["used"].clone()),
        (200, json!(false))
    );
    writes(baba, "N6", "Hello?")?;
    until(
        WAIT,
        "the message",
        || {
            get_at(format!(
                "/messages?threadId={}",
                encode(&format!("{whatsapp}/{baba}"))
            ))
        },
        |p| p["messages"].as_array().is_some_and(|l| l.len() == 2),
    )
    .await?;
    assert!(sent.try_recv().is_err());

    // Closing the last page takes the account offline after a moment.
    let reply = Reply::from(session.request("GET", preferences).send().await?).await?;
    let etag = reply.header("etag").context("etag")?.to_owned();
    session
        .request("PUT", preferences)
        .header("if-match", etag)
        .json(&json!({ "chatShowOnline": true }))
        .send()
        .await?;
    page.say(json!({ "type": "here", "active": true, "threadId": "" }))
        .await?;
    asked("online", json!({ "on": true })).await?;
    drop(page);
    asked("online", json!({ "on": false })).await?;
    // An account without a connection knows nobody's state.
    happens("disconnected", json!({}))?;
    let heard = second.hears("presence").await?;
    assert_eq!(heard["people"][&sara]["state"], json!(""));
    site.close();
    Ok(())
}
