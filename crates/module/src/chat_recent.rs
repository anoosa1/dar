//! What changed in Chat lately, so that a page or an app reads only that again, and which new
//! messages the user should hear about. Chat's rows are written through here, so that nothing
//! changes without being told.

use std::collections::HashMap;

use serde_json::{Value, json};
use spacetimedb::{ReducerContext, Table};

use crate::chat::{ContactNames, expose_thread, quiet};
use crate::chat_details as details;
use crate::now;
use crate::tables::*;

/// How many changes are kept for each user. Whoever missed more reads everything again.
const KEPT: usize = 20_000;
const CHANGES: usize = 5_000;
/// Arriving messages older than this are told as "older messages of this chat".
const OLD: f64 = 7.0 * 24.0 * 3600.0 * 1000.0;
/// Nobody wants to hear about messages that waited longer than this for Dar.
const NEWS: f64 = 12.0 * 3600.0 * 1000.0;

fn feed(user_id: &str, revision: u32) -> String {
    format!("{user_id}/{revision:010}")
}

fn revision_of(feed_key: &str) -> u32 {
    let last = feed_key.rsplit('/').next().unwrap_or_default();
    last.parse().unwrap_or_default()
}

fn rows_of(ctx: &ReducerContext, user_id: &str) -> impl Iterator<Item = ChatRecent> {
    let range = crate::prefix(user_id);
    ctx.db
        .chat_recent()
        .feed_key()
        .filter(crate::bounds(&range))
        .collect::<Vec<_>>()
        .into_iter()
}

/// Changes up to this revision are not known, or no longer.
pub fn start_at(ctx: &ReducerContext, user_id: &str, revision: u32) {
    write(
        ctx,
        user_id.to_owned(),
        format!("from/{user_id}/{revision:010}"),
    );
}

fn write(ctx: &ReducerContext, id: String, feed_key: String) {
    ctx.db.chat_recent().id().delete(id.clone());
    ctx.db.chat_recent().insert(ChatRecent { id, feed_key });
}

/// Says that an account, a chat (`account/chat`), a message (`account/chat/message`) or older
/// messages of a chat (`account/chat/*`) are different with the user's next revision.
pub fn note(ctx: &ReducerContext, what: &str) {
    let account = what.split('/').next().unwrap_or_default().to_owned();
    let Some(account) = ctx.db.chat_accounts().id().find(account) else {
        return;
    };
    let user = account.owner_id;
    let revision = ctx.db.chat_changes().user_id().find(user.clone());
    let next = revision.map_or(0, |r| r.revision).wrapping_add(1);
    write(ctx, what.to_owned(), feed(&user, next));
}

pub struct Messages<'a>(&'a ReducerContext);
pub struct Threads<'a>(&'a ReducerContext);
pub struct Media<'a>(&'a ReducerContext);

pub fn messages(ctx: &ReducerContext) -> Messages<'_> {
    Messages(ctx)
}
pub fn threads(ctx: &ReducerContext) -> Threads<'_> {
    Threads(ctx)
}
pub fn media(ctx: &ReducerContext) -> Media<'_> {
    Media(ctx)
}

impl Messages<'_> {
    pub fn insert(&self, row: ChatMessage) {
        if row.at < now(self.0) - OLD {
            let chat = row.id.rsplit_once('/').map_or("", |(chat, _)| chat);
            note(self.0, &format!("{chat}/*"));
        } else {
            note(self.0, &row.id);
        }
        self.0.db.chat_messages().insert(row);
    }
    pub fn update(&self, row: ChatMessage) {
        note(self.0, &row.id);
        self.0.db.chat_messages().id().update(row);
    }
    pub fn delete(&self, id: String) {
        note(self.0, &id);
        self.0.db.chat_messages().id().delete(id);
    }
}

impl Threads<'_> {
    pub fn insert(&self, row: ChatThread) {
        note(self.0, &row.id);
        self.0.db.chat_threads().insert(row);
    }
    pub fn update(&self, row: ChatThread) {
        note(self.0, &row.id);
        self.0.db.chat_threads().id().update(row);
    }
}

impl Media<'_> {
    /// A file's row has the ID of its message, with `#` and its place after the first.
    pub fn update(&self, row: ChatMedia) {
        note(self.0, row.id.split('#').next().unwrap_or_default());
        self.0.db.chat_media().id().update(row);
    }
}

/// What changed after a revision, or that there is no telling any more.
pub fn changes(ctx: &ReducerContext, user_id: &str, after: Option<u32>) -> Value {
    let row = ctx.db.chat_changes().user_id().find(user_id.to_owned());
    let revision = row.map_or(0, |r| r.revision);
    let start = ctx.db.chat_recent().id().find(user_id.to_owned());
    let start = start.map_or(0, |r| revision_of(&r.feed_key));
    let reset = json!({ "revision": revision, "reset": true, "accounts": [], "chats": [] });
    let Some(after) = after.filter(|n| (start..=revision).contains(n)) else {
        return reset;
    };
    let range = (
        std::ops::Bound::Excluded(feed(user_id, after)),
        std::ops::Bound::Included(feed(user_id, revision)),
    );
    let mut accounts: Vec<String> = Vec::new();
    let mut chats: Vec<(String, bool, Vec<String>)> = Vec::new();
    let mut place: HashMap<String, usize> = HashMap::new();
    let rows = ctx.db.chat_recent().feed_key();
    for (n, row) in rows.filter(crate::bounds(&range)).enumerate() {
        if n >= CHANGES {
            return reset;
        }
        let mut parts = row.id.splitn(3, '/');
        let account = parts.next().unwrap_or_default();
        let Some(chat) = parts.next() else {
            accounts.push(account.to_owned());
            continue;
        };
        let thread = format!("{account}/{chat}");
        let at = *place.entry(thread.clone()).or_insert_with(|| {
            chats.push((thread, false, Vec::new()));
            chats.len() - 1
        });
        match parts.next() {
            Some("*") => chats[at].1 = true,
            Some(message) => chats[at].2.push(message.to_owned()),
            None => {}
        }
    }
    let chats: Vec<Value> = chats
        .into_iter()
        .map(|(thread, older, messages)| {
            json!({ "threadId": thread, "older": older, "messages": messages })
        })
        .collect();
    json!({ "revision": revision, "reset": false, "accounts": accounts, "chats": chats })
}

/// Forgets the oldest changes of users with many, and remembers where the rest starts.
pub fn trim(ctx: &ReducerContext) {
    let mut count: HashMap<String, usize> = HashMap::new();
    let user = |key: &str| key.rsplit_once('/').map(|(u, _)| u.to_owned());
    for row in ctx.db.chat_recent().iter() {
        *count
            .entry(user(&row.feed_key).unwrap_or_default())
            .or_default() += 1;
    }
    for (user, count) in count.into_iter().filter(|(_, n)| *n > KEPT) {
        let old: Vec<ChatRecent> = rows_of(ctx, &user).take(count - KEPT).collect();
        let Some(last) = old.last().map(|r| revision_of(&r.feed_key)) else {
            continue;
        };
        for row in old {
            ctx.db.chat_recent().id().delete(row.id);
        }
        start_at(ctx, &user, last);
    }
}

/// Forgets everything told about an account; only that it is different stays.
pub fn forget_account(ctx: &ReducerContext, user_id: &str, account_id: &str) {
    for row in rows_of(ctx, user_id).filter(|r| r.id.starts_with(account_id)) {
        ctx.db.chat_recent().id().delete(row.id);
    }
    note(ctx, account_id);
}

pub fn forget_user(ctx: &ReducerContext, user_id: &str) {
    for row in rows_of(ctx, user_id) {
        ctx.db.chat_recent().id().delete(row.id);
    }
    ctx.db.chat_recent().id().delete(user_id.to_owned());
    ctx.db.chat_changes().user_id().delete(user_id.to_owned());
}

fn body_of(m: &ChatMessage) -> String {
    let text = m.text.trim();
    let what = match m.kind.as_str() {
        "image" => "Photo",
        "video" => "Video",
        "voice" => "Voice message",
        "audio" => "Audio",
        "document" => "Document",
        "sticker" => "Sticker",
        "poll" => "Poll",
        "location" => "Location",
        "contact" => "Contact",
        _ => "",
    };
    let file = Some(m.file_name.trim()).filter(|_| m.kind == "document");
    let text = Some(text).filter(|t| !t.is_empty()).or(file);
    let text = match text.unwrap_or_default() {
        "" if what.is_empty() => details::title(&m.details),
        "" => what.to_owned(),
        text if what.is_empty() => text.to_owned(),
        text => format!("{what} · {text}"),
    };
    text.chars().take(300).collect()
}

/// The chats among those with new messages that the user should hear about, with the newest
/// message of each. `fresh` has the rows of a chat and a message, and whether it calls the user.
pub fn notices(
    ctx: &ReducerContext,
    account: &ChatAccount,
    fresh: &[(String, String, bool)],
) -> Vec<Value> {
    let at = now(ctx);
    let mut told: Vec<Value> = Vec::new();
    let mut seen: Vec<&str> = Vec::new();
    let names = ContactNames::new(ctx, &account.owner_id, &account.jid);
    for (thread, message, _) in fresh.iter().rev().filter(|(thread, _, called)| {
        // Of a server's channels only what calls the user is worth a notification.
        *called
            || !ctx
                .db
                .chat_threads()
                .id()
                .find(thread.clone())
                .is_some_and(|t| !t.server_id.is_empty())
    }) {
        if seen.contains(&thread.as_str()) {
            continue;
        }
        seen.push(thread);
        let Some(t) = ctx.db.chat_threads().id().find(thread.clone()) else {
            continue;
        };
        let Some(m) = ctx.db.chat_messages().id().find(message.clone()) else {
            continue;
        };
        if t.archived || t.unread == 0 || quiet(t.muted_until, at) || m.deleted || m.at < at - NEWS
        {
            continue;
        }
        let mut title = expose_thread(&t, Some(&names))["name"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        if !t.server_id.is_empty() {
            let server = format!("{}/{}", account.id, t.server_id);
            let Some(server) = ctx.db.chat_servers().id().find(server) else {
                continue;
            };
            if quiet(server.muted_until, at) {
                continue;
            }
            title = format!("#{title} · {}", server.name);
        }
        let body = body_of(&m);
        let body = if t.kind == "direct" {
            body
        } else {
            let known = names.find(&m.sender);
            let name = known.as_ref().and_then(|c| c["name"].as_str());
            match name.unwrap_or(&m.sender_name) {
                "" => body,
                name => format!("{name}: {body}"),
            }
        };
        told.push(json!({ "threadId": t.id, "messageId": m.message_id, "title": title, "body": body, "unread": t.unread }));
    }
    told
}
