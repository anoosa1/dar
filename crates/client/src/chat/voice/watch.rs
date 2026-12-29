//! Cameras and shared screens of a call: the buttons that show them, and the pictures, which are
//! H.264 decoded by the browser onto a canvas.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use leptos::html::{Canvas, Figure};
use leptos::prelude::*;
use leptos::task::spawn_local;
use send_wrapper::SendWrapper;
use wasm_bindgen::JsValue;
use wasm_bindgen::closure::Closure;

use super::super::model::{ChatVoiceMember, ChatWatched};
use super::{VoiceHub, has_global, js_call, js_construct, js_get, js_obj, js_set, perf_now};
use crate::icons::Icon;

/// Takes the pictures of one camera or screen, and whether each is complete by itself.
pub(super) type Sink = Rc<dyn Fn(bool, &[u8])>;

/// The codec's name for WebCodecs, from the settings that every complete picture begins with.
fn codec_of(picture: &[u8]) -> Option<String> {
    let at = picture
        .windows(5)
        .position(|w| w[..4] == [0, 0, 0, 1] && w[4] & 0x1f == 7)?;
    let [profile, limits, level] = picture.get(at + 5..at + 8)?.try_into().ok()?;
    Some(format!("avc1.{profile:02x}{limits:02x}{level:02x}"))
}

struct Player {
    decoder: JsValue,
    codec: RefCell<String>,
    /// Whether the next picture has to be a complete one.
    waits: Rc<Cell<bool>>,
    asked: Cell<f64>,
    count: Cell<f64>,
    _output: Closure<dyn FnMut(JsValue)>,
    _error: Closure<dyn FnMut(JsValue)>,
}

impl Player {
    /// Draws on `canvas`; `on_picture` hears of every picture.
    fn new(canvas: JsValue, on_picture: impl Fn() + 'static) -> Option<Self> {
        let paint = js_call(&canvas, "getContext", &["2d".into()]).ok()?;
        let output = Closure::<dyn FnMut(JsValue)>::new(move |frame: JsValue| {
            for (side, of) in [("width", "displayWidth"), ("height", "displayHeight")] {
                let size = js_get(&frame, of);
                if js_get(&canvas, side) != size {
                    js_set(&canvas, side, &size);
                }
            }
            let _ = js_call(&paint, "drawImage", &[frame.clone(), 0.into(), 0.into()]);
            let _ = js_call(&frame, "close", &[]);
            on_picture();
        });
        let waits = Rc::new(Cell::new(true));
        let broke = waits.clone();
        let error = Closure::<dyn FnMut(JsValue)>::new(move |_: JsValue| broke.set(true));
        let init = js_obj(&[
            ("output", output.as_ref().clone()),
            ("error", error.as_ref().clone()),
        ]);
        Some(Self {
            decoder: js_construct("VideoDecoder", &[init]).ok()?,
            codec: RefCell::default(),
            waits,
            asked: Cell::new(0.0),
            count: Cell::new(0.0),
            _output: output,
            _error: error,
        })
    }

    /// Decodes a picture. Returns whether a complete one has to be asked for.
    fn show(&self, key: bool, picture: &[u8]) -> bool {
        if js_get(&self.decoder, "state") == "closed" {
            return false;
        }
        // A slow device skips to the next complete picture rather than falling behind.
        if js_get(&self.decoder, "decodeQueueSize")
            .as_f64()
            .unwrap_or(0.0)
            > 30.0
        {
            self.waits.set(true);
        }
        if !key && self.waits.get() {
            let now = perf_now();
            let ask = now - self.asked.get() > 1500.0;
            if ask {
                self.asked.set(now);
            }
            return ask;
        }
        if key && let Some(codec) = codec_of(picture) {
            let unset = js_get(&self.decoder, "state") != "configured";
            if unset || *self.codec.borrow() != codec {
                let config = js_obj(&[
                    ("codec", codec.as_str().into()),
                    ("optimizeForLatency", true.into()),
                ]);
                if js_call(&self.decoder, "configure", &[config]).is_err() {
                    return false;
                }
                self.codec.replace(codec);
            }
        }
        self.count.set(self.count.get() + 1.0);
        let chunk = js_obj(&[
            ("type", if key { "key" } else { "delta" }.into()),
            ("timestamp", (self.count.get() * 33_333.0).into()),
            ("data", js_sys::Uint8Array::from(picture).into()),
        ]);
        let done = js_construct("EncodedVideoChunk", &[chunk])
            .and_then(|chunk| js_call(&self.decoder, "decode", &[chunk]));
        self.waits.set(done.is_err());
        false
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        if js_get(&self.decoder, "state") != "closed" {
            let _ = js_call(&self.decoder, "close", &[]);
        }
    }
}

/// Show the camera or the screen of someone in the call, when they share one.
#[component]
pub(super) fn WatchButtons(
    hub: VoiceHub,
    #[prop(into)] account: String,
    member: ChatVoiceMember,
) -> impl IntoView {
    if !has_global("VideoDecoder") {
        return ().into_any();
    }
    let account = StoredValue::new(account);
    let button = |screen: bool, icon: &'static str, what: &str| {
        let of = ChatWatched {
            user: member.id.clone(),
            screen,
        };
        let label = format!("Watch {}\u{2019}s {what}", member.name);
        let shown = {
            let of = of.clone();
            move || hub.watching(&account.get_value()).contains(&of)
        };
        let on = Memo::new(move |_| shown());
        view! {
            <button
                type="button"
                class="chat-voice-watch"
                aria-label=label.clone()
                title=label
                aria-pressed=move || on.get().to_string()
                on:click=move |_| hub.watch(account.get_value(), of.clone(), !on.get_untracked())
            >
                <Icon name=icon/>
            </button>
        }
    };
    view! {
        {member.video.then(|| button(false, "video", "camera"))}
        {member.streaming.then(|| button(true, "screen", "screen"))}
    }
    .into_any()
}

/// The cameras and screens that are watched in this tab.
#[component]
pub(super) fn WatchedVideos(
    hub: VoiceHub,
    #[prop(into)] account: Signal<String>,
    #[prop(into)] members: Signal<Vec<ChatVoiceMember>>,
    /// Whether the call is shown here, and carried by this tab.
    #[prop(into)]
    here: Signal<bool>,
) -> impl IntoView {
    let list = Memo::new(move |_| {
        if here.get() {
            hub.watching(&account.get())
        } else {
            Vec::new()
        }
    });
    move || {
        list.with(|l| !l.is_empty()).then(|| {
            view! {
                <div class="chat-voice-videos">
                    <For each=move || list.get() key=ChatWatched::clone let:of>
                        <Video hub=hub account=account members=members of=of/>
                    </For>
                </div>
            }
        })
    }
}

#[component]
fn Video(
    hub: VoiceHub,
    account: Signal<String>,
    members: Signal<Vec<ChatVoiceMember>>,
    of: ChatWatched,
) -> impl IntoView {
    let canvas = NodeRef::<Canvas>::new();
    let figure = NodeRef::<Figure>::new();
    let seen = RwSignal::new(false);
    let late = RwSignal::new(false);
    let of = StoredValue::new(of);
    let name = Memo::new(move |_| {
        let ChatWatched { user, screen } = of.get_value();
        let who = members.with(|m| m.iter().find(|m| m.id == user).map(|m| m.name.clone()));
        format!(
            "{}\u{2019}s {}",
            who.unwrap_or_else(|| "Someone".into()),
            if screen { "screen" } else { "camera" }
        )
    });
    let hint = set_timeout_with_handle(
        move || {
            late.try_set(true);
        },
        Duration::from_secs(12),
    );
    Effect::new(move |_| {
        let Some(canvas) = canvas.get() else { return };
        let id = account.get_untracked();
        let shown = Cell::new(false);
        let player = Player::new(canvas.into(), move || {
            if !shown.replace(true) {
                seen.try_set(true);
            }
        });
        let Some(player) = player else {
            late.set(true);
            return;
        };
        let again = id.clone();
        let sink: Sink = Rc::new(move |key, picture| {
            if player.show(key, picture) {
                hub.watch(again.clone(), of.get_value(), true);
            }
        });
        let sink = SendWrapper::new(sink);
        hub.show_on(id, of.get_value(), (*sink).clone());
        on_cleanup(move || hub.show_off(&sink));
    });
    on_cleanup(move || {
        if let Ok(hint) = hint {
            hint.clear();
        }
    });
    let full = move |_| {
        if let Some(figure) = figure.get_untracked() {
            let figure: JsValue = figure.into();
            spawn_local(async move {
                let _ = js_call(&figure, "requestFullscreen", &[]);
            });
        }
    };
    view! {
        <figure class="chat-voice-video" node_ref=figure aria-label=name>
            <canvas node_ref=canvas width="16" height="9" on:dblclick=full></canvas>
            {move || (!seen.get()).then(|| view! {
                <p role="status">{if late.get() {
                    "No picture yet. They may share in a way that Dar can\u{2019}t show."
                } else {
                    "Waiting for the picture\u{2026}"
                }}</p>
            })}
            <figcaption>
                <span>{name}</span>
                <button type="button" class="chat-voice-watch" aria-label="Full screen" title="Full screen" on:click=full><Icon name="expand"/></button>
                <button
                    type="button"
                    class="chat-voice-watch"
                    aria-label="Stop watching"
                    title="Stop watching"
                    on:click=move |_| hub.watch(account.get_untracked(), of.get_value(), false)
                >
                    <Icon name="close"/>
                </button>
            </figcaption>
        </figure>
    }
}

#[cfg(test)]
mod tests {
    use super::codec_of;

    #[test]
    fn the_codec_is_read_from_the_settings() {
        let picture = [
            0, 0, 0, 1, 0x09, 0xf0, 0, 0, 0, 1, 0x67, 0x42, 0xe0, 0x1f, 0x8c, 0, 0, 0, 1, 0x65,
        ];
        assert_eq!(codec_of(&picture).as_deref(), Some("avc1.42e01f"));
        assert_eq!(codec_of(&picture[..12]), None);
        assert_eq!(codec_of(&[0, 0, 0, 1, 0x65, 1, 2, 3]), None);
    }
}
