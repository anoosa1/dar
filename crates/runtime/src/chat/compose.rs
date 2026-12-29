//! Everything Dar writes in a chat: texts with mentions and link previews, files, polls, places,
//! contacts and stickers, messages passed on, and marks and votes on messages that are there.

use std::time::{Duration, Instant};

use axum::http::{HeaderMap, Method};
use axum::response::Response;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::error::{AppError, Result};

use super::CHAT_LIMIT_DISCORD_TEXT;
use super::outgoing::{FILES_PER_MESSAGE, Upload, split};
use super::pictures::gif_host;
use super::runtime::{ChatRuntime, account_of, discord_nonce, whatsapp_message_id};

/// WhatsApp lets a message be passed on to this many chats at once.
const FORWARD_CHATS: usize = 5;
const PEOPLE_AGE: Duration = Duration::from_secs(60);
const ACT: Duration = Duration::from_secs(45);

/// A message to send, before it is split into what the platform takes.
#[derive(Default)]
pub(crate) struct Draft {
    pub text: String,
    pub quoted_id: Option<String>,
    pub files: Vec<Upload>,
    /// Empty for a text or files; otherwise poll, location, contact or sticker.
    pub kind: String,
    pub details: Map<String, Value>,
}

fn invalid(message: &str) -> AppError {
    AppError::with("invalidInput", 400, message)
}

/// The text that stands for a place or contacts where the platform has no such message.
fn in_words(kind: &str, text: &str, details: &Map<String, Value>) -> String {
    let mut lines: Vec<String> = Vec::new();
    if kind == "location"
        && let Some(place) = details.get("place")
    {
        lines.extend([text.to_owned()]);
        lines.push(place["address"].as_str().unwrap_or_default().to_owned());
        let (lat, lon) = (&place["lat"], &place["lon"]);
        lines.push(format!(
            "https://www.openstreetmap.org/?mlat={lat}&mlon={lon}#map=16/{lat}/{lon}"
        ));
    }
    for person in details
        .get("people")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let phones: Vec<&str> = person["phones"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        lines.push(
            format!(
                "{} {}",
                person["name"].as_str().unwrap_or_default(),
                phones.join(", ")
            )
            .trim()
            .to_owned(),
        );
    }
    lines.retain(|l| !l.is_empty());
    lines.join("\n")
}

/// Answers get the IDs their votes will have: a hash on WhatsApp, their place on Discord.
fn number_answers(platform: &str, details: &mut Map<String, Value>) {
    let options = details
        .get_mut("poll")
        .and_then(|p| p["options"].as_array_mut());
    for (i, option) in options.into_iter().flatten().enumerate() {
        let text = option["text"].as_str().unwrap_or_default();
        let id = if platform == "discord" {
            (i + 1).to_string()
        } else {
            Sha256::digest(text.as_bytes())[..12]
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect()
        };
        *option = json!({ "id": id, "text": text });
    }
}

impl ChatRuntime {
    /// Stores a message in as many parts as the platform needs and sends them in order.
    pub(crate) async fn send(
        &self,
        session_id: &str,
        thread_id: &str,
        draft: Draft,
    ) -> Result<Value> {
        let platform = self.platform_of(session_id, &account_of(thread_id)).await?;
        let Draft {
            mut text,
            quoted_id,
            files,
            mut kind,
            mut details,
        } = draft;
        if files.len() > FILES_PER_MESSAGE {
            return Err(invalid("Send up to 10 files at a time."));
        }
        let private = match &quoted_id {
            Some(id) if thread_id.ends_with("/status@broadcast") => {
                Some(self.author_chat(session_id, thread_id, id).await?)
            }
            _ => None,
        };
        let thread_id = private.as_deref().unwrap_or(thread_id);
        if platform == "discord" && (kind == "location" || kind == "contact") {
            text = in_words(&kind, &text, &details);
            kind.clear();
            details.remove("place");
            details.remove("people");
        }
        if platform == "discord" && text.chars().count() > CHAT_LIMIT_DISCORD_TEXT {
            return Err(invalid("Discord messages can be up to 4,000 characters."));
        }
        number_answers(&platform, &mut details);
        // Every part is stored before the first goes out, so none is lost on the way.
        let slow = !files.is_empty();
        let mut targets = Vec::new();
        for (i, (text, files)) in split(&platform, &text, files).into_iter().enumerate() {
            let message_id = if platform == "discord" {
                discord_nonce()
            } else {
                whatsapp_message_id()
            };
            let mut params = Map::new();
            params.insert("threadId".to_owned(), json!(thread_id));
            params.insert("messageId".to_owned(), json!(message_id));
            params.insert("text".to_owned(), json!(text));
            if let Some(q) = quoted_id.as_ref().filter(|_| i == 0) {
                params.insert("quotedId".to_owned(), json!(q));
            }
            if !kind.is_empty() {
                params.insert("kind".to_owned(), json!(kind));
            }
            let mut told = details.clone();
            if text.is_empty() {
                told.remove("refs");
            }
            if !told.is_empty() {
                params.insert("details".to_owned(), Value::Object(told));
            }
            if !files.is_empty() {
                let files: Vec<Value> = files.iter().map(|f| f.file()).collect();
                params.insert("files".to_owned(), json!(files));
            }
            targets.push(
                self.call(session_id, "prepareSend", Value::Object(params))
                    .await?,
            );
        }
        if slow {
            Ok(self.deliver_later(thread_id, targets))
        } else {
            self.deliver(thread_id, targets.swap_remove(0)).await
        }
    }

    /// The direct chat with whom a status update is from: answers to it go there.
    async fn author_chat(&self, session_id: &str, status: &str, id: &str) -> Result<String> {
        let target = self.target(session_id, status, id).await?;
        let author = target["sender"].as_str().unwrap_or_default();
        if target["fromMe"] == true {
            return Err(invalid("This status update is yours."));
        }
        let Some(phone) = author.strip_suffix("@s.whatsapp.net") else {
            // Someone whose number WhatsApp hides: only a chat that is there already.
            let wish = json!({ "accountId": target["accountId"], "chat": author });
            let chat = self.call(session_id, "find", wish).await?;
            return Ok(super::value_to_string(chat.get("id")));
        };
        let wish = json!({ "accountId": target["accountId"], "phone": phone });
        let chat = self.call(session_id, "openDirect", wish).await?;
        Ok(super::value_to_string(chat.get("id")))
    }

    async fn target(&self, session_id: &str, thread_id: &str, message_id: &str) -> Result<Value> {
        let target = self
            .call(
                session_id,
                "target",
                json!({ "threadId": thread_id, "messageId": message_id }),
            )
            .await?;
        if target["deleted"] == true {
            return Err(AppError::with("conflict", 409, "This message was deleted."));
        }
        Ok(target)
    }

    /// The files of a message that is there already, for sending them again.
    async fn files_again(
        &self,
        session_id: &str,
        thread_id: &str,
        message_id: &str,
        count: usize,
    ) -> Result<Vec<Upload>> {
        let mut files = Vec::with_capacity(count);
        for index in 0..count {
            files.push(
                self.files()
                    .again(session_id, thread_id, message_id, index)
                    .await?,
            );
        }
        Ok(files)
    }

    /// Sends a sticker someone sent before once more.
    pub(crate) async fn send_sticker(
        &self,
        session_id: &str,
        thread_id: &str,
        from: (&str, &str),
        quoted_id: Option<String>,
    ) -> Result<Value> {
        let target = self.target(session_id, from.0, from.1).await?;
        if target["kind"] != "sticker" {
            return Err(AppError::invalid());
        }
        let files = self.files_again(session_id, from.0, from.1, 1).await?;
        let draft = Draft {
            quoted_id,
            files,
            ..Default::default()
        };
        self.send(session_id, thread_id, draft).await
    }

    /// Passes a message on to other chats, of either platform.
    pub(crate) async fn forward(
        &self,
        session_id: &str,
        thread_id: &str,
        message_id: &str,
        chats: &[String],
    ) -> Result<Value> {
        if chats.is_empty() || chats.len() > FORWARD_CHATS {
            return Err(invalid("Choose up to 5 chats."));
        }
        let source = self.target(session_id, thread_id, message_id).await?;
        let kind = source["kind"].as_str().unwrap_or_default();
        let from = source["platform"].as_str().unwrap_or("whatsapp");
        let count = source["files"].as_array().map_or(0, Vec::len);
        let text = source["text"].as_str().unwrap_or_default();
        if kind == "unsupported" || count == 0 && text.is_empty() && kind == "text" {
            return Err(invalid("This kind of message can't be forwarded."));
        }
        let mut sent = Vec::new();
        for chat in chats {
            let platform = self.platform_of(session_id, &account_of(chat)).await?;
            let mut details = source["details"].as_object().cloned().unwrap_or_default();
            for only_there in ["forward", "sticker"] {
                details.remove(only_there);
            }
            let before = details.remove("forwarded").and_then(|n| n.as_u64());
            let mut draft = Draft {
                text: text.to_owned(),
                ..Default::default()
            };
            if ["poll", "location", "contact"].contains(&kind) {
                draft.kind = kind.to_owned();
            }
            if platform == "discord" && source["accountId"] == account_of(chat).as_str() {
                // Discord passes on its own messages; its copy brings the files and embeds.
                draft.kind = kind.to_owned();
                details.insert(
                    "forward".into(),
                    json!({ "chat": source["chat"], "id": source["id"] }),
                );
                details.insert("forwarded".into(), json!(1));
            } else {
                if platform != "whatsapp" || from != "whatsapp" {
                    details.remove("refs");
                    details.remove("cards");
                }
                // WhatsApp doesn't call your own message forwarded.
                if platform == "whatsapp" && (source["fromMe"] != true || before.is_some()) {
                    details.insert("forwarded".into(), json!(before.unwrap_or(0) + 1));
                }
                if count == 0 && !["text", "poll", "location", "contact"].contains(&kind) {
                    return Err(AppError::with(
                        "conflict",
                        409,
                        "Dar doesn't have this file, so it can't be forwarded.",
                    ));
                }
                draft.files = self
                    .files_again(session_id, thread_id, message_id, count)
                    .await?;
            }
            draft.details = details;
            sent.push(self.send(session_id, chat, draft).await?);
        }
        Ok(json!({ "messages": sent }))
    }

    /// Stars a message for the account, or pins it in its chat for everyone.
    pub(crate) async fn mark(
        &self,
        session_id: &str,
        thread_id: &str,
        message_id: &str,
        mark: &str,
        on: bool,
        seconds: u64,
    ) -> Result<Value> {
        let target = self.target(session_id, thread_id, message_id).await?;
        // Discord has no stars, so Dar keeps those itself.
        if mark == "pin" || target["platform"] != "discord" {
            self.bridge()
                .call(
                    "mark",
                    json!({ "account": target["accountId"], "chat": target["chat"], "id": target["id"], "sender": target["sender"],
                        "fromMe": target["fromMe"], "mark": mark, "on": on, "seconds": seconds }),
                    ACT,
                )
                .await?;
        }
        let until = if mark == "pin" && on && target["platform"] != "discord" {
            super::now_ms() + seconds as i64 * 1000
        } else {
            0
        };
        self.call(
            session_id,
            "applyMark",
            json!({ "threadId": thread_id, "messageId": message_id, "mark": mark, "on": on, "until": until }),
        )
        .await
    }

    /// Votes in a poll; the answers are the whole choice.
    pub(crate) async fn vote(
        &self,
        session_id: &str,
        thread_id: &str,
        message_id: &str,
        ids: &[String],
    ) -> Result<Value> {
        let target = self.target(session_id, thread_id, message_id).await?;
        let poll = &target["details"]["poll"];
        let mut names = Vec::new();
        for id in ids {
            let option = poll["options"]
                .as_array()
                .and_then(|o| o.iter().find(|o| o["id"] == id.as_str()))
                .ok_or_else(AppError::invalid)?;
            names.push(option["text"].clone());
        }
        let max = poll["max"].as_u64().unwrap_or(0) as usize;
        if poll.is_null() || max > 0 && ids.len() > max {
            return Err(AppError::invalid());
        }
        self.bridge()
            .call(
                "vote",
                json!({ "account": target["accountId"], "chat": target["chat"], "id": target["id"], "sender": target["sender"],
                    "fromMe": target["fromMe"], "options": names, "answers": ids }),
                ACT,
            )
            .await?;
        self.call(
            session_id,
            "applyVote",
            json!({ "threadId": thread_id, "messageId": message_id, "ids": ids }),
        )
        .await
    }

    /// Asks the bridge something about a chat, on behalf of its owner.
    async fn ask(
        &self,
        session_id: &str,
        method: &str,
        thread_id: &str,
        query: &str,
    ) -> Result<Value> {
        let chat = self
            .call(session_id, "chatTarget", json!({ "threadId": thread_id }))
            .await?;
        self.bridge()
            .call(
                method,
                json!({ "account": chat["accountId"], "chat": chat["chat"], "query": query }),
                Duration::from_secs(20),
            )
            .await
    }

    /// Whom and what a message in a chat can mention. Discord searches; WhatsApp gives the whole
    /// group, which is kept for a minute while someone types.
    pub(crate) async fn mentionable(
        &self,
        session_id: &str,
        thread_id: &str,
        query: &str,
    ) -> Result<Value> {
        let platform = self.platform_of(session_id, &account_of(thread_id)).await?;
        if platform == "discord" {
            return self.ask(session_id, "mentionable", thread_id, query).await;
        }
        let key = format!("{session_id} {thread_id}");
        let known = {
            let mut people = self.people().lock().expect("people");
            people.retain(|_, (at, _)| at.elapsed() < PEOPLE_AGE);
            people.get(&key).map(|(_, list)| list.clone())
        };
        let list = match known {
            Some(list) => list,
            None => {
                let mut list = self.ask(session_id, "mentionable", thread_id, "").await?["items"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                // Dar's contacts have better names than numbers.
                let ids: Vec<&Value> = list.iter().map(|p| &p["id"]).take(2000).collect();
                let names = self
                    .call(
                        session_id,
                        "names",
                        json!({ "accountId": account_of(thread_id), "jids": ids }),
                    )
                    .await?;
                for person in &mut list {
                    let id = person["id"].as_str().unwrap_or_default().to_owned();
                    if let Some(name) = names[&id]["name"].as_str() {
                        person["name"] = json!(name);
                    }
                }
                list.sort_by_key(|p| p["name"].as_str().unwrap_or_default().to_lowercase());
                self.people()
                    .lock()
                    .expect("people")
                    .insert(key, (Instant::now(), list.clone()));
                list
            }
        };
        let query = query.to_lowercase();
        let items: Vec<Value> = list
            .into_iter()
            .filter(|p| {
                p["name"]
                    .as_str()
                    .is_some_and(|n| n.to_lowercase().contains(&query))
            })
            .take(60)
            .collect();
        Ok(json!({ "items": items }))
    }

    /// The stickers and custom emoji for a chat: a Discord server's, or those seen on WhatsApp.
    pub(crate) async fn expressions(&self, session_id: &str, thread_id: &str) -> Result<Value> {
        let account_id = account_of(thread_id);
        if self.platform_of(session_id, &account_id).await? == "discord" {
            return self.ask(session_id, "expressions", thread_id, "").await;
        }
        let seen = self
            .call(
                session_id,
                "recentStickers",
                json!({ "accountId": account_id }),
            )
            .await?;
        Ok(json!({ "emoji": [], "stickers": seen["items"] }))
    }

    pub(crate) async fn gifs(
        &self,
        session_id: &str,
        thread_id: &str,
        query: &str,
    ) -> Result<Value> {
        self.ask(session_id, "gifs", thread_id, query).await
    }

    /// The card that goes with a link, where the platform doesn't make its own.
    pub(crate) async fn card_for(
        &self,
        session_id: &str,
        thread_id: &str,
        address: &str,
    ) -> Result<Option<Value>> {
        let platform = self.platform_of(session_id, &account_of(thread_id)).await?;
        if platform == "discord" {
            return Ok(None);
        }
        Ok(self.pictures().card_to_send(address).await)
    }

    /// A page's own description, for showing before a link is sent.
    pub(crate) async fn preview(&self, session_id: &str, address: &str) -> Result<Value> {
        self.call(session_id, "access", json!({})).await?;
        let mut card = self.pictures().preview(address).await;
        if let Some(o) = card.as_object_mut() {
            let picture = o.remove("image").is_some();
            o.insert("picture".into(), json!(picture));
        }
        Ok(json!({ "card": card }))
    }

    /// Serves a picture that is not an attachment: of a link's preview or an embed, of a place,
    /// a custom emoji, a sticker or a GIF from the search.
    pub(crate) async fn picture(
        &self,
        method: &Method,
        headers: &HeaderMap,
        session_id: &str,
        query: &std::collections::HashMap<String, String>,
    ) -> Result<Response> {
        let ask = |key: &str| query.get(key).map(String::as_str).unwrap_or_default();
        let pictures = self.pictures();
        if !ask("messageId").is_empty() {
            let target = self
                .target(session_id, ask("threadId"), ask("messageId"))
                .await?;
            let details = &target["details"];
            let part = if ask("part") == "place" {
                &details["place"]
            } else {
                &details["cards"][ask("index").parse::<usize>().unwrap_or(0)]
            };
            if ask("video") == "1" {
                let video = part["video"].as_str().unwrap_or_default();
                return pictures.serve(method, headers, video).await;
            }
            return match part["thumb"].as_str() {
                Some(thumb) => pictures.serve_thumb(method, headers, thumb).await,
                None => {
                    let image = part["image"].as_str().unwrap_or_default();
                    pictures.serve(method, headers, image).await
                }
            };
        }
        if !ask("person").is_empty() {
            return self.person(method, headers, session_id, query).await;
        }
        self.call(session_id, "access", json!({})).await?;
        if !ask("preview").is_empty() {
            let card = pictures.preview(ask("preview")).await;
            let image = card["image"].as_str().unwrap_or_default();
            return pictures.serve(method, headers, image).await;
        }
        if !ask("gif").is_empty() {
            if !gif_host(ask("gif")) {
                return Err(AppError::invalid());
            }
            return pictures.serve(method, headers, ask("gif")).await;
        }
        let (folder, id) = if ask("emoji").is_empty() {
            ("stickers", ask("sticker"))
        } else {
            ("emojis", ask("emoji"))
        };
        if id.is_empty() || id.len() > 25 || !id.bytes().all(|b| b.is_ascii_digit()) {
            return Err(AppError::invalid());
        }
        let (host, end) = match (folder, ask("animated") == "1") {
            ("emojis", true) => ("cdn.discordapp.com", "gif"),
            ("emojis", false) => ("cdn.discordapp.com", "png"),
            (_, true) => ("media.discordapp.net", "gif"),
            _ => ("media.discordapp.net", "png"),
        };
        let size = if folder == "emojis" { 96 } else { 320 };
        let address = format!("https://{host}/{folder}/{id}.{end}?size={size}");
        pictures.serve(method, headers, &address).await
    }

    /// The picture of a person (`kind=person`), a chat or a Discord server.
    async fn person(
        &self,
        method: &Method,
        headers: &HeaderMap,
        session_id: &str,
        query: &std::collections::HashMap<String, String>,
    ) -> Result<Response> {
        let ask = |key: &str| query.get(key).map(String::as_str).unwrap_or_default();
        let (account_id, id) = (ask("accountId"), ask("person"));
        let kind = match ask("kind") {
            "" | "person" => "person",
            known @ ("chat" | "server") => known,
            _ => return Err(AppError::invalid()),
        };
        if id.len() > 120 {
            return Err(AppError::invalid());
        }
        self.call(session_id, "account", json!({ "accountId": account_id }))
            .await?;
        let address = async {
            let params = json!({ "account": account_id, "kind": kind, "id": id });
            let answer = self
                .bridge()
                .call("avatar", params, Duration::from_secs(30))
                .await?;
            Ok(answer["url"].as_str().unwrap_or_default().to_owned())
        };
        self.pictures()
            .person(method, headers, account_id, id, address)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_and_contacts_have_words() {
        let details = json!({ "place": { "lat": 24.5, "lon": 46.0, "address": "King Road" } });
        assert_eq!(
            in_words("location", "Office", details.as_object().unwrap()),
            "Office\nKing Road\nhttps://www.openstreetmap.org/?mlat=24.5&mlon=46.0#map=16/24.5/46.0"
        );
        let details = json!({ "people": [{ "name": "Ann", "phones": ["+1", "+2"] }, { "name": "Bo", "phones": [] }] });
        assert_eq!(
            in_words("contact", "2 contacts", details.as_object().unwrap()),
            "Ann +1, +2\nBo"
        );
    }

    #[test]
    fn answers_are_named_as_the_platform_does() {
        let mut details =
            json!({ "poll": { "options": [{ "text": "Pizza" }, { "text": "Salad" }], "max": 1 } })
                .as_object()
                .cloned()
                .unwrap();
        number_answers("discord", &mut details);
        assert_eq!(details["poll"]["options"][1]["id"], "2");
        number_answers("whatsapp", &mut details);
        assert_eq!(
            details["poll"]["options"][1]["id"].as_str().unwrap().len(),
            24
        );
    }
}
