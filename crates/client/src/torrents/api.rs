//! Typed REST client and live WebSocket transport for `/api/v1/torrents/*`.

use std::cell::RefCell;
use std::rc::Rc;

use send_wrapper::SendWrapper;
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;

use crate::api::{Req, RequestError, request};
use crate::torrents::model::{
    AddTorrentOptions, AltSpeedRequest, AltSpeedResponse, BulkTorrentRequest, BulkTorrentResponse,
    DeleteTorrentResponse, ListTorrentsResponse, LiveWsFrame, ParseTorrentResponse,
    PatchTorrentFilesRequest, PatchTorrentRequest, SubscribeFilesMessage, TorrentDetailResponse,
    TorrentFilesResponse, TorrentResponse,
};

pub const BASE_PATH: &str = "/api/v1/torrents";
pub const LIVE_WS_PATH: &str = "/api/v1/torrents/live";

/// Builds the optimistic concurrency `If-Match` header required by backend torrent mutations.
pub fn if_match_header(revision: u32) -> String {
    format!("\"torrents:{revision}\"")
}

/// Encodes a single path segment for `/api/v1/torrents/:id`.
fn encode_id(id: &str) -> String {
    let mut out = String::with_capacity(id.len());
    for b in id.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `GET /api/v1/torrents`
pub async fn list_torrents(
    signal: Option<web_sys::AbortSignal>,
) -> Result<ListTorrentsResponse, RequestError> {
    request(
        BASE_PATH,
        Req {
            signal,
            ..Default::default()
        },
    )
    .await
}

/// `POST /api/v1/torrents/parse` (multipart `file` up to 32 MiB).
pub async fn parse_torrent_file(
    csrf: &str,
    file: &web_sys::File,
    signal: Option<web_sys::AbortSignal>,
) -> Result<ParseTorrentResponse, RequestError> {
    let form = web_sys::FormData::new().map_err(|_| RequestError {
        status: 0,
        message: "Could not prepare upload form.".to_owned(),
    })?;
    let _ = form.append_with_blob("file", file);
    request(
        &format!("{BASE_PATH}/parse"),
        Req {
            method: "POST",
            raw: Some(form.into()),
            csrf: Some(csrf),
            signal,
            ..Default::default()
        },
    )
    .await
}

/// `POST /api/v1/torrents` (JSON body for magnet URI).
pub async fn add_magnet(
    csrf: &str,
    options: &AddTorrentOptions,
) -> Result<TorrentResponse, RequestError> {
    let body = serde_json::to_string(options).map_err(|_| RequestError {
        status: 0,
        message: "Could not serialize torrent options.".to_owned(),
    })?;
    request(
        BASE_PATH,
        Req {
            method: "POST",
            body: Some(body),
            csrf: Some(csrf),
            ..Default::default()
        },
    )
    .await
}

/// `POST /api/v1/torrents` (multipart `FormData` with `file` + JSON `options` for `.torrent`).
pub async fn add_torrent_file(
    csrf: &str,
    file: &web_sys::File,
    options: &AddTorrentOptions,
) -> Result<TorrentResponse, RequestError> {
    let options_json = serde_json::to_string(options).map_err(|_| RequestError {
        status: 0,
        message: "Could not serialize torrent options.".to_owned(),
    })?;
    let form = web_sys::FormData::new().map_err(|_| RequestError {
        status: 0,
        message: "Could not prepare upload form.".to_owned(),
    })?;
    let _ = form.append_with_blob("file", file);
    let _ = form.append_with_str("options", &options_json);
    request(
        BASE_PATH,
        Req {
            method: "POST",
            raw: Some(form.into()),
            csrf: Some(csrf),
            ..Default::default()
        },
    )
    .await
}

/// `GET /api/v1/torrents/:id`
pub async fn get_torrent(
    id: &str,
    signal: Option<web_sys::AbortSignal>,
) -> Result<TorrentDetailResponse, RequestError> {
    let url = format!("{BASE_PATH}/{}", encode_id(id));
    request(
        &url,
        Req {
            signal,
            ..Default::default()
        },
    )
    .await
}

/// `GET /api/v1/torrents/:id/files`
pub async fn get_torrent_files(
    id: &str,
    signal: Option<web_sys::AbortSignal>,
) -> Result<TorrentFilesResponse, RequestError> {
    let url = format!("{BASE_PATH}/{}/files", encode_id(id));
    request(
        &url,
        Req {
            signal,
            ..Default::default()
        },
    )
    .await
}

/// `PATCH /api/v1/torrents/:id` (`If-Match`)
pub async fn patch_torrent(
    csrf: &str,
    id: &str,
    revision: u32,
    patch: &PatchTorrentRequest,
) -> Result<TorrentResponse, RequestError> {
    let url = format!("{BASE_PATH}/{}", encode_id(id));
    let if_match = if_match_header(revision);
    let body = serde_json::to_string(patch).map_err(|_| RequestError {
        status: 0,
        message: "Could not serialize torrent update.".to_owned(),
    })?;
    request(
        &url,
        Req {
            method: "PATCH",
            body: Some(body),
            csrf: Some(csrf),
            headers: &[("if-match", &if_match)],
            ..Default::default()
        },
    )
    .await
}

/// `PATCH /api/v1/torrents/:id/files` (`If-Match`)
pub async fn patch_torrent_files(
    csrf: &str,
    id: &str,
    revision: u32,
    selected_spec: &str,
    high_priority_spec: &str,
) -> Result<TorrentResponse, RequestError> {
    let url = format!("{BASE_PATH}/{}/files", encode_id(id));
    let if_match = if_match_header(revision);
    let body = serde_json::to_string(&PatchTorrentFilesRequest {
        selected_spec: selected_spec.to_owned(),
        high_priority_spec: high_priority_spec.to_owned(),
    })
    .map_err(|_| RequestError {
        status: 0,
        message: "Could not serialize file selection.".to_owned(),
    })?;
    request(
        &url,
        Req {
            method: "PATCH",
            body: Some(body),
            csrf: Some(csrf),
            headers: &[("if-match", &if_match)],
            ..Default::default()
        },
    )
    .await
}

async fn post_torrent_action(
    csrf: &str,
    id: &str,
    revision: u32,
    action: &str,
) -> Result<TorrentResponse, RequestError> {
    let url = format!("{BASE_PATH}/{}/{action}", encode_id(id));
    let if_match = if_match_header(revision);
    request(
        &url,
        Req {
            method: "POST",
            body: Some("{}".to_owned()),
            csrf: Some(csrf),
            headers: &[("if-match", &if_match)],
            ..Default::default()
        },
    )
    .await
}

/// `POST /api/v1/torrents/:id/pause` (`If-Match`)
pub async fn pause_torrent(
    csrf: &str,
    id: &str,
    revision: u32,
) -> Result<TorrentResponse, RequestError> {
    post_torrent_action(csrf, id, revision, "pause").await
}

/// `POST /api/v1/torrents/:id/resume` (`If-Match`)
pub async fn resume_torrent(
    csrf: &str,
    id: &str,
    revision: u32,
) -> Result<TorrentResponse, RequestError> {
    post_torrent_action(csrf, id, revision, "resume").await
}

/// `POST /api/v1/torrents/:id/recheck` (`If-Match`)
pub async fn recheck_torrent(
    csrf: &str,
    id: &str,
    revision: u32,
) -> Result<TorrentResponse, RequestError> {
    post_torrent_action(csrf, id, revision, "recheck").await
}

/// `DELETE /api/v1/torrents/:id?deleteFiles=true|false` (`If-Match`)
pub async fn delete_torrent(
    csrf: &str,
    id: &str,
    revision: u32,
    delete_files: bool,
) -> Result<DeleteTorrentResponse, RequestError> {
    let flag = if delete_files { "true" } else { "false" };
    let url = format!("{BASE_PATH}/{}?deleteFiles={flag}", encode_id(id));
    let if_match = if_match_header(revision);
    request(
        &url,
        Req {
            method: "DELETE",
            csrf: Some(csrf),
            headers: &[("if-match", &if_match)],
            ..Default::default()
        },
    )
    .await
}

/// `POST /api/v1/torrents/bulk`
pub async fn bulk_action(
    csrf: &str,
    req: &BulkTorrentRequest,
) -> Result<BulkTorrentResponse, RequestError> {
    let body = serde_json::to_string(req).map_err(|_| RequestError {
        status: 0,
        message: "Could not serialize bulk action.".to_owned(),
    })?;
    request(
        &format!("{BASE_PATH}/bulk"),
        Req {
            method: "POST",
            body: Some(body),
            csrf: Some(csrf),
            ..Default::default()
        },
    )
    .await
}

/// `POST /api/v1/torrents/alt-speed`
pub async fn set_alt_speed(csrf: &str, enabled: bool) -> Result<AltSpeedResponse, RequestError> {
    let body = serde_json::to_string(&AltSpeedRequest { enabled }).map_err(|_| RequestError {
        status: 0,
        message: "Could not serialize alt-speed toggle.".to_owned(),
    })?;
    request(
        &format!("{BASE_PATH}/alt-speed"),
        Req {
            method: "POST",
            body: Some(body),
            csrf: Some(csrf),
            ..Default::default()
        },
    )
    .await
}

struct LiveWsInner {
    closed: bool,
    retry: u32,
    subscribed_files: Option<String>,
    socket: Option<web_sys::WebSocket>,
    retry_timer: Option<i32>,
    _retry_cb: Option<Closure<dyn FnMut()>>,
    _onopen: Option<Closure<dyn FnMut(web_sys::Event)>>,
    _onmessage: Option<Closure<dyn FnMut(web_sys::MessageEvent)>>,
    _onclose: Option<Closure<dyn FnMut(web_sys::CloseEvent)>>,
    _onerror: Option<Closure<dyn FnMut(web_sys::ErrorEvent)>>,
    on_frame: Rc<dyn Fn(LiveWsFrame)>,
    on_status: Rc<dyn Fn(bool)>,
}

impl LiveWsInner {
    fn teardown(&mut self) {
        self.closed = true;
        if let Some(timer) = self.retry_timer.take()
            && let Some(win) = web_sys::window()
        {
            win.clear_timeout_with_handle(timer);
        }
        self._retry_cb = None;
        if let Some(sock) = self.socket.take() {
            sock.set_onopen(None);
            sock.set_onmessage(None);
            sock.set_onclose(None);
            sock.set_onerror(None);
            let _ = sock.close();
        }
        self._onopen = None;
        self._onmessage = None;
        self._onclose = None;
        self._onerror = None;
    }

    fn send_subscription(&self) {
        if let Some(sock) = &self.socket
            && sock.ready_state() == web_sys::WebSocket::OPEN
            && let Ok(payload) = serde_json::to_string(&SubscribeFilesMessage {
                subscribe_files: self.subscribed_files.clone(),
            })
        {
            let _ = sock.send_with_str(&payload);
        }
    }

    fn open(state: &Rc<RefCell<Self>>) {
        if state.borrow().closed {
            return;
        }
        let Some(win) = web_sys::window() else {
            return;
        };
        let loc = win.location();
        let proto = if loc.protocol().unwrap_or_default() == "https:" {
            "wss"
        } else {
            "ws"
        };
        let host = loc.host().unwrap_or_default();
        if host.is_empty() {
            return;
        }
        let url = format!("{proto}://{host}{LIVE_WS_PATH}");
        let Ok(socket) = web_sys::WebSocket::new(&url) else {
            Self::schedule_reconnect(state);
            return;
        };

        let weak_open = Rc::downgrade(state);
        let onopen = Closure::<dyn FnMut(web_sys::Event)>::new(move |_| {
            let Some(rc) = weak_open.upgrade() else {
                return;
            };
            let on_status = {
                let mut inner = rc.borrow_mut();
                if inner.closed {
                    return;
                }
                inner.retry = 0;
                inner.send_subscription();
                inner.on_status.clone()
            };
            on_status(true);
        });
        socket.set_onopen(Some(onopen.as_ref().unchecked_ref()));

        let weak_msg = Rc::downgrade(state);
        let onmessage = Closure::<dyn FnMut(web_sys::MessageEvent)>::new(
            move |event: web_sys::MessageEvent| {
                let Some(rc) = weak_msg.upgrade() else {
                    return;
                };
                let on_frame = {
                    let inner = rc.borrow();
                    if inner.closed {
                        return;
                    }
                    inner.on_frame.clone()
                };
                if let Some(text) = event.data().as_string()
                    && let Ok(frame) = serde_json::from_str::<LiveWsFrame>(&text)
                {
                    on_frame(frame);
                }
            },
        );
        socket.set_onmessage(Some(onmessage.as_ref().unchecked_ref()));

        let weak_close = Rc::downgrade(state);
        let sock_close = socket.clone();
        let onclose = Closure::<dyn FnMut(web_sys::CloseEvent)>::new(move |_| {
            let Some(rc) = weak_close.upgrade() else {
                return;
            };
            let (should_reconnect, on_status) = {
                let mut inner = rc.borrow_mut();
                if inner.socket.as_ref() != Some(&sock_close) {
                    return;
                }
                inner.socket = None;
                inner._onopen = None;
                inner._onmessage = None;
                inner._onclose = None;
                inner._onerror = None;
                (!inner.closed, inner.on_status.clone())
            };
            if should_reconnect {
                on_status(false);
                Self::schedule_reconnect(&rc);
            }
        });
        socket.set_onclose(Some(onclose.as_ref().unchecked_ref()));

        let sock_err = socket.clone();
        let onerror = Closure::<dyn FnMut(web_sys::ErrorEvent)>::new(move |_| {
            let _ = sock_err.close();
        });
        socket.set_onerror(Some(onerror.as_ref().unchecked_ref()));

        let mut inner = state.borrow_mut();
        if inner.closed {
            socket.set_onopen(None);
            socket.set_onmessage(None);
            socket.set_onclose(None);
            socket.set_onerror(None);
            let _ = socket.close();
            return;
        }
        inner.socket = Some(socket);
        inner._onopen = Some(onopen);
        inner._onmessage = Some(onmessage);
        inner._onclose = Some(onclose);
        inner._onerror = Some(onerror);
    }

    fn schedule_reconnect(state: &Rc<RefCell<Self>>) {
        let delay_ms = {
            let mut inner = state.borrow_mut();
            if inner.closed || inner.retry_timer.is_some() {
                return;
            }
            let exp = inner.retry.min(10);
            inner.retry = inner.retry.saturating_add(1);
            (1000u32.saturating_mul(1u32 << exp)).min(15_000)
        };
        let Some(win) = web_sys::window() else {
            return;
        };
        let weak_retry = Rc::downgrade(state);
        let cb = Closure::<dyn FnMut()>::new(move || {
            let Some(rc) = weak_retry.upgrade() else {
                return;
            };
            {
                let mut inner = rc.borrow_mut();
                inner.retry_timer = None;
                inner._retry_cb = None;
                if inner.closed {
                    return;
                }
            }
            Self::open(&rc);
        });
        if let Ok(timer) = win.set_timeout_with_callback_and_timeout_and_arguments_0(
            cb.as_ref().unchecked_ref(),
            delay_ms as i32,
        ) {
            let mut inner = state.borrow_mut();
            if inner.closed {
                win.clear_timeout_with_handle(timer);
            } else {
                inner.retry_timer = Some(timer);
                inner._retry_cb = Some(cb);
            }
        }
    }
}

/// Owned handle to a live `/api/v1/torrents/live` WebSocket connection.
///
/// Dropping this handle deterministically cancels pending reconnect timers, detaches all DOM
/// event handlers, and closes the WebSocket without touching any disposed Leptos signals.
pub struct LiveWsHandle {
    inner: SendWrapper<Rc<RefCell<LiveWsInner>>>,
}

impl LiveWsHandle {
    /// Subscribes to sparse per-file deltas for `torrent_id` (or `None` to unsubscribe).
    pub fn subscribe_files(&self, torrent_id: Option<String>) {
        let mut inner = self.inner.borrow_mut();
        if inner.closed {
            return;
        }
        if inner.subscribed_files != torrent_id {
            inner.subscribed_files = torrent_id;
            inner.send_subscription();
        }
    }

    /// Returns true if the underlying WebSocket is currently open.
    pub fn is_connected(&self) -> bool {
        self.inner
            .borrow()
            .socket
            .as_ref()
            .is_some_and(|s| s.ready_state() == web_sys::WebSocket::OPEN)
    }

    /// Explicitly closes the WebSocket and cancels any reconnect timer.
    pub fn close(&self) {
        self.inner.borrow_mut().teardown();
    }
}

impl Drop for LiveWsHandle {
    fn drop(&mut self) {
        if self.inner.valid() {
            self.inner.borrow_mut().teardown();
        }
    }
}

/// Opens a managed `WS /api/v1/torrents/live` stream with automatic backoff reconnects.
///
/// Callbacks should use Leptos `try_` signal accessors (e.g. `try_set` / `try_update`) as an
/// extra safeguard, though dropping the returned `LiveWsHandle` guarantees no further callbacks.
pub fn connect_live_ws(
    on_frame: impl Fn(LiveWsFrame) + 'static,
    on_status: impl Fn(bool) + 'static,
) -> LiveWsHandle {
    let state = Rc::new(RefCell::new(LiveWsInner {
        closed: false,
        retry: 0,
        subscribed_files: None,
        socket: None,
        retry_timer: None,
        _retry_cb: None,
        _onopen: None,
        _onmessage: None,
        _onclose: None,
        _onerror: None,
        on_frame: Rc::new(on_frame),
        on_status: Rc::new(on_status),
    }));
    LiveWsInner::open(&state);
    LiveWsHandle {
        inner: SendWrapper::new(state),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn if_match_and_id_encoding_match_backend_contract() {
        assert_eq!(if_match_header(0), "\"torrents:0\"");
        assert_eq!(if_match_header(42), "\"torrents:42\"");
        assert_eq!(encode_id("abc-123_XYZ.0"), "abc-123_XYZ.0");
        assert_eq!(encode_id("a/b?c=1"), "a%2Fb%3Fc%3D1");
    }

    #[test]
    fn subscribe_message_serializes_exact_contract() {
        let sub = SubscribeFilesMessage {
            subscribe_files: Some("tor-1".to_owned()),
        };
        assert_eq!(
            serde_json::to_string(&sub).unwrap(),
            r#"{"subscribeFiles":"tor-1"}"#
        );
        let unsub = SubscribeFilesMessage {
            subscribe_files: None,
        };
        assert_eq!(
            serde_json::to_string(&unsub).unwrap(),
            r#"{"subscribeFiles":null}"#
        );
    }
}
