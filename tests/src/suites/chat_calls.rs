//! Calls that ring on WhatsApp and Discord, and calls in Discord's direct messages, as an app on a
//! PC has them.

use crate::suites::chat_app::App;
use crate::suites::chat_files::link;
use crate::suites::chat_live::{Live, WAIT};
use crate::suites::chat_more::{get, last, post, raw};
use crate::suites::comms_support::{until, write_control};
use dar_acceptance::prelude::*;

pub const SUITE: Suite = Suite {
    name: "chat-calls",
    cases: &[case!(calls_ring_and_are_taken, 240)],
};

/// Someone calls, as the bridge says it.
pub fn ring(id: &str, chat: &str, name: &str) -> Value {
    json!({ "id": id, "chat": chat, "sender": "200", "name": name, "on": true })
}

async fn call_is(voice: &mut Live, state: &str) -> Result<Value> {
    loop {
        let told = voice.hears("call").await?;
        if told["call"]["state"] == json!(state) {
            return Ok(told["call"].clone());
        }
    }
}

pub async fn calls_ring_and_are_taken(t: &Ctx) -> Result<()> {
    let root = t.temp("chat-calls")?;
    let control = t.temp("chat-calls-control")?;
    let bridge = instance::fixture_command(
        &control,
        "chat-bridge",
        &[("DAR_FAKE_CHAT_CONTROL", &control.to_string_lossy())],
    )?;
    let config = InstanceConfig {
        chat_bridge: Some(bridge),
        ..InstanceConfig::default()
    };
    let runtime = Instance::isolated(&root, "dar-chat-calls", config, true).await?;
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
    let discord = link(&session, &control, "discord").await?;
    let sara = "15550002222@s.whatsapp.net";
    let lina = format!("{discord}/700");
    let reader = App::new(&session, "v2 chat:read").await?;
    let writer = App::new(&session, "v2 chat:read chat:write").await?;

    // Who calls on WhatsApp is shown, and can be declined once, by someone who may write.
    let mut live = writer.live().await?;
    live.hears("presence").await?;
    write_control(&control, &whatsapp, "ring", Some(&ring("W1", sara, "Sara")))?;
    let rings = live.hears("ring").await?;
    assert_eq!(
        (&rings["on"], &rings["name"], &rings["canAnswer"]),
        (&json!(true), &json!("Sara"), &json!(false))
    );
    assert_eq!(rings["threadId"], json!(format!("{whatsapp}/{sara}")));
    let decline = json!({ "accountId": whatsapp, "id": "W1" });
    let no = |status: u16, reply: (u16, Value)| assert_eq!(status, reply.0, "{}", reply.1);
    let route = "/calls/decline";
    no(403, reader.ask("POST", route, Some(decline.clone())).await?);
    no(200, writer.ask("POST", route, Some(decline.clone())).await?);
    assert_eq!(last(&control, "callDecline")["id"], json!("W1"));
    let over = live.hears("ring").await?;
    assert_eq!((&over["on"], &over["id"]), (&json!(false), &json!("W1")));
    no(404, writer.ask("POST", route, Some(decline)).await?);

    // An app that starts while Discord rings hears it too, and takes the call.
    write_control(
        &control,
        &discord,
        "ring",
        Some(&ring("700", "700", "Lina K")),
    )?;
    live.hears("ring").await?;
    let mut late = reader.live().await?;
    assert_eq!(late.hears("ring").await?["threadId"], json!(lina));
    assert!(reader.voice(&discord).await.is_err());
    let mut voice = writer.voice(&discord).await?;
    let hello = voice.hears("hello").await?;
    assert_eq!(hello["servers"][""]["700"][0]["name"], json!("Lina K"));
    let join = |start: bool| Some(json!({ "threadId": lina, "start": start }));
    no(200, writer.ask("POST", "/voice/join", join(false)).await?);
    assert_eq!(live.hears("ring").await?["on"], json!(false));
    voice.say(json!({ "type": "claim" })).await?;
    let call = call_is(&mut voice, "connected").await?;
    assert_eq!(
        (&call["serverId"], &call["channelId"]),
        (&json!(""), &json!("700"))
    );
    // The microphone is heard by Lina, whose answer is played.
    voice.speak(&[2, 0xfc, 1, 2, 3]).await?;
    let sound = voice.sound().await?;
    assert_eq!(&sound[..9], &[1, 0, 0, 0, 0, 0, 0, 0, 200]);
    assert_eq!(&sound[9..], &[0xfc, 1, 2, 3]);
    // Lina's screen is shown to whoever is in the call. The first picture is a complete one.
    let watch =
        |on: bool| Some(json!({ "accountId": discord, "userId": "200", "screen": true, "on": on }));
    let route = "/voice/watch";
    no(403, reader.ask("POST", route, watch(true)).await?);
    no(200, writer.ask("POST", route, watch(true)).await?);
    let told = call_is(&mut voice, "connected").await?;
    let shown = json!([{ "user": "200", "screen": true }]);
    assert_eq!(told["watching"], shown);
    let picture = voice.sound().await?;
    assert_eq!(&picture[..10], &[4, 0, 0, 0, 0, 0, 0, 0, 200, 1]);
    assert_eq!(&picture[10..15], &[0, 0, 0, 1, 0x67]);
    assert_eq!(voice.sound().await?[9], 0);
    no(200, writer.ask("POST", route, watch(false)).await?);
    let told = call_is(&mut voice, "connected").await?;
    assert_eq!(told["watching"], json!([]));
    let leave = json!({ "accountId": discord });
    no(200, writer.ask("POST", "/voice/leave", Some(leave)).await?);

    // Joining a call that is over starts none. Starting one rings at the other end.
    no(404, writer.ask("POST", "/voice/join", join(false)).await?);
    post(&session, "/voice/join", join(true).unwrap_or_default()).await?;
    assert_eq!(last(&control, "voiceJoin")["start"], json!(true));
    let ringing = async {
        loop {
            let told = voice.hears("voice").await?;
            if told["servers"][""]["700"][1]["ringing"] == json!(true) {
                return Ok::<_, Error>(());
            }
        }
    };
    tokio::time::timeout(WAIT, ringing)
        .await
        .context("nobody rings")??;
    // WhatsApp's chats can't be called from here.
    let sara = json!({ "threadId": format!("{whatsapp}/{sara}"), "start": true });
    let refused = raw(&session, "POST", "/voice/join", Some(&sara)).await?;
    assert_eq!(refused.status, 400);
    Ok(())
}
