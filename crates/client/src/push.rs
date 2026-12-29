//! Notifications while no page of Dar is open. The browser gives an address at its maker's
//! service; Dar sends encrypted messages there.

use leptos::prelude::*;
use serde::Deserialize;
use serde_json::{Value, json};
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;

use super::store::Pcs;

const WORKER: &str = "/push-worker.js";

#[derive(Deserialize)]
struct Key {
    key: String,
}

fn container() -> Option<web_sys::ServiceWorkerContainer> {
    let navigator = window().navigator();
    // Missing without a secure connection.
    let value = js_sys::Reflect::get(&navigator, &JsValue::from_str("serviceWorker")).ok()?;
    value.dyn_into().ok()
}

/// Makes this browser hear about agents, also with no page open. Nothing happens where the
/// browser has no such service, or the user has not allowed notifications.
pub async fn subscribe(pcs: Pcs) -> Option<()> {
    let registering = container()?.register(WORKER);
    let worker = JsFuture::from(registering).await.ok()?;
    let worker: web_sys::ServiceWorkerRegistration = worker.dyn_into().ok()?;
    let ready = JsFuture::from(container()?.ready().ok()?).await.ok();
    ready?;
    let manager = worker.push_manager().ok()?;
    let key = pcs.push::<Key>("GET", None).await.ok()?.key;
    let options = web_sys::PushSubscriptionOptionsInit::new();
    options.set_user_visible_only(true);
    options.set_application_server_key(&JsValue::from_str(&key));
    let mut subscription = JsFuture::from(manager.subscribe_with_options(&options).ok()?).await;
    if subscription.is_err() {
        // Made with another key, before Dar's data was restored or moved.
        if let Ok(old) = JsFuture::from(manager.get_subscription().ok()?).await
            && let Ok(old) = old.dyn_into::<web_sys::PushSubscription>()
        {
            let _ = JsFuture::from(old.unsubscribe().ok()?).await;
            subscription = JsFuture::from(manager.subscribe_with_options(&options).ok()?).await;
        }
    }
    let text = js_sys::JSON::stringify(&subscription.ok()?).ok()?;
    let value: Value = serde_json::from_str(&text.as_string()?).ok()?;
    let body = json!({ "endpoint": value["endpoint"], "keys": value["keys"] });
    pcs.push::<Value>("POST", Some(body)).await.ok()?;
    Some(())
}

pub async fn unsubscribe(pcs: Pcs) -> Option<()> {
    let worker = JsFuture::from(container()?.get_registration_with_document_url(WORKER))
        .await
        .ok()?;
    let worker: web_sys::ServiceWorkerRegistration = worker.dyn_into().ok()?;
    let found = JsFuture::from(worker.push_manager().ok()?.get_subscription().ok()?).await;
    let subscription: web_sys::PushSubscription = found.ok()?.dyn_into().ok()?;
    let body = json!({ "endpoint": subscription.endpoint() });
    let _ = pcs.push::<Value>("DELETE", Some(body)).await;
    let _ = JsFuture::from(subscription.unsubscribe().ok()?).await;
    Some(())
}

/// Calls back with the address of a notification that was clicked while this page was open.
pub fn on_open(callback: impl Fn(String) + 'static) {
    let Some(container) = container() else { return };
    let listener = wasm_bindgen::prelude::Closure::<dyn FnMut(web_sys::MessageEvent)>::new(
        move |event: web_sys::MessageEvent| {
            let get = |name: &str| {
                let value = js_sys::Reflect::get(&event.data(), &JsValue::from_str(name)).ok();
                value.and_then(|v| v.as_string())
            };
            if get("type").as_deref() == Some("dar-open")
                && let Some(url) = get("url")
            {
                callback(url);
            }
        },
    );
    let _ =
        container.add_event_listener_with_callback("message", listener.as_ref().unchecked_ref());
    let kept = send_wrapper::SendWrapper::new((container, listener));
    on_cleanup(move || {
        let (container, listener) = kept.take();
        let _ = container
            .remove_event_listener_with_callback("message", listener.as_ref().unchecked_ref());
    });
}
