//! One WebSocket to Dar, read as a stream.

use futures::channel::mpsc;
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::Closure;

pub enum Signal {
    Open,
    Text(String),
    Closed,
}

type Callbacks = (
    Closure<dyn FnMut()>,
    Closure<dyn FnMut(web_sys::MessageEvent)>,
    Closure<dyn FnMut()>,
);

/// Closes with its end.
pub struct Connection {
    pub socket: web_sys::WebSocket,
    pub signals: mpsc::UnboundedReceiver<Signal>,
    _callbacks: Callbacks,
}

impl Connection {
    /// Connects to a route of this Dar.
    pub fn open(route: &str) -> Option<Self> {
        let origin = web_sys::window()?.location().origin().ok()?;
        let address = format!("{}{route}", origin.replacen("http", "ws", 1));
        let socket = web_sys::WebSocket::new(&address).ok()?;
        let (send, signals) = mpsc::unbounded();
        let (opened, said, closed) = (send.clone(), send.clone(), send);
        let callbacks: Callbacks = (
            Closure::new(move || {
                let _ = opened.unbounded_send(Signal::Open);
            }),
            Closure::new(move |event: web_sys::MessageEvent| {
                if let Some(text) = event.data().as_string() {
                    let _ = said.unbounded_send(Signal::Text(text));
                }
            }),
            Closure::new(move || {
                let _ = closed.unbounded_send(Signal::Closed);
            }),
        );
        socket.set_onopen(Some(callbacks.0.as_ref().unchecked_ref()));
        socket.set_onmessage(Some(callbacks.1.as_ref().unchecked_ref()));
        socket.set_onclose(Some(callbacks.2.as_ref().unchecked_ref()));
        Some(Self {
            socket,
            signals,
            _callbacks: callbacks,
        })
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.socket.set_onopen(None);
        self.socket.set_onmessage(None);
        self.socket.set_onclose(None);
        let _ = self.socket.close();
    }
}

/// Sends unless the connection is down.
pub fn say(socket: &web_sys::WebSocket, value: &impl serde::Serialize) {
    if socket.ready_state() == web_sys::WebSocket::OPEN
        && let Ok(text) = serde_json::to_string(value)
    {
        let _ = socket.send_with_str(&text);
    }
}
