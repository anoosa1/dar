//! Files in Chat: uploading them, sending photos, documents and voice notes through both platforms,
//! what happens when that fails, and messages with several files.

use crate::suites::comms_support::{make_png, read_bridge_log, until, write_control};
use dar_acceptance::prelude::*;
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const SUITE: Suite = Suite {
    name: "chat-files",
    cases: &[case!(files_travel_through_chat, 240)],
};

const WAIT: Duration = Duration::from_secs(20);

fn encode(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

/// A second of a tone that gets louder, as 16-bit mono WAV.
fn wav() -> Vec<u8> {
    let rate = 8000u32;
    let sound: Vec<u8> = (0..rate)
        .flat_map(|i| {
            let phase = f64::from(i) * 440.0 * std::f64::consts::TAU / f64::from(rate);
            let loud = 20_000.0 * f64::from(i) / f64::from(rate);
            ((phase.sin() * loud) as i16).to_le_bytes()
        })
        .collect();
    let mut out = b"RIFF".to_vec();
    out.extend((36 + sound.len() as u32).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    out.extend(1u16.to_le_bytes());
    out.extend(1u16.to_le_bytes());
    out.extend(rate.to_le_bytes());
    out.extend((rate * 2).to_le_bytes());
    out.extend(2u16.to_le_bytes());
    out.extend(16u16.to_le_bytes());
    out.extend(b"data");
    out.extend((sound.len() as u32).to_le_bytes());
    out.extend(sound);
    out
}

async fn raw(session: &Session, method: &str, route: &str, body: Option<&Value>) -> Result<Reply> {
    let path = format!("/api/v1/chat{route}");
    match body {
        Some(b) => session.send_json(method, &path, b).await,
        None => Reply::from(session.request(method, &path).send().await?).await,
    }
}

async fn call(session: &Session, method: &str, route: &str, body: Option<&Value>) -> Result<Value> {
    let reply = raw(session, method, route, body).await?;
    ensure!(
        (200..300).contains(&reply.status),
        "{method} {route}: {} {}",
        reply.status,
        reply.text()
    );
    reply.json()
}

pub async fn add(
    session: &Session,
    name: &str,
    mime: &str,
    wish: &str,
    bytes: Vec<u8>,
) -> Result<Value> {
    let path = format!(
        "/api/v1/chat/uploads?name={}&type={}&as={wish}",
        encode(name),
        encode(mime)
    );
    let reply = session.request("POST", &path).body(bytes).send().await?;
    let reply = Reply::from(reply).await?;
    ensure!(
        reply.status == 201,
        "{name}: {} {}",
        reply.status,
        reply.text()
    );
    reply.json()
}

/// Links an account of the stand-in bridge and returns its ID when its chats are there.
pub async fn link(session: &Session, control: &Path, platform: &str) -> Result<String> {
    let body = json!({ "platform": platform });
    let linked = call(session, "POST", "/accounts/link", Some(&body)).await?;
    let id = linked["accountId"]
        .as_str()
        .context("accountId")?
        .to_owned();
    let route = format!("/accounts/{id}/link");
    until(
        WAIT,
        "a code",
        || call(session, "GET", &route, None),
        |s| s["state"] == json!("qr"),
    )
    .await?;
    write_control(control, &id, "pair", None)?;
    until(
        WAIT,
        "the account",
        || call(session, "GET", "/overview", None),
        |o| {
            o["accounts"].as_array().is_some_and(|all| {
                all.iter().any(|a| {
                    a["id"] == json!(id)
                        && a["state"] == json!("connected")
                        // It is connected a moment before its first chats arrive.
                        && a["syncedAt"].as_f64().is_some_and(|at| at > 0.0)
                        && a["importing"] != json!(true)
                })
            })
        },
    )
    .await?;
    Ok(id)
}

fn sends(control: &Path) -> Vec<Value> {
    read_bridge_log(control)
        .into_iter()
        .filter(|e| e["method"] == json!("send"))
        .collect()
}

pub async fn files_travel_through_chat(t: &Ctx) -> Result<()> {
    let root = t.temp("chat-files")?;
    let control = t.temp("chat-files-control")?;
    let bridge = instance::fixture_command(
        &control,
        "chat-bridge",
        &[("DAR_FAKE_CHAT_CONTROL", &control.to_string_lossy())],
    )?;
    let config = InstanceConfig {
        chat_bridge: Some(bridge),
        ..InstanceConfig::default()
    };
    let runtime = Instance::isolated(&root, "dar-chat-files", config, true).await?;
    session::setup_admin(&runtime.base).await?;
    let session = login(&runtime.base).await?;
    until(
        WAIT,
        "the bridge",
        || call(&session, "GET", "/overview", None),
        |o| o["bridge"]["available"] == json!(true),
    )
    .await?;
    let whatsapp = link(&session, &control, "whatsapp").await?;
    let sara = format!("{whatsapp}/15550002222@s.whatsapp.net");
    let messages = |thread: &str| {
        let (session, route) = (
            session.clone(),
            format!("/messages?threadId={}", encode(thread)),
        );
        async move {
            let page = call(&session, "GET", &route, None).await?;
            Ok::<_, Error>(page["messages"].as_array().cloned().unwrap_or_default())
        }
    };
    let file = |thread: &str, message: &Value, index: usize| {
        let route = format!(
            "/media?threadId={}&messageId={}&index={index}",
            encode(thread),
            encode(message["messageId"].as_str().unwrap_or_default())
        );
        let session = session.clone();
        async move { raw(&session, "GET", &route, None).await }
    };
    let settled = |all: &Vec<Value>| all.iter().all(|m| m["status"] != json!("pending"));

    // A photo and a document with a text: WhatsApp gets two messages, the photo as a JPEG.
    let png = make_png(64, 48);
    let photo = add(&session, "photo.png", "image/png", "", png.clone()).await?;
    assert_eq!(
        (&photo["kind"], &photo["width"], &photo["height"]),
        (&json!("image"), &json!(64), &json!(48))
    );
    let pdf = b"%PDF-1.4 a menu".to_vec();
    let menu = add(&session, "menu.pdf", "application/pdf", "", pdf.clone()).await?;
    let body = json!({ "threadId": sara, "text": "Look", "uploads": [photo["uploadId"], menu["uploadId"]], "quotedId": "H1" });
    let before = messages(&sara).await?.len();
    let first = call(&session, "POST", "/send", Some(&body)).await?;
    assert_eq!(first["status"], json!("pending"));
    assert_eq!(first["files"][0]["fileName"], json!("photo.png"));
    let all = until(
        WAIT,
        "both files",
        || messages(&sara),
        |all| all.len() == before + 2 && settled(all),
    )
    .await?;
    let (picture, paper) = (&all[before], &all[before + 1]);
    assert_eq!(
        (
            &picture["kind"],
            &picture["text"],
            &picture["status"],
            &picture["quotedId"]
        ),
        (
            &json!("image"),
            &json!("Look"),
            &json!("sent"),
            &json!("H1")
        )
    );
    assert_eq!(
        (
            &paper["kind"],
            &paper["text"],
            &paper["fileName"],
            &paper["quotedId"]
        ),
        (
            &json!("document"),
            &json!(""),
            &json!("menu.pdf"),
            &json!("")
        )
    );
    let log = sends(&control);
    assert_eq!(log.len(), 2);
    let sent = &log[0]["files"][0];
    assert_eq!(
        (
            &sent["inside"],
            &sent["sizeMatches"],
            &sent["mime"],
            &sent["thumb"]
        ),
        (
            &json!(true),
            &json!(true),
            &json!("image/jpeg"),
            &json!(true)
        )
    );
    assert!(
        sent["starts"]
            .as_str()
            .unwrap_or_default()
            .starts_with("ffd8")
    );
    assert_eq!(log[1]["files"][0]["starts"], json!("25504446"));
    assert!(log[1]["files"][0].get("blobId").is_none());

    // What Dar keeps is what was given to it, and an upload goes out once.
    let kept = file(&sara, picture, 0).await?;
    assert_eq!((kept.status, kept.body.as_slice()), (200, png.as_slice()));
    assert_eq!(file(&sara, paper, 0).await?.body.as_slice(), pdf.as_slice());
    assert_eq!(
        raw(&session, "POST", "/send", Some(&body)).await?.status,
        404
    );

    // The prepared copies are gone afterwards.
    until(
        WAIT,
        "the prepared copies to go",
        || async {
            Ok(walk(&root)
                .into_iter()
                .filter(|p| p.contains(".out"))
                .collect::<Vec<_>>())
        },
        Vec::is_empty,
    )
    .await?;

    // A voice note becomes Opus with its loudness.
    let note = add(&session, "note.wav", "audio/wav", "voice", wav()).await?;
    assert_eq!(
        (&note["kind"], &note["seconds"]),
        (&json!("voice"), &json!(1))
    );
    call(
        &session,
        "POST",
        "/send",
        Some(&json!({ "threadId": sara, "uploads": [note["uploadId"]] })),
    )
    .await?;
    until(
        WAIT,
        "the voice note",
        || messages(&sara),
        |all| all.len() == before + 3 && settled(all),
    )
    .await?;
    let voice = sends(&control).pop().context("voice")?["files"][0].clone();
    assert_eq!(
        (&voice["mime"], &voice["starts"], &voice["waveform"]),
        (&json!("audio/ogg"), &json!("4f676753"), &json!(64))
    );

    // A file WhatsApp refuses stays with the message, to be tried again or thrown away.
    let bad = add(&session, "fail.txt", "text/plain", "", b"no".to_vec()).await?;
    call(
        &session,
        "POST",
        "/send",
        Some(&json!({ "threadId": sara, "uploads": [bad["uploadId"]] })),
    )
    .await?;
    let all = until(
        WAIT,
        "the failure",
        || messages(&sara),
        |all| all.len() == before + 4 && settled(all),
    )
    .await?;
    let failed = all.last().context("failed")?.clone();
    assert_eq!(failed["status"], json!("failed"));
    let which = json!({ "threadId": sara, "messageId": failed["messageId"] });
    let tried = sends(&control).len();
    assert_eq!(
        call(&session, "POST", "/retry", Some(&which)).await?["status"],
        json!("pending")
    );
    until(
        WAIT,
        "the second try",
        || messages(&sara),
        |all| settled(all) && sends(&control).len() == tried + 1,
    )
    .await?;
    assert_eq!(
        sends(&control).pop().context("retry")?["files"][0]["sizeMatches"],
        json!(true)
    );
    call(&session, "POST", "/discard", Some(&which)).await?;
    assert_eq!(messages(&sara).await?.len(), before + 3);
    assert_eq!(file(&sara, &failed, 0).await?.status, 404);

    // Uploads belong to who made them, and a message needs a text or a file.
    let mine = add(&session, "a.txt", "text/plain", "", b"a".to_vec()).await?;
    let other = login(&runtime.base).await?;
    for (who, body, status) in [
        (
            &other,
            json!({ "threadId": sara, "uploads": [mine["uploadId"]] }),
            404,
        ),
        (&session, json!({ "threadId": sara, "uploads": [] }), 400),
        (
            &session,
            json!({ "threadId": sara, "uploads": vec![mine["uploadId"].clone(); 11] }),
            400,
        ),
    ] {
        assert_eq!(
            raw(who, "POST", "/send", Some(&body)).await?.status,
            status,
            "{body}"
        );
    }

    // Discord keeps several files in one message; one of them comes from Dar's Files.
    let discord = link(&session, &control, "discord").await?;
    let general = format!("{discord}/911");
    let stored = session::upload(&session, "from-files.txt", b"kept in Files").await?;
    let from_files = call(
        &session,
        "POST",
        "/uploads/fromFiles",
        Some(&json!({ "fileId": stored.file_id })),
    )
    .await?;
    assert_eq!(from_files["fileName"], json!("from-files.txt"));
    for text in ["three files", "echo three files"] {
        let photo = add(&session, "photo.png", "image/png", "", png.clone()).await?;
        let more = add(&session, "notes.txt", "text/plain", "", b"notes".to_vec()).await?;
        let last = if text == "three files" {
            from_files["uploadId"].clone()
        } else {
            add(
                &session,
                "z.txt",
                "text/plain",
                "",
                b"kept in Files".to_vec(),
            )
            .await?["uploadId"]
                .clone()
        };
        let body = json!({ "threadId": general, "text": text, "uploads": [photo["uploadId"], more["uploadId"], last] });
        call(&session, "POST", "/send", Some(&body)).await?;
        let all = until(
            WAIT,
            text,
            || messages(&general),
            |all| settled(all) && all.iter().any(|m| m["text"] == json!(text)),
        )
        .await?;
        let same: Vec<_> = all.iter().filter(|m| m["text"] == json!(text)).collect();
        assert_eq!(
            same.len(),
            1,
            "one message, also when Discord's copy comes back"
        );
        let sent = sends(&control).pop().context("discord send")?;
        assert_ne!(sent["id"], same[0]["messageId"], "Discord's own ID is kept");
        assert_eq!(sent["files"].as_array().map(Vec::len), Some(3));
        assert_eq!(sent["files"][0]["starts"], json!("89504e47"), "as it is");
        for (i, want) in [png.as_slice(), b"notes", b"kept in Files"]
            .iter()
            .enumerate()
        {
            let got = file(&general, same[0], i).await?;
            assert_eq!(
                (got.status, got.body.as_slice()),
                (200, *want),
                "file {i} of {text}"
            );
        }
        assert_eq!(file(&general, same[0], 3).await?.status, 404);
    }

    // Someone else's message with two files shows both; the second is fetched on its own.
    write_control(
        &control,
        &discord,
        "incoming",
        Some(
            &json!({ "messages": [{ "id": "1300000000000000031", "chat": "911", "sender": "200", "senderName": "lina.k", "fromMe": false, "at": now_ms(),
            "kind": "document", "text": "both", "fileName": "a.zip", "media": { "mime": "application/zip", "size": 5 },
            "more": [{ "kind": "document", "fileName": "rack.png", "media": { "mime": "image/png", "size": 5 } }] }] }),
        ),
    )?;
    let all = until(
        WAIT,
        "Lina's files",
        || messages(&general),
        |all| all.iter().any(|m| m["text"] == json!("both")),
    )
    .await?;
    let both = all
        .iter()
        .find(|m| m["text"] == json!("both"))
        .context("both")?;
    assert_eq!(both["files"].as_array().map(Vec::len), Some(2));
    assert_eq!(both["files"][1]["fileName"], json!("rack.png"));
    let got = file(&general, both, 1).await?;
    assert_eq!(
        (got.status, got.body.as_slice()),
        (200, make_png(4, 3).as_slice())
    );
    let saved = call(
        &session,
        "POST",
        "/save",
        Some(&json!({ "threadId": general, "messageId": both["messageId"], "index": 1 })),
    )
    .await?;
    assert!(saved.to_string().contains("rack"), "{saved}");
    Ok(())
}

fn walk(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .filter_map(std::result::Result::ok)
        .flat_map(|e| {
            let mut found = vec![e.path().to_string_lossy().into_owned()];
            if e.path().is_dir() {
                found.extend(walk(&e.path()));
            }
            found
        })
        .collect()
}
