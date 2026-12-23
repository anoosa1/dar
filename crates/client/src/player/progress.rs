//! Reports where a playback is. The server keeps the most recent one per person and file.

use std::cell::Cell;

use serde_json::json;
use wasm_bindgen::JsValue;

use crate::ui::window;

thread_local! {
    /// The server's clock minus this device's, learned from its answers.
    static CLOCK: Cell<f64> = const { Cell::new(0.0) };
}

/// Now, by the server's clock.
pub fn now() -> f64 {
    js_sys::Date::now() + CLOCK.get()
}

/// Saves a place. `started` is when this playback began ([`now`]), so that it counts as one play.
/// The request outlives the page, for reports made while it closes.
pub fn save(app: &str, id: &str, position: f64, duration: f64, started: f64, csrf: &str) {
    if !position.is_finite() || !duration.is_finite() {
        return;
    }
    let init = web_sys::RequestInit::new();
    init.set_method("PUT");
    let headers = web_sys::Headers::new().expect("headers");
    let _ = headers.set("content-type", "application/json");
    let _ = headers.set("x-csrf-token", csrf);
    init.set_headers(&headers);
    let _ = js_sys::Reflect::set(&init, &"keepalive".into(), &JsValue::TRUE);
    let body = json!({ "position": position.max(0.0), "duration": duration.max(0.0), "startedAt": started, "device": device() });
    init.set_body(&JsValue::from_str(&body.to_string()));
    let request =
        window().fetch_with_str_and_init(&format!("/api/v1/{app}/items/{id}/state"), &init);
    leptos::task::spawn_local(async move {
        // Offline or closing: the next report has the newer place anyway.
        let Ok(answer) = wasm_bindgen_futures::JsFuture::from(request).await else {
            return;
        };
        let answer: web_sys::Response = answer.into();
        let Ok(text) = answer.text() else { return };
        let Ok(text) = wasm_bindgen_futures::JsFuture::from(text).await else {
            return;
        };
        let value: serde_json::Value =
            serde_json::from_str(&text.as_string().unwrap_or_default()).unwrap_or_default();
        if value["saved"] == true
            && let Some(at) = value["state"]["playedAt"].as_f64()
        {
            CLOCK.set(at - js_sys::Date::now());
        }
    });
}

fn device() -> String {
    let agent = window().navigator().user_agent().unwrap_or_default();
    let one = |list: &[(&str, &'static str)]| {
        list.iter()
            .find(|(mark, _)| agent.contains(mark))
            .map_or("", |(_, name)| *name)
    };
    let system = one(&[
        ("iPhone", "iPhone"),
        ("iPad", "iPad"),
        ("Android", "Android"),
        ("Mac OS", "Mac"),
        ("Windows", "Windows"),
        ("Linux", "Linux"),
    ]);
    let browser = one(&[
        ("Firefox", "Firefox"),
        ("Edg/", "Edge"),
        ("Chrome", "Chrome"),
        ("Safari", "Safari"),
    ]);
    format!("{browser} on {system}")
        .trim_start_matches(" on ")
        .trim_end_matches(" on ")
        .to_owned()
}
