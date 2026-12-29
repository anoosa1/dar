//! Native-session Chat HTTP API (`next/runtime/chat/http.ts`); the database re-checks
//! the account and that Chat is enabled.

use std::collections::HashMap;

use axum::body::Body;
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::Response;
use serde_json::{Map, Value, json};

use crate::error::{AppError, Result};
use crate::http::{Runtime, body_object, json_response, ok};

use super::compose::Draft;
use super::{CHAT_LIMIT_ACCOUNTS, CHAT_LIMIT_NAME, CHAT_LIMIT_TEXT, ChatRuntime, is_account_id};

const BODY_LIMIT: usize = 512 * 1024;

fn friendly_message(code: &str) -> Option<String> {
    match code {
        "quotaExceeded" => Some(format!(
            "You can link up to {CHAT_LIMIT_ACCOUNTS} accounts."
        )),
        "conflict" => Some("This account is not linked. Link it again to send messages.".into()),
        "notFound" => Some("This chat or account no longer exists.".into()),
        _ => None,
    }
}

async fn input(body: Body, headers: &HeaderMap, allowed: &[&str]) -> Result<Map<String, Value>> {
    let value = body_object(body, BODY_LIMIT, headers).await?;
    if value.keys().any(|k| !allowed.contains(&k.as_str())) {
        return Err(AppError::invalid());
    }
    Ok(value)
}

fn str_req(value: Option<&Value>, max: usize) -> Result<String> {
    match value {
        Some(Value::String(s)) if s.encode_utf16().count() <= max => Ok(s.clone()),
        _ => Err(AppError::invalid()),
    }
}

fn str_opt(value: Option<&Value>, max: usize) -> Result<Option<String>> {
    match value {
        None => Ok(None),
        Some(Value::String(s)) if s.is_empty() => Ok(None),
        Some(Value::String(s)) if s.encode_utf16().count() <= max => Ok(Some(s.clone())),
        _ => Err(AppError::invalid()),
    }
}

fn str_default(value: Option<&Value>, max: usize) -> Result<String> {
    match value {
        None | Some(Value::Null) => Ok(String::new()),
        Some(Value::String(s)) if s.encode_utf16().count() <= max => Ok(s.clone()),
        _ => Err(AppError::invalid()),
    }
}

fn str_query(value: Option<&String>, max: usize) -> Result<String> {
    let s = value.map(String::as_str).unwrap_or("");
    if s.encode_utf16().count() > max {
        return Err(AppError::invalid());
    }
    Ok(s.to_owned())
}

fn strings(value: Option<&Value>, max: usize, length: usize) -> Result<Vec<String>> {
    value
        .and_then(Value::as_array)
        .filter(|list| list.len() <= max)
        .ok_or_else(AppError::invalid)?
        .iter()
        .map(|item| str_req(Some(item), length))
        .collect()
}

fn valid_poll(question: &str, poll: &Value) -> Result<Value> {
    let answers: Vec<String> = strings(poll.get("options"), 12, 100)?
        .iter()
        .map(|a| a.trim().to_owned())
        .collect();
    let distinct: std::collections::HashSet<&String> = answers.iter().collect();
    if question.trim().is_empty()
        || answers.len() < 2
        || answers.iter().any(String::is_empty)
        || distinct.len() != answers.len()
    {
        return Err(AppError::with(
            "invalidInput",
            400,
            "A poll needs a question and at least two different answers.",
        ));
    }
    Ok(json!({
        "options": answers.iter().map(|a| json!({ "text": a })).collect::<Vec<_>>(),
        "max": if poll["many"] == true { 0 } else { 1 },
        "hours": poll["hours"].as_u64().unwrap_or(24).clamp(1, 768),
    }))
}

/// Which of a message's files; the first when nothing is said.
fn file_index(value: Option<u64>) -> usize {
    value.unwrap_or(0).min(100) as usize
}

fn valid_link_phone(phone: &str) -> bool {
    let rest = phone.strip_prefix('+').unwrap_or(phone);
    (7..=30).contains(&rest.len())
        && rest
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b' ' | b'(' | b')' | b'-'))
}

pub async fn handle_http(
    _runtime: &Runtime,
    method: &Method,
    path: &str,
    query: &HashMap<String, String>,
    headers: &HeaderMap,
    session_id: &str,
    chat: &ChatRuntime,
    body: Body,
) -> Result<Response> {
    let sub = path.strip_prefix("/api/v1/chat").unwrap_or(path);
    match dispatch(method, sub, query, headers, session_id, chat, body).await {
        Ok(Some(response)) => Ok(response),
        Ok(None) => Err(AppError::not_found()),
        Err(error) => {
            if error.message == error.code
                && let Some(msg) = friendly_message(&error.code)
            {
                return Err(AppError::with(&error.code, error.status, &msg));
            }
            Err(error)
        }
    }
}

async fn dispatch(
    method: &Method,
    path: &str,
    query: &HashMap<String, String>,
    headers: &HeaderMap,
    session_id: &str,
    chat: &ChatRuntime,
    body: Body,
) -> Result<Option<Response>> {
    if path == "/overview" && *method == Method::GET {
        return Ok(Some(ok(chat.overview(session_id).await?)?));
    }
    if path == "/changes" && *method == Method::GET {
        let after = query.get("after").and_then(|v| v.parse::<u32>().ok());
        let params = after.map_or(json!({}), |after| json!({ "after": after }));
        return Ok(Some(ok(chat.call(session_id, "changes", params).await?)?));
    }
    if path == "/push" {
        let body = match *method {
            Method::GET => Value::Null,
            _ => Value::Object(input(body, headers, &["endpoint", "keys"]).await?),
        };
        return Ok(Some(ok(chat.devices(method, session_id, body).await?)?));
    }
    if path == "/threads" && *method == Method::GET {
        let mut params = Map::new();
        params.insert(
            "accountId".to_owned(),
            json!(query.get("accountId").map(String::as_str).unwrap_or("")),
        );
        params.insert(
            "view".to_owned(),
            json!(query.get("view").map(String::as_str).unwrap_or("chats")),
        );
        if let Some(cursor) = query.get("cursor").filter(|s| !s.is_empty()) {
            params.insert("cursor".to_owned(), json!(cursor));
        }
        return Ok(Some(ok(chat
            .call(session_id, "threads", Value::Object(params))
            .await?)?));
    }
    if path == "/messages" && *method == Method::GET {
        let mut params = Map::new();
        params.insert(
            "threadId".to_owned(),
            json!(query.get("threadId").map(String::as_str).unwrap_or("")),
        );
        if let Some(before) = query.get("before").filter(|s| !s.is_empty()) {
            params.insert("before".to_owned(), json!(before));
        }
        if let Some(limit) = query.get("limit").and_then(|n| n.parse::<u32>().ok()) {
            params.insert("limit".to_owned(), json!(limit));
        }
        // Only the messages with these IDs, for a copy on a PC.
        if let Some(ids) = query.get("ids") {
            let ids: Vec<&str> = ids.split(',').filter(|s| !s.is_empty()).collect();
            params.insert("ids".to_owned(), json!(ids));
        }
        return Ok(Some(ok(chat
            .call(session_id, "messages", Value::Object(params))
            .await?)?));
    }
    if path == "/search" && *method == Method::GET {
        let mut params = Map::new();
        let words = str_query(query.get("q"), 200)?;
        params.insert("query".to_owned(), json!(words));
        if let Some(id) = query.get("threadId").filter(|v| !v.is_empty()) {
            params.insert("threadId".to_owned(), json!(id));
        }
        return Ok(Some(ok(chat
            .call(session_id, "search", Value::Object(params))
            .await?)?));
    }
    if path == "/chats" && *method == Method::POST {
        let v = input(body, headers, &["accountId", "phone", "user"]).await?;
        let account_id = str_req(v.get("accountId"), 64)?;
        let phone = str_opt(v.get("phone"), 40)?;
        let user = str_opt(v.get("user"), 25)?;
        let value = chat
            .open_chat(session_id, &account_id, phone.as_deref(), user.as_deref())
            .await?;
        return Ok(Some(json_response(&value, StatusCode::CREATED)));
    }
    if path == "/voice/join" && *method == Method::POST {
        let v = input(body, headers, &["threadId", "muted", "deafened", "start"]).await?;
        let thread_id = str_req(v.get("threadId"), 300)?;
        let muted = v.get("muted") == Some(&Value::Bool(true));
        let deafened = v.get("deafened") == Some(&Value::Bool(true));
        let start = v.get("start") == Some(&Value::Bool(true));
        return Ok(Some(ok(chat
            .voice_join(session_id, &thread_id, muted, deafened, start)
            .await?)?));
    }
    if path == "/calls/decline" && *method == Method::POST {
        let v = input(body, headers, &["accountId", "id"]).await?;
        let account_id = str_req(v.get("accountId"), 64)?;
        let id = str_req(v.get("id"), 120)?;
        return Ok(Some(ok(chat
            .decline(session_id, &account_id, &id)
            .await?)?));
    }
    if path == "/voice/leave" && *method == Method::POST {
        let v = input(body, headers, &["accountId"]).await?;
        let account_id = str_req(v.get("accountId"), 64)?;
        return Ok(Some(ok(chat.voice_leave(session_id, &account_id).await?)?));
    }
    if path == "/voice/set" && *method == Method::POST {
        let v = input(body, headers, &["accountId", "muted", "deafened"]).await?;
        let muted = v
            .get("muted")
            .and_then(Value::as_bool)
            .ok_or_else(AppError::invalid)?;
        let deafened = v
            .get("deafened")
            .and_then(Value::as_bool)
            .ok_or_else(AppError::invalid)?;
        let account_id = str_req(v.get("accountId"), 64)?;
        return Ok(Some(ok(chat
            .voice_set(session_id, &account_id, muted, deafened)
            .await?)?));
    }
    if path == "/voice/watch" && *method == Method::POST {
        let v = input(body, headers, &["accountId", "userId", "screen", "on"]).await?;
        let account_id = str_req(v.get("accountId"), 64)?;
        let user_id = str_req(v.get("userId"), 25)?;
        let screen = v.get("screen") == Some(&Value::Bool(true));
        let on = v
            .get("on")
            .and_then(Value::as_bool)
            .ok_or_else(AppError::invalid)?;
        return Ok(Some(ok(chat
            .voice_watch(session_id, &account_id, &user_id, screen, on)
            .await?)?));
    }
    if path == "/voice/code" && *method == Method::GET {
        let account_id = str_query(query.get("accountId"), 64)?;
        return Ok(Some(ok(chat.voice_code(session_id, &account_id).await?)?));
    }
    if path == "/servers" && *method == Method::GET {
        let account_id = str_query(query.get("accountId"), 64)?;
        return Ok(Some(ok(chat.servers(session_id, &account_id).await?)?));
    }
    if path == "/friends" && *method == Method::GET {
        let account_id = str_query(query.get("accountId"), 64)?;
        return Ok(Some(ok(chat.friends(session_id, &account_id).await?)?));
    }
    if path == "/look" && *method == Method::GET {
        let mut ask = Map::new();
        for (key, max) in [
            ("what", 40),
            ("accountId", 64),
            ("threadId", 300),
            ("server", 25),
            ("user", 120),
            ("text", 500),
        ] {
            ask.insert(key.to_owned(), json!(str_query(query.get(key), max)?));
        }
        if let Some(offset) = query.get("offset").and_then(|n| n.parse::<u32>().ok()) {
            ask.insert("offset".to_owned(), json!(offset));
        }
        return Ok(Some(ok(chat.look(session_id, &ask).await?)?));
    }
    if path == "/manage" && *method == Method::POST {
        let ask = input(
            body,
            headers,
            &[
                "accountId",
                "threadId",
                "action",
                "chat",
                "server",
                "user",
                "message",
                "name",
                "text",
                "people",
                "seconds",
                "on",
                "notify",
            ],
        )
        .await?;
        return Ok(Some(ok(chat.manage(session_id, &ask).await?)?));
    }
    if path == "/catchUp" && *method == Method::POST {
        let v = input(body, headers, &["threadId"]).await?;
        let thread_id = str_req(v.get("threadId"), 300)?;
        return Ok(Some(ok(chat.catch_up(session_id, &thread_id).await?)?));
    }
    if path == "/media" && (*method == Method::GET || *method == Method::HEAD) {
        let thread_id = str_query(query.get("threadId"), 300)?;
        let message_id = str_query(query.get("messageId"), 128)?;
        let attachment = query.get("download").map(String::as_str) == Some("1");
        let index = file_index(query.get("index").and_then(|s| s.parse().ok()));
        return Ok(Some(
            chat.serve_media(
                method,
                headers,
                session_id,
                &thread_id,
                &message_id,
                index,
                attachment,
            )
            .await?,
        ));
    }
    if path == "/save" && *method == Method::POST {
        let v = input(
            body,
            headers,
            &["threadId", "messageId", "index", "folderId"],
        )
        .await?;
        let thread_id = str_req(v.get("threadId"), 300)?;
        let message_id = str_req(v.get("messageId"), 128)?;
        let folder_id = str_default(v.get("folderId"), 100)?;
        let index = file_index(v.get("index").and_then(Value::as_u64));
        let value = chat
            .save_media(session_id, &thread_id, &message_id, index, &folder_id)
            .await?;
        return Ok(Some(json_response(&value, StatusCode::CREATED)));
    }
    if path == "/picture" && (*method == Method::GET || *method == Method::HEAD) {
        if query.values().any(|v| v.len() > 4096) {
            return Err(AppError::invalid());
        }
        return Ok(Some(
            chat.picture(method, headers, session_id, query).await?,
        ));
    }
    if path == "/preview" && *method == Method::GET {
        let url = str_query(query.get("url"), 2000)?;
        if !url.starts_with("https://") && !url.starts_with("http://") {
            return Err(AppError::invalid());
        }
        return Ok(Some(ok(chat.preview(session_id, &url).await?)?));
    }
    if matches!(path, "/mentionable" | "/expressions" | "/gifs") && *method == Method::GET {
        let thread_id = str_query(query.get("threadId"), 300)?;
        let q = str_query(query.get("q"), 100)?;
        let value = match path {
            "/mentionable" => chat.mentionable(session_id, &thread_id, &q).await?,
            "/expressions" => chat.expressions(session_id, &thread_id).await?,
            _ => chat.gifs(session_id, &thread_id, &q).await?,
        };
        return Ok(Some(ok(value)?));
    }
    if path == "/marked" && *method == Method::GET {
        let mut params = Map::new();
        for key in ["threadId", "accountId"] {
            if let Some(id) = query.get(key).filter(|v| !v.is_empty()) {
                params.insert(key.to_owned(), json!(id));
                break;
            }
        }
        return Ok(Some(ok(chat
            .call(session_id, "marked", Value::Object(params))
            .await?)?));
    }
    if path == "/mark" && *method == Method::POST {
        let v = input(
            body,
            headers,
            &["threadId", "messageId", "mark", "on", "seconds"],
        )
        .await?;
        let mark = str_req(v.get("mark"), 10)?;
        let on = v
            .get("on")
            .and_then(Value::as_bool)
            .ok_or_else(AppError::invalid)?;
        // How long WhatsApp keeps a pin: a day, a week or 30 days.
        let seconds = match v.get("seconds") {
            None => 604_800,
            Some(n) => n
                .as_u64()
                .filter(|n| [86_400, 604_800, 2_592_000].contains(n))
                .ok_or_else(AppError::invalid)?,
        };
        if !["star", "pin"].contains(&mark.as_str()) {
            return Err(AppError::invalid());
        }
        let thread_id = str_req(v.get("threadId"), 300)?;
        let message_id = str_req(v.get("messageId"), 128)?;
        return Ok(Some(ok(chat
            .mark(session_id, &thread_id, &message_id, &mark, on, seconds)
            .await?)?));
    }
    if path == "/vote" && *method == Method::POST {
        let v = input(body, headers, &["threadId", "messageId", "ids"]).await?;
        let thread_id = str_req(v.get("threadId"), 300)?;
        let message_id = str_req(v.get("messageId"), 128)?;
        let ids = strings(v.get("ids"), 20, 64)?;
        return Ok(Some(ok(chat
            .vote(session_id, &thread_id, &message_id, &ids)
            .await?)?));
    }
    if path == "/forward" && *method == Method::POST {
        let v = input(body, headers, &["threadId", "messageId", "chats"]).await?;
        let thread_id = str_req(v.get("threadId"), 300)?;
        let message_id = str_req(v.get("messageId"), 128)?;
        let chats = strings(v.get("chats"), 5, 300)?;
        let value = chat
            .forward(session_id, &thread_id, &message_id, &chats)
            .await?;
        return Ok(Some(json_response(&value, StatusCode::CREATED)));
    }
    if path == "/react" && *method == Method::POST {
        let v = input(body, headers, &["threadId", "messageId", "emoji", "remove"]).await?;
        let thread_id = str_req(v.get("threadId"), 300)?;
        let message_id = str_req(v.get("messageId"), 128)?;
        let emoji = str_default(v.get("emoji"), 120)?;
        let remove = v.get("remove") == Some(&Value::Bool(true));
        return Ok(Some(ok(chat
            .act(
                session_id,
                &thread_id,
                &message_id,
                "react",
                Some(emoji),
                None,
                Value::Null,
                remove,
            )
            .await?)?));
    }
    if path == "/edit" && *method == Method::POST {
        let v = input(body, headers, &["threadId", "messageId", "text", "refs"]).await?;
        let text = str_req(v.get("text"), CHAT_LIMIT_TEXT)?;
        let thread_id = str_req(v.get("threadId"), 300)?;
        let message_id = str_req(v.get("messageId"), 128)?;
        return Ok(Some(ok(chat
            .act(
                session_id,
                &thread_id,
                &message_id,
                "edit",
                None,
                Some(text),
                v.get("refs").cloned().unwrap_or(json!([])),
                false,
            )
            .await?)?));
    }
    if path == "/revoke" && *method == Method::POST {
        let v = input(body, headers, &["threadId", "messageId"]).await?;
        let thread_id = str_req(v.get("threadId"), 300)?;
        let message_id = str_req(v.get("messageId"), 128)?;
        return Ok(Some(ok(chat
            .act(
                session_id,
                &thread_id,
                &message_id,
                "revoke",
                None,
                None,
                Value::Null,
                false,
            )
            .await?)?));
    }
    if path == "/deleteForMe" && *method == Method::POST {
        let v = input(body, headers, &["threadId", "messageId"]).await?;
        let thread_id = str_req(v.get("threadId"), 300)?;
        let message_id = str_req(v.get("messageId"), 128)?;
        return Ok(Some(ok(chat
            .call(
                session_id,
                "deleteForMe",
                json!({ "threadId": thread_id, "messageId": message_id }),
            )
            .await?)?));
    }
    if path == "/chatSetting" && *method == Method::POST {
        let v = input(
            body,
            headers,
            &["threadId", "pinned", "archived", "mutedUntil"],
        )
        .await?;
        let (mut pinned, mut archived, mut muted_until) = (None, None, None);
        if let Some(b) = v.get("pinned").and_then(Value::as_bool) {
            pinned = Some(b);
        } else if let Some(b) = v.get("archived").and_then(Value::as_bool) {
            archived = Some(b);
        } else if let Some(n) = v.get("mutedUntil").and_then(Value::as_f64)
            && n.is_finite()
            && n.fract() == 0.0
            && (-1.0..=9_007_199_254_740_991.0).contains(&n)
        {
            muted_until = Some(n as i64);
        } else {
            return Err(AppError::invalid());
        }
        let thread_id = str_req(v.get("threadId"), 300)?;
        return Ok(Some(ok(chat
            .chat_setting(session_id, &thread_id, pinned, archived, muted_until)
            .await?)?));
    }
    if path == "/info" && *method == Method::GET {
        let thread_id = str_query(query.get("threadId"), 300)?;
        return Ok(Some(ok(chat.info(session_id, &thread_id).await?)?));
    }
    if path == "/history" && *method == Method::POST {
        let v = input(body, headers, &["threadId"]).await?;
        let thread_id = str_req(v.get("threadId"), 300)?;
        return Ok(Some(ok(chat
            .request_history(session_id, &thread_id)
            .await?)?));
    }
    if path == "/contacts" && *method == Method::GET {
        let account_id = query.get("accountId").map(String::as_str).unwrap_or("");
        let q = query.get("q").map(String::as_str).unwrap_or("");
        return Ok(Some(ok(chat
            .call(
                session_id,
                "contactSearch",
                json!({ "accountId": account_id, "q": q }),
            )
            .await?)?));
    }
    if path == "/read" && *method == Method::POST {
        let v = input(body, headers, &["threadId"]).await?;
        let thread_id = str_req(v.get("threadId"), 300)?;
        return Ok(Some(ok(chat.mark_read(session_id, &thread_id).await?)?));
    }
    if path == "/uploads" && *method == Method::POST {
        let name = str_query(query.get("name"), 200)?;
        let mime = str_query(query.get("type"), 150)?;
        let wish = str_query(query.get("as"), 20)?;
        let size = headers
            .get(axum::http::header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse().ok())
            .ok_or_else(AppError::invalid)?;
        let value = chat
            .files()
            .upload(session_id, &name, &mime, &wish, size, body)
            .await?;
        return Ok(Some(json_response(&value, StatusCode::CREATED)));
    }
    if path == "/uploads/fromFiles" && *method == Method::POST {
        let v = input(body, headers, &["fileId", "as"]).await?;
        let file_id = str_req(v.get("fileId"), 100)?;
        let wish = str_default(v.get("as"), 20)?;
        let value = chat
            .files()
            .upload_from_files(session_id, &file_id, &wish)
            .await?;
        return Ok(Some(json_response(&value, StatusCode::CREATED)));
    }
    if path == "/send" && *method == Method::POST {
        let v = input(
            body,
            headers,
            &[
                "threadId", "text", "quotedId", "uploads", "refs", "card", "poll", "place",
                "people", "sticker",
            ],
        )
        .await?;
        let text = str_default(v.get("text"), CHAT_LIMIT_TEXT)?;
        let uploads = match v.get("uploads") {
            None => Vec::new(),
            ids => strings(ids, 10, 64)?,
        };
        let thread_id = str_req(v.get("threadId"), 300)?;
        let mut draft = Draft {
            text,
            quoted_id: str_opt(v.get("quotedId"), 128)?,
            files: chat.files().uploads().find(session_id, &uploads)?,
            ..Default::default()
        };
        if let Some(sticker) = v.get("sticker") {
            if let Some(from) = sticker["messageId"].as_str() {
                let from = (str_req(sticker.get("threadId"), 300)?, from.to_owned());
                let value = chat
                    .send_sticker(session_id, &thread_id, (&from.0, &from.1), draft.quoted_id)
                    .await?;
                return Ok(Some(json_response(&value, StatusCode::CREATED)));
            }
            // One of a Discord server's stickers, by its ID.
            draft.kind = "sticker".into();
            draft.text = str_default(sticker.get("name"), 200)?;
            draft
                .details
                .insert("sticker".into(), json!(str_req(sticker.get("id"), 25)?));
        }
        if let Some(poll) = v.get("poll") {
            draft.kind = "poll".into();
            draft
                .details
                .insert("poll".into(), valid_poll(&draft.text, poll)?);
        }
        for (key, kind) in [("place", "location"), ("people", "contact")] {
            if let Some(value) = v.get(key) {
                draft.kind = kind.into();
                draft.details.insert(key.into(), value.clone());
            }
        }
        if let Some(people) = v.get("people").and_then(Value::as_array) {
            draft.text = match people.as_slice() {
                [one] => str_default(one.get("name"), 200)?,
                many => format!("{} contacts", many.len()),
            };
        }
        if let Some(refs) = v.get("refs").filter(|r| r.is_array()) {
            draft.details.insert("refs".into(), refs.clone());
        }
        if draft.text.trim().is_empty() && uploads.is_empty() && draft.kind.is_empty() {
            return Err(AppError::with(
                "invalidInput",
                400,
                "Write a message first.",
            ));
        }
        // Discord makes its own previews.
        if let Some(address) = str_opt(v.get("card"), 2000)?
            && uploads.is_empty()
            && draft.kind.is_empty()
            && let Some(card) = chat.card_for(session_id, &thread_id, &address).await?
        {
            draft.details.insert("cards".into(), json!([card]));
        }
        let value = chat.send(session_id, &thread_id, draft).await?;
        chat.files().uploads().forget(session_id, &uploads);
        return Ok(Some(json_response(&value, StatusCode::CREATED)));
    }
    if path == "/retry" && *method == Method::POST {
        let v = input(body, headers, &["threadId", "messageId"]).await?;
        let thread_id = str_req(v.get("threadId"), 300)?;
        let message_id = str_req(v.get("messageId"), 128)?;
        return Ok(Some(ok(chat
            .retry(session_id, &thread_id, &message_id)
            .await?)?));
    }
    if path == "/discard" && *method == Method::POST {
        let v = input(body, headers, &["threadId", "messageId"]).await?;
        let thread_id = str_req(v.get("threadId"), 300)?;
        let message_id = str_req(v.get("messageId"), 128)?;
        return Ok(Some(ok(chat
            .call(
                session_id,
                "deleteFailed",
                json!({ "threadId": thread_id, "messageId": message_id }),
            )
            .await?)?));
    }
    if path == "/accounts/link" && *method == Method::POST {
        let v = input(body, headers, &["name", "phone", "accountId", "platform"]).await?;
        let phone = str_opt(v.get("phone"), 40)?;
        if let Some(ref p) = phone
            && !valid_link_phone(p)
        {
            return Err(AppError::with(
                "invalidInput",
                400,
                "Enter the full number with its country code.",
            ));
        }
        let platform = match v.get("platform") {
            None => None,
            Some(Value::String(s)) if s == "whatsapp" || s == "discord" => Some(s.as_str()),
            _ => return Err(AppError::invalid()),
        };
        let name = str_opt(v.get("name"), CHAT_LIMIT_NAME)?;
        let account_id = str_opt(v.get("accountId"), 64)?;
        let value = chat
            .link(
                session_id,
                name.as_deref(),
                phone.as_deref(),
                account_id.as_deref(),
                platform,
            )
            .await?;
        return Ok(Some(json_response(&value, StatusCode::CREATED)));
    }

    if let Some(rest) = path.strip_prefix("/accounts/") {
        let (id, suffix) = match rest.find('/') {
            Some(idx) => (&rest[..idx], &rest[idx..]),
            None => (rest, ""),
        };
        if is_account_id(id) && matches!(suffix, "" | "/link" | "/unlink") {
            if suffix == "/link" && *method == Method::GET {
                return Ok(Some(ok(chat.link_state(session_id, id).await?)?));
            }
            if suffix == "/link" && *method == Method::DELETE {
                return Ok(Some(ok(chat.cancel_link(session_id, id).await?)?));
            }
            if suffix == "/unlink" && *method == Method::POST {
                return Ok(Some(ok(chat.unlink(session_id, id).await?)?));
            }
            if suffix.is_empty() && *method == Method::PATCH {
                let v = input(body, headers, &["name"]).await?;
                let name = str_req(v.get("name"), CHAT_LIMIT_NAME)?;
                return Ok(Some(ok(chat
                    .call(
                        session_id,
                        "rename",
                        json!({ "accountId": id, "name": name }),
                    )
                    .await?)?));
            }
            if suffix.is_empty() && *method == Method::DELETE {
                return Ok(Some(ok(chat.remove(session_id, id).await?)?));
            }
        }
    }

    Ok(None)
}
