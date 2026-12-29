//! Chat for an app on a PC, which signs in with an app password: what it may read and write, what
//! it hears by itself, and that a revoked password ends all of it.

use crate::suites::chat_files::link;
use crate::suites::chat_live::{Live, WAIT};
use crate::suites::chat_more::{encode, get, last, now_ms, post};
use crate::suites::comms_support::{until, write_control};
use dar_acceptance::prelude::*;
use std::time::Duration;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

pub const SUITE: Suite = Suite {
    name: "chat-app",
    cases: &[case!(an_app_reads_writes_and_hears, 240)],
};

/// An app password, as an app uses it.
pub struct App {
    pub base: String,
    pub id: String,
    pub header: String,
    pub secret: String,
}

impl App {
    pub async fn new(session: &Session, scope: &str) -> Result<Self> {
        let wish = json!({ "label": "Laptop", "scope": scope });
        let made = session.post("/api/v1/auth/app-passwords", &wish).await?;
        let made = made.expect(201)?.json()?;
        let text = |key: &str| made[key].as_str().context(key).map(str::to_owned);
        let sign_in = format!("admin:{}", text("secret")?);
        Ok(Self {
            secret: text("secret")?,
            base: session.base.clone(),
            id: text("id")?,
            header: format!("Basic {}", dar_acceptance::base64(sign_in.as_bytes())),
        })
    }

    pub async fn ask(
        &self,
        method: &str,
        route: &str,
        body: Option<Value>,
    ) -> Result<(u16, Value)> {
        let address = format!("{}/api/v1/chat{route}", self.base);
        let request = reqwest::Client::new()
            .request(method.parse()?, address)
            .header("authorization", &self.header);
        let request = match &body {
            Some(body) => request.json(body),
            None => request,
        };
        let reply = Reply::from(request.send().await?).await?;
        let value = reply.json().unwrap_or_default();
        Ok((reply.status, value))
    }

    pub async fn live(&self) -> Result<Live> {
        self.live_at("").await
    }

    /// The live connection of an account's voice.
    pub async fn voice(&self, account_id: &str) -> Result<Live> {
        self.live_at(&format!("?accountId={account_id}")).await
    }

    async fn live_at(&self, query: &str) -> Result<Live> {
        let address = format!("{}/api/v1/chat/live{query}", self.base).replacen("http", "ws", 1);
        let mut request = address.into_client_request()?;
        let headers = request.headers_mut();
        headers.insert("authorization", self.header.parse()?);
        Live::with(request).await
    }
}

pub async fn an_app_reads_writes_and_hears(t: &Ctx) -> Result<()> {
    let root = t.temp("chat-app")?;
    let control = t.temp("chat-app-control")?;
    let bridge = instance::fixture_command(
        &control,
        "chat-bridge",
        &[("DAR_FAKE_CHAT_CONTROL", &control.to_string_lossy())],
    )?;
    let config = InstanceConfig {
        chat_bridge: Some(bridge),
        ..InstanceConfig::default()
    };
    let runtime = Instance::isolated(&root, "dar-chat-app", config, true).await?;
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
    let messages = format!("/messages?threadId={}", encode(&sara));
    let writes = |id: &str, text: &str| {
        let message = json!({ "id": id, "chat": sara_jid, "sender": sara_jid, "senderName": "Sara",
            "fromMe": false, "at": now_ms(), "kind": "text", "text": text });
        let news = json!({ "messages": [message] });
        write_control(&control, &whatsapp, "incoming", Some(&news))
    };

    let reader = App::new(&session, "v2 chat:read").await?;
    let writer = App::new(&session, "v2 chat:read chat:write").await?;
    let files = App::new(&session, "v2 files:read files:write").await?;

    // Reading.
    let (status, overview) = reader.ask("GET", "/overview", None).await?;
    assert_eq!(status, 200);
    assert_eq!(overview["accounts"][0]["id"], json!(whatsapp));
    let threads = format!("/threads?accountId={whatsapp}");
    let (status, list) = reader.ask("GET", &threads, None).await?;
    assert_eq!(status, 200);
    assert!(list["threads"].as_array().is_some_and(|l| !l.is_empty()));
    assert_eq!(reader.ask("GET", &messages, None).await?.0, 200);
    assert_eq!(reader.ask("GET", "/changes", None).await?.0, 200);

    // Writing needs the other permission, and another app's password opens nothing.
    let hello = json!({ "threadId": sara, "text": "From the laptop" });
    let before = last(&control, "send");
    let (status, why) = reader.ask("POST", "/send", Some(hello.clone())).await?;
    assert_eq!((status, &why["error"]["code"]), (403, &json!("forbidden")));
    let read = json!({ "threadId": sara });
    assert_eq!(reader.ask("POST", "/read", Some(read)).await?.0, 403);
    assert_eq!(files.ask("GET", "/overview", None).await?.0, 403);
    assert_eq!(last(&control, "send"), before);
    // Not even one that may write links accounts or subscribes a browser.
    for route in [
        "/accounts/link",
        &format!("/accounts/{whatsapp}/unlink"),
        "/push",
    ] {
        let (status, _) = writer.ask("POST", route, Some(json!({}))).await?;
        assert_eq!(status, 404, "{route}");
    }
    // Nor does it work anywhere else in Dar, or from a web page.
    let other = reqwest::Client::new()
        .get(format!("{}/api/v1/files/list", runtime.base))
        .header("authorization", &writer.header)
        .send()
        .await?;
    assert!(matches!(other.status().as_u16(), 401 | 404));
    let page = reqwest::Client::new()
        .get(format!("{}/api/v1/chat/overview", runtime.base))
        .header("authorization", &writer.header)
        .header("origin", &runtime.base)
        .send()
        .await?;
    assert_eq!(page.status().as_u16(), 403);

    let (status, sent) = writer.ask("POST", "/send", Some(hello)).await?;
    assert_eq!(status, 201, "{sent}");
    assert_eq!(last(&control, "send")["text"], json!("From the laptop"));

    // The live connection tells what is new without being asked.
    let mut live = writer.live().await?;
    let known = live.hears("changed").await?["revision"].clone();
    writes("A1", "Can you see this?")?;
    let changed = live.hears("changed").await?;
    assert!(changed["revision"].as_u64() > known.as_u64());
    let (_, changes) = writer
        .ask("GET", &format!("/changes?after={known}"), None)
        .await?;
    assert_eq!(changes["chats"][0]["threadId"], json!(sara));
    writes("A2", "And a notification")?;
    let news = async {
        loop {
            let news = live.hears("news").await?;
            if news["messageId"] == json!("A2") {
                return Ok::<_, Error>(news);
            }
        }
    };
    let news = tokio::time::timeout(WAIT, news).await.context("news")??;
    assert_eq!(
        (&news["threadId"], &news["body"]),
        (&json!(sara), &json!("And a notification"))
    );
    // It can be seen online and typing; an app that only reads can't.
    let mut quiet = reader.live().await?;
    quiet
        .say(json!({ "type": "here", "active": true, "threadId": sara }))
        .await?;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_ne!(last(&control, "online")["on"], json!(true));
    live.say(json!({ "type": "here", "active": true, "threadId": sara }))
        .await?;
    until(
        WAIT,
        "being online",
        || async { Ok::<_, Error>(last(&control, "online")) },
        |e| e["on"] == json!(true),
    )
    .await?;

    // A read chat is told to the page, and the other way around.
    let read = json!({ "threadId": sara });
    post(&session, "/read", read).await?;
    live.hears("changed").await?;

    // Without its password an app is out.
    let revoke = format!("/api/v1/auth/app-passwords/{}", writer.id);
    session.delete(&revoke).await?;
    assert_eq!(writer.ask("GET", "/overview", None).await?.0, 401);
    assert!(writer.live().await.is_err());
    Ok(())
}
