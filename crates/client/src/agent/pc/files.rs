//! Files of the thread's PC in the conversation: pictures and videos that the agent shows, links
//! to files, and pages it made.

use std::collections::{HashMap, HashSet};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use dar_agent_protocol::{Body, Entry};
use leptos::html;
use leptos::prelude::*;
use leptos::task::spawn_local;
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;

use super::entries::Conversation;
use super::preview::is_dark;
use crate::agent::surfaces::WorkspaceFileContent;
use crate::icons::Icon;
use crate::markdown::{NoteLinks, PathLinks};

const LOWEST: f64 = 80.0;
const HIGHEST: f64 = 20_000.0;

/// An address for a file that the browser may show, until it is revoked.
pub fn object_url(file: &WorkspaceFileContent) -> Option<String> {
    let bytes = match file.binary {
        true => STANDARD
            .decode(file.content.split_once(";base64,")?.1)
            .ok()?,
        false => file.content.clone().into_bytes(),
    };
    let parts = js_sys::Array::of1(&js_sys::Uint8Array::from(bytes.as_slice()));
    let kind = web_sys::BlobPropertyBag::new();
    kind.set_type(&file.media_type);
    let blob = web_sys::Blob::new_with_u8_array_sequence_and_options(&parts, &kind).ok()?;
    web_sys::Url::create_object_url_with_blob(&blob).ok()
}

/// A picture or a video, shown as long as this view exists.
#[component]
pub fn FileMedia(file: WorkspaceFileContent) -> impl IntoView {
    let Some(url) = object_url(&file) else {
        return ().into_any();
    };
    let revoke = url.clone();
    on_cleanup(move || {
        let _ = web_sys::Url::revoke_object_url(&revoke);
    });
    media(url, file.media_type.starts_with("video/"), file.path)
}

fn media(url: String, video: bool, name: String) -> AnyView {
    if video {
        view! { <video controls preload="metadata" src=url aria-label=name></video> }.into_any()
    } else {
        view! { <img src=url alt=name/> }.into_any()
    }
}

#[derive(Clone)]
enum Shown {
    Ready { url: String, video: bool },
    Failed(String),
}

/// The files that one message shows. They are fetched once, although the message is drawn again
/// with every word that arrives.
#[derive(Clone, Copy)]
struct Gallery {
    thread: Conversation,
    asked: StoredValue<HashSet<String>>,
    shown: RwSignal<HashMap<String, Shown>>,
}

impl Gallery {
    fn view(self, path: String, alt: String) -> AnyView {
        let new = self
            .asked
            .try_update_value(|asked| asked.insert(path.clone()));
        if new == Some(true) {
            self.fetch(path.clone());
        }
        let name = if alt.is_empty() { path.clone() } else { alt };
        let shown = Memo::new({
            let path = path.clone();
            move |_| {
                self.shown.with(|shown| match shown.get(&path) {
                    Some(Shown::Ready { url, video }) => Some(Ok((url.clone(), *video))),
                    Some(Shown::Failed(why)) => Some(Err(why.clone())),
                    None => None,
                })
            }
        });
        let view = move || {
            match shown.get() {
            Some(Ok((url, video))) => media(url, video, name.clone()),
            Some(Err(why)) => {
                view! { <span class="pc-file-chip" title=path.clone()><Icon name="image"/><span>{format!("{name}: {why}")}</span></span> }
                    .into_any()
            }
            None => view! { <span class="muted">"Loading "{name.clone()}"\u{2026}"</span> }.into_any(),
        }
        };
        view! { <span class="pc-media">{view}</span> }.into_any()
    }

    fn fetch(self, path: String) {
        spawn_local(async move {
            let answer = self.thread.pcs.file(&path).await;
            let shown = match answer {
                Err(e) => Shown::Failed(e.message),
                Ok(file) if file.truncated => Shown::Failed("too large to show here".into()),
                Ok(file) => {
                    let video = file.media_type.starts_with("video/");
                    let known = video || file.media_type.starts_with("image/");
                    match known.then(|| object_url(&file)).flatten() {
                        Some(url) => Shown::Ready { url, video },
                        None => Shown::Failed("neither a picture nor a video".into()),
                    }
                }
            };
            let kept = self.shown.try_update(|all| all.insert(path, shown.clone()));
            if let (None, Shown::Ready { url, .. }) = (kept, shown) {
                let _ = web_sys::Url::revoke_object_url(&url);
            }
        });
    }
}

/// What paths in the agent's text do: files open beside the conversation, pictures are shown.
pub fn paths() -> NoteLinks {
    let thread = expect_context::<Conversation>();
    let gallery = Gallery {
        thread,
        asked: StoredValue::new(HashSet::new()),
        shown: RwSignal::new(HashMap::new()),
    };
    on_cleanup(move || {
        gallery.shown.try_with_untracked(|all| {
            for shown in all.values() {
                if let Shown::Ready { url, .. } = shown {
                    let _ = web_sys::Url::revoke_object_url(url);
                }
            }
        });
    });
    NoteLinks {
        paths: Some(PathLinks {
            open: thread.file,
            show: Callback::new(move |(path, alt)| gallery.view(path, alt)),
        }),
        ..NoteLinks::default()
    }
}

/// Whether Dar is dark, also after it changes.
fn follow_theme() -> RwSignal<bool> {
    let dark = RwSignal::new(is_dark());
    let changed = Closure::<dyn FnMut()>::new(move || {
        dark.try_set(is_dark());
    });
    let observer =
        web_sys::MutationObserver::new(changed.as_ref().unchecked_ref()).expect("observer");
    let what = web_sys::MutationObserverInit::new();
    what.set_attributes(true);
    if let Some(root) = window().document().and_then(|d| d.document_element()) {
        let _ = observer.observe_with_options(&root, &what);
    }
    let kept = send_wrapper::SendWrapper::new((observer, changed));
    on_cleanup(move || kept.take().0.disconnect());
    dark
}

/// A page the agent made. It runs in a frame that knows nothing of Dar, and only says how high
/// it is.
#[component]
pub fn Page(entry: RwSignal<Entry>) -> impl IntoView {
    let thread = expect_context::<Conversation>();
    let (id, title, height) = entry.with_untracked(|e| match &e.body {
        Body::Page { title, height, .. } => (e.id.clone(), title.clone(), f64::from(*height)),
        _ => (e.id.clone(), String::new(), LOWEST),
    });
    let height = RwSignal::new(height.clamp(LOWEST, HIGHEST));
    let frame = NodeRef::<html::Iframe>::new();
    let listener = window_event_listener(leptos::ev::message, move |event| {
        let Some(frame) = frame.try_get_untracked().flatten() else {
            return;
        };
        let own = frame.content_window().map(wasm_bindgen::JsValue::from);
        if own.is_none() || event.source().map(|s| s.unchecked_into()) != own {
            return;
        }
        let field = |name: &str| js_sys::Reflect::get(&event.data(), &name.into()).ok();
        if field("dar").and_then(|v| v.as_string()).as_deref() != Some("height") {
            return;
        }
        if let Some(said) = field("height").and_then(|v| v.as_f64()) {
            height.try_set(said.clamp(LOWEST, HIGHEST));
        }
    });
    on_cleanup(move || listener.remove());
    // The part after "#" tells the page its theme. When only that changes it is not loaded again.
    let route = thread.pcs.shown(&id);
    let dark = follow_theme();
    let address = Memo::new(move |_| {
        let theme = if dark.get() { "dark" } else { "light" };
        format!("{route}#{theme}")
    });
    view! {
        <figure class="pc-page" data-entry=id>
            <figcaption>
                <span>{title.clone()}</span>
                <a class="icon-button" href=address target="_blank" rel="noopener noreferrer"
                    aria-label="Open the page in a new tab" title="Open in a new tab"><Icon name="external"/></a>
            </figcaption>
            <iframe node_ref=frame src=address title=title sandbox="allow-scripts"
                height=move || height.get().ceil().to_string()></iframe>
        </figure>
    }
}
