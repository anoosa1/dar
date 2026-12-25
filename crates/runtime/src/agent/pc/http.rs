//! HTTP routes of PCs and the threads on them, under `/api/v1/agent`.

use axum::body::Body;
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use dar_agent_protocol::{
    Attachment, CloneRepository, PairingRequest, Reply, Request, Schedule, SendRequest, ToRunner,
    is_id,
};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};

use super::{Change, Hub};
use crate::auth;
use crate::error::{AppError, Result};
use crate::http::{Api, Runtime, body_object, json_response, ok};

/// A message of 256 KiB can double when it is quoted.
const MAX_SEND: usize = 1024 * 1024;
const MAX_BODY: usize = 256 * 1024;

fn input<T: DeserializeOwned>(map: Map<String, Value>) -> Result<T> {
    serde_json::from_value(Value::Object(map)).map_err(|_| AppError::invalid())
}

/// What a page gets after its change. Everything else reaches it on the live connection.
fn answer(change: &Change) -> Value {
    json!({
        "threadId": change.thread_id, "revision": change.revision, "title": change.title,
        "modifiedAt": change.modified_at, "state": change.state, "entries": change.entries,
        "removed": change.removed,
    })
}

/// Routes for runners, which have no session: pairing, and a message's attachments.
pub(crate) async fn handle_runner(
    runtime: &Runtime,
    method: &Method,
    path: &str,
    headers: &HeaderMap,
    peer: &str,
    body: Body,
) -> Result<Response> {
    let hub = &runtime.agent.pc;
    // No page of any site has business here.
    if headers.contains_key(header::ORIGIN) {
        return Err(AppError::new("invalidOrigin", 403));
    }
    if crate::installed::app_disabled(&runtime.db, "agent").await? {
        return Err(AppError::not_found());
    }
    if let Some(rest) = path.strip_prefix("/runner/attachments/")
        && *method == Method::GET
        && let Some((thread_id, id)) = rest.split_once('/')
        && is_id(thread_id)
        && is_id(id)
    {
        let access = hub.runner_access(bearer(headers)).await?;
        let thread = hub.runner_thread(&access.runner_id, thread_id).await?;
        let (_, file) = runtime
            .agent
            .attachment_file(&thread.owner_id, thread_id, id)
            .await?;
        let stream = tokio_util::io::ReaderStream::new(file);
        return Ok(Response::new(Body::from_stream(stream)));
    }
    if *method != Method::POST {
        return Err(AppError::not_found());
    }
    match path {
        "/pairing" => {
            runtime.attempt_up_to(&format!("agent-pairing:{peer}"), 10)?;
            let mut request: PairingRequest = input(body_object(body, 4096, headers).await?)?;
            request.hostname = request
                .hostname
                .chars()
                .filter(|c| !c.is_control())
                .take(60)
                .collect();
            let digest = request.digest.as_bytes();
            if digest.len() != 64
                || !digest.iter().all(u8::is_ascii_hexdigit)
                || request.runner_id.as_ref().is_some_and(|id| !is_id(id))
            {
                return Err(AppError::invalid());
            }
            ok(json!(hub.start_pairing(request)?))
        }
        "/pairing/status" => {
            runtime.attempt_up_to(&format!("agent-pairing-status:{peer}"), 60)?;
            let body = body_object(body, 4096, headers).await?;
            let digest = body.get("digest").and_then(Value::as_str);
            ok(json!(hub.pairing_status(digest.unwrap_or_default())?))
        }
        _ => Err(AppError::not_found()),
    }
}

pub(crate) fn bearer(headers: &HeaderMap) -> &str {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or_default()
}

/// Answers what concerns PCs. The body comes back for any other route.
pub(crate) async fn handle(r: &Api<'_>, body: Body) -> Result<std::result::Result<Response, Body>> {
    let sub = r.path.strip_prefix("/api/v1/agent").unwrap_or(r.path);
    let segments: Vec<&str> = sub.split('/').skip(1).collect();
    match segments.as_slice() {
        ["runners", ..] | ["confirm"] | ["pair", _] => runners(r, &segments, body).await.map(Ok),
        ["push"] => devices(r, body).await.map(Ok),
        ["schedules", rest @ ..] => schedules(r, rest, body).await.map(Ok),
        ["threads", id, rest @ ..] if is_id(id) => thread(r, id, rest, body).await,
        _ => Ok(Err(body)),
    }
}

/// Prompts that start by themselves on PCs.
async fn schedules(r: &Api<'_>, rest: &[&str], body: Body) -> Result<Response> {
    let hub = &r.runtime.agent.pc;
    let session = r.session_id();
    match (r.method, rest) {
        (&Method::GET, []) => ok(hub.page(session, "schedules", json!({})).await?),
        (&Method::PUT, [id]) if is_id(id) => {
            hub.check(session)?;
            let body = r.body(body, MAX_BODY).await?;
            let project_id = body.get("projectId").cloned();
            let schedule: Schedule = input(body)?;
            let document = json!({
                "id": id, "projectId": project_id, "nextAt": super::schedule::first(&schedule)?,
                "schedule": schedule,
            });
            ok(hub.page(session, "putSchedule", document).await?)
        }
        (&Method::DELETE, [id]) => {
            let document = json!({ "id": id });
            ok(hub.page(session, "removeSchedule", document).await?)
        }
        (&Method::POST, [id, "start"]) => {
            hub.check(session)?;
            let document = json!({ "id": id });
            let change: Change = super::typed(hub.page(session, "startSchedule", document).await?)?;
            hub.announce(&change, &|_| true);
            ok(answer(&change))
        }
        _ => Err(AppError::not_found()),
    }
}

/// Browsers that want to hear about agents while no page is open.
async fn devices(r: &Api<'_>, body: Body) -> Result<Response> {
    let push = &r.runtime.agent.pc.0.push;
    match *r.method {
        Method::GET => ok(json!({ "key": push.key()? })),
        Method::POST => {
            let device = input(r.body(body, 8192).await?)?;
            push.add(r.user_id(), r.session_id(), device)?;
            ok(json!({ "ok": true }))
        }
        Method::DELETE => {
            let body = r.body(body, 8192).await?;
            let endpoint = body.get("endpoint").and_then(Value::as_str);
            push.remove(r.user_id(), endpoint.ok_or_else(AppError::invalid)?)?;
            ok(json!({ "ok": true }))
        }
        _ => Err(AppError::new("methodNotAllowed", 405)),
    }
}

/// The script that shows them. A browser wants it at the top of the site.
pub(crate) fn push_worker() -> Response {
    let headers = [
        (header::CONTENT_TYPE, "text/javascript; charset=utf-8"),
        (header::CACHE_CONTROL, "no-cache"),
    ];
    (headers, include_str!("push-worker.js")).into_response()
}

async fn runners(r: &Api<'_>, segments: &[&str], body: Body) -> Result<Response> {
    let hub = &r.runtime.agent.pc;
    let session = r.session_id();
    match (r.method, segments) {
        (&Method::GET, ["runners"]) => {
            let mut value = hub.page(session, "runners", json!({})).await?;
            for runner in value["items"].as_array_mut().into_iter().flatten() {
                *runner = json!(hub.seen(runner.take())?);
            }
            value["confirmed"] = json!(hub.is_confirmed(session));
            ok(value)
        }
        (&Method::POST, ["confirm"]) => {
            let key = format!("agent-confirm:{}", r.user_id());
            r.runtime.attempt_up_to(&key, 10)?;
            let body = r.body(body, 4096).await?;
            let password = body.get("password").and_then(Value::as_str);
            r.runtime
                .confirm(r.username(), password.ok_or_else(AppError::invalid)?)
                .await?;
            r.runtime.succeeded(&key);
            hub.confirm(session);
            ok(json!({ "confirmed": true }))
        }
        (&Method::GET, ["pair", code]) => {
            r.runtime
                .attempt_up_to(&format!("agent-pair:{}", r.user_id()), 20)?;
            let request = hub.pairing(code)?;
            // A known PC keeps the name its user gave it.
            let list = hub.page(session, "runners", json!({})).await?;
            let known = list["items"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|v| v["id"].as_str() == request.runner_id.as_deref());
            ok(json!({
                "hostname": request.hostname,
                "name": known.and_then(|v| v["name"].as_str()).unwrap_or(&request.hostname),
                "known": known.is_some(),
            }))
        }
        (&Method::POST, ["pair", code]) => {
            hub.check(session)?;
            r.runtime
                .attempt_up_to(&format!("agent-pair:{}", r.user_id()), 20)?;
            let request = hub.pairing(code)?;
            let body = r.body(body, 4096).await?;
            let name = body
                .get("name")
                .and_then(Value::as_str)
                .filter(|n| !n.trim().is_empty())
                .unwrap_or(&request.hostname);
            let add = async |id: String| {
                let document = json!({ "id": id, "name": name, "digest": request.digest });
                hub.page(session, "addRunner", document).await
            };
            let value = match add(request.runner_id.clone().unwrap_or_else(auth::uuid)).await {
                // The PC belonged to another account: it starts new here.
                Err(e) if e.code == "conflict" => add(auth::uuid()).await?,
                other => other?,
            };
            let id = value["id"].as_str().unwrap_or_default().to_owned();
            if let Some(old) = hub.runner(&id) {
                old.end.cancel();
            }
            hub.finish_pairing(code, &id, r.username());
            hub.tell_runner(r.user_id(), value.clone());
            ok(json!(hub.seen(value)?))
        }
        (&Method::PATCH, ["runners", id]) => {
            let body = r.body(body, 4096).await?;
            let document = json!({ "id": id, "name": body.get("name") });
            let value = hub.page(session, "renameRunner", document).await?;
            hub.tell_runner(r.user_id(), value.clone());
            ok(json!(hub.seen(value)?))
        }
        (&Method::DELETE, ["runners", id]) => {
            let value = hub
                .page(session, "removeRunner", json!({ "id": id }))
                .await?;
            if let Some(runner) = hub.runner(id) {
                runner.end.cancel();
            }
            for change in value["threads"].as_array().into_iter().flatten() {
                if let Ok(change) = super::typed::<Change>(change.clone()) {
                    hub.announce(&change, &|_| true);
                }
            }
            hub.tell(
                r.user_id(),
                None,
                &dar_agent_protocol::LiveEvent::RunnerRemoved { id: (*id).into() },
            );
            ok(json!({ "id": id }))
        }
        (&Method::POST, ["runners", id, "request"]) => {
            hub.check(session)?;
            let request: Request = input(r.body(body, MAX_BODY).await?)?;
            if !matches!(
                request,
                Request::Folders { .. }
                    | Request::Inspect { .. }
                    | Request::Refresh {}
                    | Request::Limits {}
            ) {
                return Err(AppError::invalid());
            }
            ok(hub.own_runner(r.user_id(), id)?.request(request).await?)
        }
        (&Method::POST, ["runners", id, "repository"]) => {
            hub.check(session)?;
            let body = r.body(body, 8192).await?;
            let text = |name: &str| body.get(name).and_then(Value::as_str).map(str::to_owned);
            let folder_id = text("folderId").ok_or_else(AppError::invalid)?;
            let runner = hub.own_runner(r.user_id(), id)?;
            let (password, digest) = auth::opaque_token();
            let password_id = auth::uuid();
            let document = json!({
                "id": password_id, "runnerId": id, "folderId": folder_id, "digest": digest,
            });
            let lent = hub.page(session, "lendRepository", document).await?;
            let request = Request::Clone(CloneRepository {
                folder_id: folder_id.clone(),
                name: lent["name"].as_str().unwrap_or_default().to_owned(),
                username: r.username().to_owned(),
                password,
                path: text("path"),
            });
            let cloned = runner.request(request).await;
            // After a lost connection the PC may have the new password, so both keep working.
            let unknown = cloned
                .as_ref()
                .is_err_and(|e| matches!(e.code.as_str(), "runnerOffline" | "runnerTimeout"));
            if !unknown {
                let document = json!({
                    "id": password_id, "runnerId": id, "folderId": folder_id,
                    "arrived": cloned.is_ok(),
                });
                hub.page(session, "lentRepository", document).await?;
            }
            ok(cloned?)
        }
        _ => Err(AppError::not_found()),
    }
}

/// Routes of one thread. Some also exist for threads on the server; those pass.
async fn thread(
    r: &Api<'_>,
    id: &str,
    rest: &[&str],
    body: Body,
) -> Result<std::result::Result<Response, Body>> {
    let hub = &r.runtime.agent.pc;
    let agent = &r.runtime.agent;
    let session = r.session_id();
    let value = match (r.method, rest) {
        (&Method::GET, ["entries"]) => {
            let before = match r.q_opt("before") {
                None => None,
                Some(n) => Some(n.parse::<u32>().map_err(|_| AppError::invalid())?),
            };
            hub.entries(session, id, before).await?
        }
        (&Method::GET, ["shown", entry_id]) => {
            hub.flush(id).await;
            let document = json!({ "threadId": id, "entryId": entry_id });
            let page = hub.page(session, "shown", document).await?;
            return Ok(Ok(shown(page["html"].as_str().unwrap_or_default())));
        }
        (&Method::POST, ["send"]) => {
            hub.check(session)?;
            let mut request: SendRequest = input(r.body(body, MAX_SEND).await?)?;
            for attachment in &mut request.message.attachments {
                let stored = agent
                    .attachment_info(r.user_id(), id, &attachment.id)
                    .await?;
                *attachment = Attachment {
                    id: stored.id,
                    name: stored.name,
                    media_type: stored.media_type,
                    size: stored.size,
                };
            }
            answer(&hub.change(session, id, "send", json!(request)).await?)
        }
        (&Method::POST, ["queue"]) => {
            hub.check(session)?;
            let change = Value::Object(r.body(body, MAX_BODY).await?);
            let document = json!({ "change": change });
            answer(&hub.change(session, id, "queue", document).await?)
        }
        (&Method::PATCH, ["state"]) => {
            let document = Value::Object(r.body(body, MAX_BODY).await?);
            answer(&hub.change(session, id, "configure", document).await?)
        }
        (&Method::POST, ["stop"]) => {
            let thread = hub.open(session, id).await?;
            match hub.runner(&thread.runner_id) {
                Some(runner) => {
                    runner.send(ToRunner::Stop {
                        thread_id: id.to_owned(),
                    });
                    answer(&thread)
                }
                None => answer(&hub.change(session, id, "withdraw", json!({})).await?),
            }
        }
        (&Method::POST, ["entries", entry_id, "reply"]) => {
            hub.check(session)?;
            let reply: Reply = input(r.body(body, MAX_BODY).await?)?;
            let document = json!({ "threadId": id, "entryId": entry_id });
            let thread: Change = super::typed(hub.page(session, "waiting", document).await?)?;
            hub.own_runner(r.user_id(), &thread.runner_id)?
                .send(ToRunner::Reply {
                    thread_id: id.to_owned(),
                    entry_id: (*entry_id).to_owned(),
                    reply,
                });
            json!({ "ok": true })
        }
        (&Method::POST, ["request"]) => {
            let mut body = r.body(body, MAX_BODY).await?;
            let thread = hub.open(session, id).await?;
            let method = body.get("method").and_then(Value::as_str);
            if !matches!(
                method,
                Some(
                    "commands"
                        | "gitStatus"
                        | "changes"
                        | "gitAction"
                        | "restore"
                        | "previewOpen"
                        | "previewServers"
                )
            ) {
                return Err(AppError::invalid());
            }
            if let Some(params) = body
                .entry("params")
                .or_insert_with(|| json!({}))
                .as_object_mut()
            {
                params.insert("place".into(), json!(thread.place()));
            }
            let request: Request = input(body)?;
            let opens = matches!(request, Request::PreviewOpen { .. });
            let answer = ask(r, hub, &thread, request).await?;
            if opens {
                hub.preview_opened(r.user_id(), id, &thread.runner_id);
            }
            answer
        }
        (_, ["files" | "file" | "terminal", ..] | ["attachments", _] | [])
            if matches!(
                *r.method,
                Method::GET | Method::POST | Method::PUT | Method::DELETE
            ) =>
        {
            let thread = match hub.open(session, id).await {
                Ok(thread) => thread,
                // Not on a PC, or not there at all.
                Err(e) if e.code == "notFound" => return Ok(Err(body)),
                Err(e) => return Err(e),
            };
            return shared(r, hub, thread, rest, body).await;
        }
        _ => return Ok(Err(body)),
    };
    ok(value).map(Ok)
}

/// A page an agent made. It runs apart from Dar, even when someone opens its address directly:
/// without the user's session, without storage, and without the network.
fn shown(html: &str) -> Response {
    const POLICY: &str = "sandbox allow-scripts; default-src 'none'; script-src 'unsafe-inline'; \
        style-src 'unsafe-inline'; img-src data: blob:; font-src data:; media-src data: blob:; \
        base-uri 'none'; form-action 'none'; frame-ancestors 'self'";
    let headers = [
        (header::CONTENT_TYPE, "text/html; charset=utf-8"),
        (header::CACHE_CONTROL, "private, max-age=3600"),
        (header::CONTENT_SECURITY_POLICY, POLICY),
    ];
    (headers, html.to_owned()).into_response()
}

/// Routes with the same form for threads on the server and on a PC.
async fn shared(
    r: &Api<'_>,
    hub: &Hub,
    thread: Change,
    rest: &[&str],
    body: Body,
) -> Result<std::result::Result<Response, Body>> {
    let thread_id = thread.thread_id.clone();
    let place = thread.place();
    let tab = |v: Option<&str>| -> Result<String> {
        let tab = v.filter(|t| !t.is_empty()).unwrap_or("main");
        let plain = |b: u8| b.is_ascii_alphanumeric() || b == b'-';
        if tab.len() <= 64 && tab.bytes().all(plain) {
            Ok(tab.to_owned())
        } else {
            Err(AppError::invalid())
        }
    };
    let text = |map: &Map<String, Value>, name: &str| {
        map.get(name).and_then(Value::as_str).map(str::to_owned)
    };
    let size = |map: &Map<String, Value>, name: &str, default: u16| {
        let n = map.get(name).and_then(Value::as_f64);
        n.map_or(default, |n| n.clamp(1.0, 1000.0) as u16)
    };
    let request = match (r.method, rest) {
        (&Method::GET, ["files"]) => Request::Files {
            place,
            query: r.q("query").chars().take(200).collect(),
        },
        (&Method::GET, ["file"]) => Request::File {
            place,
            path: r.q("path"),
        },
        (&Method::GET, ["terminal"]) => Request::TerminalRead {
            thread_id,
            tab_id: tab(Some(&r.q("tabId")))?,
            after: match r.q("after").as_str() {
                "" => 0,
                n => n.parse().map_err(|_| AppError::invalid())?,
            },
        },
        (&Method::DELETE, ["terminal"]) => Request::TerminalClose {
            thread_id,
            tab_id: r.q_opt("tabId").map(|t| tab(Some(&t))).transpose()?,
        },
        (&Method::POST, ["terminal"]) => {
            let map = r.body(body, MAX_BODY).await?;
            Request::TerminalOpen {
                place,
                tab_id: tab(text(&map, "tabId").as_deref())?,
                rows: size(&map, "rows", 24),
                cols: size(&map, "cols", 80),
                command: text(&map, "command").filter(|c| !c.trim().is_empty()),
            }
        }
        (&Method::POST, ["terminal", "input"]) => {
            let map = r.body(body, MAX_BODY).await?;
            Request::TerminalInput {
                thread_id,
                tab_id: tab(text(&map, "tabId").as_deref())?,
                data: text(&map, "data").ok_or_else(AppError::invalid)?,
            }
        }
        (&Method::POST, ["terminal", "resize"]) => {
            let map = r.body(body, MAX_BODY).await?;
            Request::TerminalResize {
                thread_id,
                tab_id: tab(text(&map, "tabId").as_deref())?,
                rows: size(&map, "rows", 24),
                cols: size(&map, "cols", 80),
            }
        }
        (&Method::PUT, ["attachments", id]) => {
            let value = r
                .runtime
                .agent
                .upload(
                    r.session_id(),
                    r.user_id(),
                    &thread_id,
                    id,
                    &r.q("name"),
                    crate::agent::http::media_type(r.headers),
                    true,
                    body,
                )
                .await?;
            return Ok(Ok(json_response(&value, StatusCode::CREATED)));
        }
        (&Method::DELETE, []) => {
            let value = r
                .runtime
                .agent
                .delete_thread(r.session_id(), r.user_id(), &thread_id)
                .await?;
            // Its worktree and checkpoints go too, if the PC is there to do it.
            if let Some(runner) = hub.runner(&thread.runner_id) {
                let mut place = place;
                if thread.shared {
                    place.workspace = Default::default();
                }
                tokio::spawn(async move {
                    let _ = runner.request(Request::Forget { place }).await;
                });
            }
            return ok(value).map(Ok);
        }
        _ => return Ok(Err(body)),
    };
    ok(ask(r, hub, &thread, request).await?).map(Ok)
}

async fn ask(r: &Api<'_>, hub: &Hub, thread: &Change, request: Request) -> Result<Value> {
    hub.check(r.session_id())?;
    hub.own_runner(r.user_id(), &thread.runner_id)?
        .request(request)
        .await
}
