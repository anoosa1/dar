//! Calls in Discord's direct messages, in the conversation itself, and the card of a call that
//! rings. WhatsApp's calls only show: they are answered on the phone.

use std::collections::BTreeSet;
use std::time::Duration;

use leptos::prelude::*;
use leptos::task::spawn_local;
use send_wrapper::SendWrapper;
use serde_json::json;
use wasm_bindgen::JsValue;

use super::super::model::{BASE, ChatAvatar, ChatThread, ChatVoiceCall, ChatVoiceMember};
use super::super::presence::{Face, Ring};
use super::watch::{WatchButtons, WatchedVideos};
use super::{
    Controls, MicState, VoiceHub, js_call, js_construct, js_get, js_set, state_label,
    voice_initials,
};
use crate::api;
use crate::icons::Icon;
use crate::pim::avatar_hue;

/// Who is in the call of a direct message, or is being called.
fn members_of(hub: VoiceHub, thread: &ChatThread) -> Vec<ChatVoiceMember> {
    hub.snapshot.with(|s| {
        let calls = s
            .accounts
            .get(&thread.account_id)
            .and_then(|v| v.servers.get(""));
        calls
            .and_then(|c| c.get(&thread.jid))
            .cloned()
            .unwrap_or_default()
    })
}

/// This account's call, if it is the one of that chat.
fn call_of(hub: VoiceHub, thread: &ChatThread) -> Option<ChatVoiceCall> {
    hub.snapshot.with(|s| {
        let call = s.accounts.get(&thread.account_id)?.call.clone()?;
        (call.server_id.is_empty() && call.channel_id == thread.jid).then_some(call)
    })
}

/// Calls the people of a direct message.
#[component]
pub fn CallButton(
    #[prop(into)] thread: Signal<Option<ChatThread>>,
    on_notice: Callback<String>,
) -> impl IntoView {
    let hub = expect_context::<VoiceHub>();
    let busy = RwSignal::new(false);
    let free = Memo::new(move |_| {
        thread.with(|t| {
            t.as_ref()
                .is_some_and(|t| call_of(hub, t).is_none() && members_of(hub, t).is_empty())
        })
    });
    let start = move |_| {
        let Some(thread) = thread.get_untracked() else {
            return;
        };
        busy.set(true);
        spawn_local(async move {
            let done = hub.join(thread.account_id, thread.id, false, true).await;
            busy.try_set(false);
            if let Err(message) = done {
                on_notice.try_run(message);
            }
        });
    };
    move || {
        free.get().then(|| {
            view! {
                <button type="button" class="icon-button" aria-label="Call" title="Call" disabled=move || busy.get() on:click=start>
                    <Icon name="phone"/>
                </button>
            }
        })
    }
}

/// The call that goes on in a direct message, at the top of the conversation.
#[component]
pub fn CallBar(
    #[prop(into)] thread: Signal<Option<ChatThread>>,
    on_notice: Callback<String>,
) -> impl IntoView {
    let hub = expect_context::<VoiceHub>();
    let busy = RwSignal::new(false);
    let members = Memo::new(move |_| {
        thread.with(|t| t.as_ref().map(|t| members_of(hub, t)).unwrap_or_default())
    });
    let call = Memo::new(move |_| thread.with(|t| t.as_ref().and_then(|t| call_of(hub, t))));
    let speaking = Memo::new(move |_| hub.snapshot.with(|s| s.speaking.clone()));
    let mic = Memo::new(move |_| hub.snapshot.with(|s| s.mic));
    let account = move || {
        thread.with_untracked(|t| t.as_ref().map(|t| t.account_id.clone()).unwrap_or_default())
    };
    let here = Memo::new(move |_| {
        let id = thread.with(|t| t.as_ref().map(|t| t.account_id.clone()).unwrap_or_default());
        hub.snapshot
            .with(|s| s.accounts.get(&id).is_some_and(|v| v.here))
    });
    let run = move |work: super::super::model::RunFuture| {
        spawn_local(async move {
            if let Err(message) = work.await {
                on_notice.try_run(message);
            }
        });
    };
    let join = move |_| {
        let Some(thread) = thread.get_untracked() else {
            return;
        };
        busy.set(true);
        spawn_local(async move {
            let done = hub.join(thread.account_id, thread.id, false, false).await;
            busy.try_set(false);
            if let Err(message) = done {
                on_notice.try_run(message);
            }
        });
    };
    let account_id = Signal::derive(move || {
        thread.with(|t| t.as_ref().map(|t| t.account_id.clone()).unwrap_or_default())
    });
    let carried = Signal::derive(move || here.get() && call.with(Option::is_some));
    let bar = move || {
        let (list, mine) = (members.get(), call.get());
        if list.is_empty() && mine.is_none() {
            return None;
        }
        let words = match &mine {
            Some(call) => state_label(call),
            None => "A call is going on",
        };
        let is_here = here.get();
        Some(view! {
            <section class="chat-call-bar" aria-label="Call">
                <span class=if mine.is_some() { "chat-voice-status is-connected" } else { "chat-voice-status" }>
                    <Icon name="phone"/><b>{words}</b>
                </span>
                <People list=list speaking=speaking watch=(is_here && mine.is_some()).then(|| (hub, account()))/>
                {match mine {
                    Some(call) => view! {
                        {(!is_here).then(|| view! {
                            <button type="button" class="secondary-button" on:click=move |_| run(Box::pin(hub.use_here(account())))>"Use this tab"</button>
                        })}
                        <Controls
                            call=call
                            mic=if is_here { mic.get() } else { MicState::On }
                            on_set=Callback::new(move |(muted, deaf)| run(Box::pin(hub.set_self(account(), muted, deaf))))
                            on_leave=Callback::new(move |()| run(Box::pin(hub.leave(account()))))
                        />
                    }.into_any(),
                    None => view! {
                        <button type="button" class="primary-button" disabled=move || busy.get() on:click=join>
                            <Icon name="phone"/>"Join"
                        </button>
                    }.into_any(),
                }}
            </section>
        })
    };
    view! {
        {bar}
        <WatchedVideos hub=hub account=account_id members=members here=carried/>
    }
}

#[component]
fn People(
    list: Vec<ChatVoiceMember>,
    speaking: Memo<BTreeSet<String>>,
    /// The call in which their cameras and screens can be shown.
    watch: Option<(VoiceHub, String)>,
) -> impl IntoView {
    view! {
        <ul class="chat-voice-preview" aria-label="In the call">
            {list.into_iter().map(|m| {
                let status = if m.ringing {
                    Some("ringing\u{2026}")
                } else if m.deafened {
                    Some("deafened")
                } else if m.muted {
                    Some("muted")
                } else {
                    None
                };
                let id = m.id.clone();
                let watch = watch.clone().map(|(hub, account)| view! { <WatchButtons hub=hub account=account member=m.clone()/> });
                let talks = move || speaking.with(|s| s.contains(&id));
                view! {
                    <li class="chat-voice-preview-chip" class:is-speaking=talks class:is-ringing=m.ringing>
                        <span class=format!("chat-voice-avatar contact-initials {}", avatar_hue(&m.id)) aria-hidden="true">{voice_initials(&m.name)}</span>
                        <span class="chat-voice-preview-name">{m.name}</span>
                        {status.map(|s| view! { <span class="chat-voice-preview-status">{" \u{b7} "}{s}</span> })}
                        {watch}
                    </li>
                }
            }).collect_view()}
        </ul>
    }
}

/// Two short notes, if the browser lets this page make a sound.
fn chime(sound: &JsValue) -> Option<()> {
    let number = |v: f64| JsValue::from_f64(v);
    let now = js_get(sound, "currentTime").as_f64()?;
    for (after, pitch) in [(0.0, 587.0), (0.22, 784.0)] {
        let gain = js_call(sound, "createGain", &[]).ok()?;
        js_set(&js_get(&gain, "gain"), "value", &number(0.07));
        js_call(&gain, "connect", &[js_get(sound, "destination")]).ok()?;
        let tone = js_call(sound, "createOscillator", &[]).ok()?;
        js_set(&js_get(&tone, "frequency"), "value", &number(pitch));
        js_call(&tone, "connect", &[gain]).ok()?;
        js_call(&tone, "start", &[number(now + after)]).ok()?;
        js_call(&tone, "stop", &[number(now + after + 0.18)]).ok()?;
    }
    Some(())
}

/// Rings until the component around it is gone or the effect runs again.
fn ringtone() {
    let Ok(sound) = js_construct("AudioContext", &[]) else {
        return;
    };
    chime(&sound);
    let again = sound.clone();
    let timer = set_interval_with_handle(
        move || {
            chime(&again);
        },
        Duration::from_millis(2400),
    );
    let sound = SendWrapper::new(sound);
    on_cleanup(move || {
        if let Ok(timer) = timer {
            timer.clear();
        }
        let _ = js_call(&sound, "close", &[]);
    });
}

/// A card for each call that rings.
#[component]
pub fn IncomingCalls(
    rings: RwSignal<Vec<Ring>>,
    #[prop(into)] csrf: String,
    /// Shows a chat, by account and thread.
    on_open: Callback<(String, String)>,
    on_notice: Callback<String>,
) -> impl IntoView {
    let hub = expect_context::<VoiceHub>();
    let csrf = StoredValue::new(csrf);
    let any = Memo::new(move |_| rings.with(|r| !r.is_empty()));
    Effect::new(move |_| {
        if any.get() {
            ringtone();
        }
    });
    let hide = move |id: &str| rings.update(|all| all.retain(|r| r.id != id));
    let answer = move |ring: Ring| {
        hide(&ring.id);
        on_open.run((ring.account_id.clone(), ring.thread_id.clone()));
        spawn_local(async move {
            let done = hub
                .join(ring.account_id, ring.thread_id, false, false)
                .await;
            if let Err(message) = done {
                on_notice.try_run(message);
            }
        });
    };
    let decline = move |ring: Ring| {
        hide(&ring.id);
        let csrf = csrf.get_value();
        spawn_local(async move {
            let body = json!({ "accountId": ring.account_id, "id": ring.id });
            let url = format!("{BASE}/calls/decline");
            let done = api::send::<serde_json::Value>(&url, "POST", Some(body), &csrf).await;
            if let Err(error) = done {
                on_notice.try_run(error.message);
            }
        });
    };
    view! {
        <div class="chat-rings">
            <For each=move || rings.get() key=|r| (r.account_id.clone(), r.id.clone()) let:ring>
                {
                    let mut words = if ring.video { "Video call" } else { "Voice call" }.to_owned();
                    if !ring.place.is_empty() {
                        words += &format!(" in {}", ring.place);
                    }
                    if !ring.can_answer {
                        words += " \u{b7} answer it on your phone";
                    }
                    let (taken, declined, hidden) = (ring.clone(), ring.clone(), ring.id.clone());
                    view! {
                        <section class="chat-ring" role="alertdialog" aria-label=format!("{} is calling", ring.name)>
                            <ChatAvatar name=ring.name.clone() group=false face=Face::person(&ring.account_id, &ring.sender)/>
                            <div class="chat-ring-who"><b>{ring.name.clone()}</b><small>{words}</small></div>
                            <button type="button" class="icon-button" aria-label="Hide" title="Hide" on:click=move |_| hide(&hidden)><Icon name="close"/></button>
                            <div class="chat-ring-actions">
                                <button type="button" class="secondary-button" on:click=move |_| decline(declined.clone())><Icon name="phoneOff"/>"Decline"</button>
                                {ring.can_answer.then(|| view! {
                                    <button type="button" class="primary-button" on:click=move |_| answer(taken.clone())><Icon name="phone"/>"Answer"</button>
                                })}
                            </div>
                        </section>
                    }
                }
            </For>
        </div>
    }
}
