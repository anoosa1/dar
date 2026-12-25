//! A web page that runs on the PC: pictures of it, and what the user does on them. The thread's
//! agent uses the same page.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use dar_agent_protocol::{
    ALT, Button, CTRL, Element, LocalServer, META, PreviewAct, PreviewEvent, PreviewState, Runner,
    SHIFT, Screen,
};
use leptos::html;
use leptos::prelude::*;
use leptos::task::spawn_local;
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;
use wasm_bindgen_futures::JsFuture;

use super::store::Pcs;
use crate::agent::surfaces::ContextChip;
use crate::icons::Icon;
use crate::random_uuid;
use crate::ui::{ActionMenu, MenuAction, window};

/// Movements are sent this often, in milliseconds.
const PACE: i32 = 30;
/// Stays in the hidden field, so that a phone's keyboard can delete something.
const KEPT: &str = "\u{b7}";

#[derive(Clone, Copy, PartialEq)]
enum Size {
    /// As large as the panel.
    Fit,
    Fixed(&'static str, u32, u32, bool),
    /// What it was, or what the agent chose.
    Own,
}

const SIZES: [Size; 4] = [
    Size::Fit,
    Size::Fixed("Phone", 390, 844, true),
    Size::Fixed("Tablet", 820, 1180, true),
    Size::Fixed("Desktop", 1440, 900, false),
];

impl Size {
    fn label(self) -> String {
        match self {
            Self::Fit => "Fit the panel".into(),
            Self::Fixed(name, width, height, _) => format!("{name}, {width} \u{d7} {height}"),
            Self::Own => String::new(),
        }
    }
}

pub(super) fn media(query: &str) -> bool {
    let list = window().match_media(query).ok().flatten();
    list.is_some_and(|m| m.matches())
}

pub(super) fn is_dark() -> bool {
    let root = window().document().and_then(|d| d.document_element());
    root.and_then(|r| r.get_attribute("data-theme")).as_deref() == Some("mocha")
}

/// Acts in order, with movements put together until it is time for the next.
#[derive(Clone, Copy)]
struct Sender {
    pcs: Pcs,
    held: StoredValue<Option<PreviewAct>>,
    timer: StoredValue<bool>,
}

impl Sender {
    fn now(self, act: PreviewAct) {
        self.flush();
        self.pcs.act(act);
    }

    fn flush(self) {
        if let Some(act) = self.held.try_update_value(Option::take).flatten() {
            self.pcs.act(act);
        }
    }

    fn soon(self, mut act: PreviewAct) {
        self.held.try_update_value(|held| {
            match (held.take(), &mut act) {
                (
                    Some(PreviewAct::Wheel { dx: x, dy: y, .. }),
                    PreviewAct::Wheel { dx, dy, .. },
                ) => {
                    *dx += x;
                    *dy += y;
                }
                (Some(PreviewAct::Move { .. }), PreviewAct::Move { .. }) | (None, _) => {}
                (Some(other), _) => self.pcs.act(other),
            }
            *held = Some(act);
        });
        if self.timer.try_get_value() == Some(false) {
            self.timer.set_value(true);
            spawn_local(async move {
                crate::sleep(PACE as u32).await;
                self.timer.try_set_value(false);
                self.flush();
            });
        }
    }
}

/// Puts a picture on the canvas once the browser has read it.
async fn draw(canvas: web_sys::HtmlCanvasElement, data: String) -> Option<()> {
    let bytes = STANDARD.decode(data).ok()?;
    let parts = js_sys::Array::of1(&js_sys::Uint8Array::from(bytes.as_slice()));
    let kind = web_sys::BlobPropertyBag::new();
    kind.set_type("image/jpeg");
    let blob = web_sys::Blob::new_with_u8_array_sequence_and_options(&parts, &kind).ok()?;
    let url = web_sys::Url::create_object_url_with_blob(&blob).ok()?;
    let image = web_sys::HtmlImageElement::new().ok()?;
    image.set_src(&url);
    let read = JsFuture::from(image.decode()).await;
    let _ = web_sys::Url::revoke_object_url(&url);
    read.ok()?;
    let (width, height) = (image.natural_width(), image.natural_height());
    if (canvas.width(), canvas.height()) != (width, height) {
        canvas.set_width(width);
        canvas.set_height(height);
    }
    let context = canvas.get_context("2d").ok().flatten()?;
    let context: web_sys::CanvasRenderingContext2d = context.dyn_into().ok()?;
    context
        .draw_image_with_html_image_element(&image, 0.0, 0.0)
        .ok()
}

fn modifiers(e: &web_sys::MouseEvent) -> u8 {
    held(e.alt_key(), e.ctrl_key(), e.meta_key(), e.shift_key())
}

fn held(alt: bool, ctrl: bool, meta: bool, shift: bool) -> u8 {
    u8::from(alt) * ALT + u8::from(ctrl) * CTRL + u8::from(meta) * META + u8::from(shift) * SHIFT
}

/// What the agent reads about an element the user pointed at.
fn chip(id: String, element: Element, url: &str) -> ContextChip {
    let Element {
        selector,
        label,
        html,
        ..
    } = element;
    ContextChip {
        id,
        content: format!(
            "This element of {url} in the preview: {label}\nSelector: `{selector}`\n```html\n{html}\n```"
        ),
        label,
        kind: "preview",
    }
}

#[component]
pub fn PcPreview(
    pcs: Pcs,
    #[prop(into)] runner: Signal<Option<Runner>>,
    #[prop(into)] visible: Signal<bool>,
    /// Adds an element to the next message.
    on_attach: Callback<ContextChip>,
) -> impl IntoView {
    let state: RwSignal<Option<PreviewState>> = RwSignal::new(None);
    let error = RwSignal::new(String::new());
    let joined = RwSignal::new(false);
    let busy = RwSignal::new(false);
    let typed: RwSignal<Option<String>> = RwSignal::new(None);
    let servers: RwSignal<Option<Vec<LocalServer>>> = RwSignal::new(None);
    let size = RwSignal::new(Size::Fit);
    let dark = RwSignal::new(is_dark());
    let picking = RwSignal::new(false);
    // The next element that is found is the chosen one.
    let taking = StoredValue::new(false);
    let found: RwSignal<Option<Element>> = RwSignal::new(None);
    let asked: StoredValue<Option<Screen>> = StoredValue::new(None);
    let space = RwSignal::new((0u32, 0u32));
    let stage = NodeRef::<html::Div>::new();
    let canvas = NodeRef::<html::Canvas>::new();
    let keys = NodeRef::<html::Textarea>::new();
    let address = NodeRef::<html::Input>::new();
    let sender = Sender {
        pcs,
        held: StoredValue::new(None),
        timer: StoredValue::new(false),
    };

    let online = Memo::new(move |_| runner.with(|r| r.as_ref().is_some_and(|r| r.online)));
    let able = Memo::new(move |_| runner.with(|r| r.as_ref().is_some_and(|r| r.info.preview)));
    let wanted = Memo::new(move |_| {
        let ready = visible.get() && pcs.live.get() && online.get() && able.get();
        pcs.thread.get().filter(|_| ready)
    });

    let screen = move || {
        let sharp = window().device_pixel_ratio() > 1.0;
        let (width, height, mobile) = match size.get_untracked() {
            Size::Fit => {
                let (width, height) = space.get_untracked();
                if width < 50 || height < 50 {
                    return None;
                }
                (width, height, media("(pointer: coarse)"))
            }
            Size::Fixed(_, width, height, mobile) => (width, height, mobile),
            Size::Own => {
                let own = state.with_untracked(|s| s.as_ref().map(|s| s.screen))?;
                (own.width, own.height, own.mobile)
            }
        };
        let screen = Screen {
            width,
            height,
            scale: if sharp { 2.0 } else { 1.0 },
            mobile,
            dark: dark.get_untracked(),
        };
        Some(screen.valid())
    };
    let show = move || {
        let screen = screen();
        asked.set_value(screen);
        sender.now(PreviewAct::Show { screen });
    };

    pcs.on_preview(Callback::new(move |event| match event {
        PreviewEvent::State { state: new } => {
            error.set(String::new());
            let before = state.with_untracked(|s| s.as_ref().map(|s| s.screen));
            // Someone else, most often the agent, chose another size.
            if asked.get_value() != Some(new.screen) && before.is_some_and(|b| b != new.screen) {
                asked.set_value(Some(new.screen));
                dark.set(new.screen.dark);
                size.set(Size::Own);
            }
            state.set(Some(new));
        }
        PreviewEvent::Picture { data } => {
            // The canvas is there as soon as the state is.
            let canvas = canvas.get_untracked();
            spawn_local(async move {
                if let Some(canvas) = canvas {
                    draw(canvas, data).await;
                }
                pcs.act(PreviewAct::Seen);
            });
        }
        PreviewEvent::Copied { text } => {
            let _ = window().navigator().clipboard().write_text(&text);
        }
        PreviewEvent::Picked { element } => {
            if !picking.get_untracked() {
                return;
            }
            if taking.get_value() {
                taking.set_value(false);
                picking.set(false);
                found.set(None);
                if let Some(element) = element {
                    let url = state.with_untracked(|s| s.as_ref().map(|s| s.url.clone()));
                    on_attach.run(chip(random_uuid(), element, &url.unwrap_or_default()));
                }
            } else {
                found.set(element);
            }
        }
        PreviewEvent::Closed => state.set(None),
    }));

    // Joins the preview of the open thread, and leaves it when it is out of sight.
    Effect::new(move |before: Option<Option<String>>| {
        let now = wanted.get();
        if before.as_ref() == Some(&now) {
            return now;
        }
        if before.flatten().is_some() && pcs.live.get_untracked() {
            pcs.act(PreviewAct::Hide);
        }
        joined.set(false);
        picking.set(false);
        found.set(None);
        error.set(String::new());
        state.set(None);
        servers.set(None);
        if let Some(thread) = now.clone() {
            spawn_local(async move {
                let answer = pcs.open_preview(None).await;
                if wanted.try_get_untracked().flatten() != Some(thread) {
                    return;
                }
                match answer {
                    Ok(open) => {
                        // A size the agent works with stays.
                        let own = open.as_ref().is_some_and(|s| {
                            (s.screen.width, s.screen.height) != (1280, 800) || s.screen.mobile
                        });
                        size.set(if own { Size::Own } else { Size::Fit });
                        state.set(open);
                        joined.set(true);
                        show();
                    }
                    Err(e) if e.code == "cancelled" => {}
                    Err(e) => error.set(e.message),
                }
            });
        }
        now
    });
    on_cleanup(move || {
        if wanted.try_get_untracked().flatten().is_some() {
            pcs.act(PreviewAct::Hide);
        }
    });

    // Servers in the thread's folder, while there is no page.
    let empty = Memo::new(move |_| state.with(Option::is_none));
    let looking = StoredValue::new(0u32);
    Effect::new(move |_| {
        let look = joined.get() && empty.get();
        looking.update_value(|n| *n += 1);
        let this = looking.get_value();
        if look {
            spawn_local(async move {
                while looking.try_get_value() == Some(this) {
                    if let Ok(list) = pcs.preview_servers().await {
                        servers.try_set(Some(list));
                    }
                    crate::sleep(4000).await;
                }
            });
        }
    });

    // The size of the panel.
    Effect::new(move |_| {
        let Some(stage) = stage.get() else { return };
        let element = stage.clone();
        let callback = Closure::<dyn FnMut()>::new(move || {
            let side = |n: i32| u32::try_from(n).unwrap_or_default();
            space.try_set((side(element.client_width()), side(element.client_height())));
        });
        let observer =
            web_sys::ResizeObserver::new(callback.as_ref().unchecked_ref()).expect("observer");
        observer.observe(&stage);
        let kept = send_wrapper::SendWrapper::new((observer, callback));
        on_cleanup(move || kept.take().0.disconnect());
    });
    let resized = StoredValue::new(0u32);
    Effect::new(move |_| {
        space.track();
        size.track();
        dark.track();
        resized.update_value(|n| *n += 1);
        let this = resized.get_value();
        spawn_local(async move {
            crate::sleep(150).await;
            if resized.try_get_value() == Some(this)
                && joined.get_untracked()
                && screen().is_some_and(|s| asked.get_value() != Some(s))
            {
                show();
            }
        });
    });

    let go = move |url: String| {
        if url.trim().is_empty() || busy.get_untracked() {
            return;
        }
        typed.set(None);
        error.set(String::new());
        busy.set(true);
        let thread = pcs.thread.get_untracked();
        spawn_local(async move {
            let answer = pcs.open_preview(Some(url.trim())).await;
            busy.try_set(false);
            if pcs.thread.try_get_untracked() != Some(thread) {
                return;
            }
            match answer {
                Ok(open) => {
                    state.try_set(open);
                }
                Err(e) if e.code == "cancelled" => {}
                Err(e) => {
                    error.try_set(e.message);
                }
            }
        });
    };

    // From the picture to the page.
    let spot = move |x: f64, y: f64| {
        let canvas = canvas.get_untracked()?;
        let screen = state.with_untracked(|s| s.as_ref().map(|s| s.screen))?;
        let shown = canvas.get_bounding_client_rect();
        let part = |at: f64, from: f64, long: f64, full: u32| {
            ((at - from) / long.max(1.0)).clamp(0.0, 1.0) * f64::from(full)
        };
        Some((
            part(x, shown.left(), shown.width(), screen.width),
            part(y, shown.top(), shown.height(), screen.height),
        ))
    };
    let click: StoredValue<(f64, f64, f64, u8)> = StoredValue::new((0.0, 0.0, 0.0, 0));
    let count = move |x: f64, y: f64| {
        let now = js_sys::Date::now();
        let (at, lx, ly, n) = click.get_value();
        let again = now - at < 400.0 && (x - lx).abs() < 6.0 && (y - ly).abs() < 6.0 && n < 3;
        let n = if again { n + 1 } else { 1 };
        click.set_value((now, x, y, n));
        n
    };
    // A finger on the picture: where it was last, and whether it scrolls.
    let finger: StoredValue<Option<(f64, f64, bool)>> = StoredValue::new(None);
    let focus = move || {
        if let Some(keys) = keys.get_untracked() {
            let options = web_sys::FocusOptions::new();
            options.set_prevent_scroll(true);
            let _ = keys.focus_with_options(&options);
        }
    };
    let press = move |x, y, button, down, clicks, modifiers| {
        sender.now(PreviewAct::Press {
            x,
            y,
            button,
            down,
            clicks,
            modifiers,
        });
    };
    let on_down = move |e: web_sys::PointerEvent| {
        let Some((x, y)) = spot(e.client_x().into(), e.client_y().into()) else {
            return;
        };
        e.prevent_default();
        if picking.get_untracked() {
            taking.set_value(true);
            return sender.now(PreviewAct::Pick { x, y });
        }
        if let Some(target) = e.current_target()
            && let Ok(target) = target.dyn_into::<web_sys::Element>()
        {
            let _ = target.set_pointer_capture(e.pointer_id());
        }
        if e.pointer_type() == "touch" {
            finger.set_value(Some((e.client_x().into(), e.client_y().into(), false)));
            return;
        }
        focus();
        let button = match e.button() {
            1 => Button::Middle,
            2 => Button::Right,
            _ => Button::Left,
        };
        press(x, y, button, true, count(x, y), modifiers(&e));
    };
    let on_move = move |e: web_sys::PointerEvent| {
        let Some((x, y)) = spot(e.client_x().into(), e.client_y().into()) else {
            return;
        };
        if picking.get_untracked() {
            if !taking.get_value() {
                sender.soon(PreviewAct::Pick { x, y });
            }
            return;
        }
        if e.pointer_type() == "touch" {
            let Some((lx, ly, scrolls)) = finger.get_value() else {
                return;
            };
            let (cx, cy) = (f64::from(e.client_x()), f64::from(e.client_y()));
            if !scrolls && (cx - lx).hypot(cy - ly) < 8.0 {
                return;
            }
            let (Some((fx, fy)), Some((tx, ty))) = (spot(lx, ly), spot(cx, cy)) else {
                return;
            };
            finger.set_value(Some((cx, cy, true)));
            return sender.soon(PreviewAct::Wheel {
                x,
                y,
                dx: fx - tx,
                dy: fy - ty,
                modifiers: 0,
            });
        }
        sender.soon(PreviewAct::Move {
            x,
            y,
            held: e.buttons() & 1 != 0,
            modifiers: modifiers(&e),
        });
    };
    let on_up = move |e: web_sys::PointerEvent| {
        if picking.get_untracked() {
            return;
        }
        let Some((x, y)) = spot(e.client_x().into(), e.client_y().into()) else {
            return;
        };
        if e.pointer_type() == "touch" {
            if let Some((.., false)) = finger.get_value() {
                let clicks = count(x, y);
                sender.now(PreviewAct::Move {
                    x,
                    y,
                    held: false,
                    modifiers: 0,
                });
                press(x, y, Button::Left, true, clicks, 0);
                press(x, y, Button::Left, false, clicks, 0);
            }
            finger.set_value(None);
            return;
        }
        let button = match e.button() {
            1 => Button::Middle,
            2 => Button::Right,
            _ => Button::Left,
        };
        press(x, y, button, false, click.get_value().3, modifiers(&e));
    };
    let on_wheel = move |e: web_sys::WheelEvent| {
        let Some((x, y)) = spot(e.client_x().into(), e.client_y().into()) else {
            return;
        };
        e.prevent_default();
        // Lines and pages, in pixels.
        let unit = [1.0, 18.0, 600.0][(e.delta_mode() as usize).min(2)];
        sender.soon(PreviewAct::Wheel {
            x,
            y,
            dx: e.delta_x() * unit,
            dy: e.delta_y() * unit,
            modifiers: modifiers(&e),
        });
    };
    let key = move |e: &web_sys::KeyboardEvent, down: bool| {
        let name = e.key();
        let types = name.chars().count() == 1;
        let text = match name.as_str() {
            "Enter" => "\r".into(),
            _ if types => name.clone(),
            _ => String::new(),
        };
        sender.now(PreviewAct::Key {
            down,
            key: name,
            code: e.code(),
            key_code: e.key_code(),
            text,
            modifiers: held(e.alt_key(), e.ctrl_key(), e.meta_key(), e.shift_key()),
        });
    };
    // A phone's keyboard writes into the field instead of saying which key it was.
    let from_field = |e: &web_sys::KeyboardEvent| {
        e.is_composing() || e.key_code() == 229 || e.key() == "Unidentified"
    };
    let on_key_down = move |e: web_sys::KeyboardEvent| {
        e.stop_propagation();
        if from_field(&e) {
            return;
        }
        if e.key() == "F6" {
            e.prevent_default();
            if let Some(address) = address.get_untracked() {
                let _ = address.focus();
            }
            return;
        }
        let command = e.ctrl_key() || e.meta_key();
        match e.key().to_lowercase().as_str() {
            // The browser answers with what is to be pasted.
            "v" if command => return,
            "c" | "x" if command => sender.now(PreviewAct::Copy),
            _ => {}
        }
        e.prevent_default();
        key(&e, true);
    };
    let on_key_up = move |e: web_sys::KeyboardEvent| {
        e.stop_propagation();
        if !from_field(&e) {
            key(&e, false);
        }
    };
    let tap = move |name: &str, key_code: u32, text: &str| {
        for down in [true, false] {
            sender.now(PreviewAct::Key {
                down,
                key: name.into(),
                code: name.into(),
                key_code,
                text: text.into(),
                modifiers: 0,
            });
        }
    };
    let on_input = move |e: web_sys::Event| {
        let composing = e
            .dyn_ref::<web_sys::InputEvent>()
            .is_some_and(web_sys::InputEvent::is_composing);
        let Some(field) = keys.get_untracked().filter(|_| !composing) else {
            return;
        };
        let text = field.value();
        match text.strip_prefix(KEPT) {
            Some("") => {}
            None if text.is_empty() => tap("Backspace", 8, ""),
            rest => {
                let text = rest.unwrap_or(&text);
                for (i, line) in text.split('\n').enumerate() {
                    if i > 0 {
                        tap("Enter", 13, "\r");
                    }
                    if !line.is_empty() {
                        sender.now(PreviewAct::Text { text: line.into() });
                    }
                }
            }
        }
        field.set_value(KEPT);
    };
    let on_paste = move |e: web_sys::ClipboardEvent| {
        e.prevent_default();
        let text = e.clipboard_data().and_then(|d| d.get_data("text").ok());
        if let Some(text) = text.filter(|t| !t.is_empty()) {
            sender.now(PreviewAct::Text { text });
        }
    };

    let menu = Callback::new(move |()| {
        let mut list: Vec<MenuAction> = SIZES
            .into_iter()
            .map(|s| {
                MenuAction::plain(s.label())
                    .current(size.get_untracked() == s)
                    .run(move || size.set(s))
            })
            .collect();
        let is_dark = dark.get_untracked();
        let other = if is_dark {
            "Light colors"
        } else {
            "Dark colors"
        };
        let icon = if is_dark { "sun" } else { "moon" };
        list.push(MenuAction::new(other, icon).run(move || dark.set(!is_dark)));
        let url = state.with_untracked(|s| s.as_ref().map(|s| s.url.clone()));
        if let Some(url) = url.filter(|u| !u.is_empty()) {
            list.push(
                MenuAction::new("Open in this browser", "external").run(move || {
                    let _ = window().open_with_url_and_target_and_features(
                        &url,
                        "_blank",
                        "noopener,noreferrer",
                    );
                }),
            );
            list.push(MenuAction::new("Close the page", "close").run(move || {
                sender.now(PreviewAct::Close);
            }));
        }
        list
    });
    let no_page = move || empty.get();
    let loading =
        Memo::new(move |_| busy.get() || state.with(|s| s.as_ref().is_some_and(|s| s.loading)));
    let problem = Memo::new(move |_| {
        let own = error.get();
        if own.is_empty() {
            state.with(|s| s.as_ref().map(|s| s.error.clone()).unwrap_or_default())
        } else {
            own
        }
    });
    let page = NodeRef::<html::Div>::new();
    let shape =
        Memo::new(move |_| state.with(|s| s.as_ref().map(|s| (s.screen.width, s.screen.height))));
    Effect::new(move |_| {
        if let (Some(page), Some((width, height))) = (page.get(), shape.get()) {
            let style = web_sys::HtmlElement::style(&page);
            let ratio = f64::from(width) / f64::from(height);
            let _ = style.set_property("--preview-width", &format!("{width}px"));
            let _ = style.set_property("--preview-ratio", &format!("{ratio:.5}"));
        }
    });
    // Where the element is that would be chosen, in parts of the page.
    let mark = NodeRef::<html::Span>::new();
    Effect::new(move |_| {
        let (Some(mark), Some(e)) = (mark.get(), found.get()) else {
            return;
        };
        let Some(screen) = state.with_untracked(|s| s.as_ref().map(|s| s.screen)) else {
            return;
        };
        let style = web_sys::HtmlElement::style(&mark);
        let (w, h) = (f64::from(screen.width), f64::from(screen.height));
        for (name, part) in [
            ("left", e.x / w),
            ("top", e.y / h),
            ("width", e.width / w),
            ("height", e.height / h),
        ] {
            let _ = style.set_property(name, &format!("{:.3}%", part * 100.0));
        }
    });

    view! {
        <div class="pc-preview">
            <form class="pc-preview-bar" on:submit=move |e| {
                e.prevent_default();
                go(typed.get_untracked().unwrap_or_else(|| state.with_untracked(|s| s.as_ref().map(|s| s.url.clone()).unwrap_or_default())));
            }>
                <button type="button" class="icon-button" aria-label="Back" title="Back" disabled=move || !state.with(|s| s.as_ref().is_some_and(|s| s.back)) on:click=move |_| sender.now(PreviewAct::Back)><Icon name="back"/></button>
                <button type="button" class="icon-button pc-preview-forward" aria-label="Forward" title="Forward" disabled=move || !state.with(|s| s.as_ref().is_some_and(|s| s.forward)) on:click=move |_| sender.now(PreviewAct::Forward)><Icon name="chevron"/></button>
                <button type="button" class="icon-button" aria-label="Load again" title="Load again" disabled=no_page on:click=move |_| sender.now(PreviewAct::Reload)><Icon name="refresh"/></button>
                <input node_ref=address type="text" inputmode="url" autocapitalize="off" autocomplete="off" spellcheck="false" aria-label="Address" placeholder="localhost:5173"
                    disabled=move || !joined.get()
                    prop:value=move || typed.get().unwrap_or_else(|| state.with(|s| s.as_ref().map(|s| s.url.clone()).unwrap_or_default()))
                    on:input=move |e| typed.set(Some(event_target_value(&e)))
                    on:focus=move |_| if let Some(address) = address.get_untracked() { address.select(); }
                    on:keydown=move |e| if e.key() == "Escape" { typed.set(None); }/>
                <button type="button" class="icon-button" aria-label="Point at an element for the agent" title="Point at an element for the agent" aria-pressed=move || picking.get().to_string() disabled=no_page
                    on:click=move |_| { taking.set_value(false); found.set(None); picking.update(|p| *p = !*p); }><Icon name="pointer"/></button>
                <button type="button" class="icon-button pc-preview-keyboard" aria-label="Keyboard" title="Keyboard" disabled=no_page on:click=move |_| focus()><Icon name="keyboard"/></button>
                <ActionMenu label="Size and more" actions=menu><Icon name="more"/></ActionMenu>
                {move || loading.get().then(|| view! { <span class="pc-preview-loading" role="status" aria-label="Loading"/> })}
            </form>
            {move || { let e = problem.get(); (!e.is_empty()).then(|| view! { <p class="error" role="alert">{e}</p> }) }}
            {move || picking.get().then(|| view! { <p class="pc-preview-hint">"Choose what the next message is about."<button type="button" class="text-button" on:click=move |_| picking.set(false)>"Cancel"</button></p> })}
            <div class="pc-preview-stage" node_ref=stage>
                <Show when=move || !empty.get() fallback=move || view! {
                    <div class="agent-review-empty">
                        <Icon name="globe"/>
                        {move || {
                            let name = runner.with(|r| r.as_ref().map_or_else(|| "this PC".to_owned(), |r| r.name.clone()));
                            if !online.get() {
                                view! { <h3>"Not connected"</h3><p>{format!("A preview needs {name} to be on and connected to Dar.")}</p> }.into_any()
                            } else if !able.get() {
                                view! { <h3>"No browser for previews"</h3><p>{format!("Install Chromium or Chrome on {name}, or allow previews in its policy.json.")}</p> }.into_any()
                            } else {
                                view! {
                                    <h3>"Preview"</h3>
                                    <p>{format!("Use a web page that runs on {name}. The agent sees the same page.")}</p>
                                    {move || servers.get().map(|list| if list.is_empty() {
                                        view! { <p class="muted">"No web server runs in this thread's folder. Start one in the terminal, or ask the agent to."</p> }.into_any()
                                    } else {
                                        view! {
                                            <ul class="pc-preview-servers" aria-label="Web servers in this folder">
                                                {list.into_iter().map(|s| view! {
                                                    <li><button type="button" class="secondary-button" disabled=busy on:click=move |_| go(format!("localhost:{}", s.port))>
                                                        <strong>{format!("localhost:{}", s.port)}</strong><span>{s.name.clone()}</span>
                                                    </button></li>
                                                }).collect_view()}
                                            </ul>
                                        }.into_any()
                                    })}
                                }.into_any()
                            }
                        }}
                    </div>
                }>
                    <div class="pc-preview-page" node_ref=page class:is-picking=picking
                        on:pointerdown=on_down on:pointermove=on_move on:pointerup=on_up
                        on:pointercancel=move |_| finger.set_value(None)
                        on:contextmenu=move |e: web_sys::MouseEvent| e.prevent_default()
                        on:wheel=on_wheel>
                        <canvas node_ref=canvas width="0" height="0"/>
                        {move || (picking.get() && found.with(Option::is_some)).then(|| view! { <span class="pc-preview-mark" node_ref=mark aria-hidden="true"/> })}
                        <textarea node_ref=keys class="pc-preview-keys" aria-label="Page. Press F6 to leave it." autocapitalize="off" autocomplete="off" spellcheck="false" prop:value=KEPT
                            on:keydown=on_key_down on:keyup=on_key_up on:input=on_input on:compositionend=move |e| on_input(e.into()) on:paste=on_paste/>
                    </div>
                </Show>
            </div>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_element_tells_the_agent_what_it_is() {
        let element = Element {
            selector: "#save".into(),
            label: "<button> \u{201c}Save\u{201d}".into(),
            html: "<button id=\"save\">Save</button>".into(),
            ..Element::default()
        };
        let chip = chip("a".into(), element, "http://localhost:3000/");
        for part in ["localhost:3000", "`#save`", "<button id"] {
            assert!(chip.content.contains(part), "{}", chip.content);
        }
        assert_eq!(held(true, true, false, true), ALT | CTRL | SHIFT);
    }
}
