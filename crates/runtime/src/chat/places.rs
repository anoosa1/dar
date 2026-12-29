//! Groups, servers and people: what can be read about them and changed, besides writing. The
//! bridge knows what each platform has; here is only checked whose account it is.

use std::time::Duration;

use serde_json::{Map, Value, json};

use super::runtime::ChatRuntime;
use super::value_to_string;
use crate::error::{AppError, Result};

const LOOKS: &[&str] = &[
    "invite",
    "inviteInfo",
    "blocked",
    "disappearing",
    "members",
    "profile",
    "posts",
    "requests",
    "search",
    "serverSettings",
];

const CHANGES: &[&str] = &[
    "createGroup",
    "joinGroup",
    "leaveGroup",
    "add",
    "remove",
    "promote",
    "demote",
    "rename",
    "describe",
    "announce",
    "locked",
    "resetInvite",
    "disappearing",
    "openStatus",
    "block",
    "unblock",
    "createThread",
    "createPost",
    "openThread",
    "leaveThread",
    "addFriend",
    "acceptFriend",
    "removeFriend",
    "serverSettings",
    "leaveServer",
];

/// People who join a new group at once.
const PEOPLE: usize = 256;

impl ChatRuntime {
    /// Checks the account or chat that `ask` names, and gives what the bridge needs of it.
    async fn place(
        &self,
        session_id: &str,
        ask: &Map<String, Value>,
    ) -> Result<Map<String, Value>> {
        let text = |key: &str| ask.get(key).and_then(Value::as_str).unwrap_or_default();
        let mut out = Map::new();
        if text("threadId").is_empty() {
            let account = self
                .call(
                    session_id,
                    "account",
                    json!({ "accountId": text("accountId") }),
                )
                .await?;
            out.insert("account".into(), account["id"].clone());
            // A thread that is not one of Dar's chats yet is named by its ID at Discord.
            let thread = text("chat");
            if !thread.is_empty() {
                if thread.len() > 20 || !thread.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(AppError::invalid());
                }
                out.insert("chat".into(), json!(thread));
            }
        } else {
            let chat = self
                .call(
                    session_id,
                    "chatTarget",
                    json!({ "threadId": text("threadId") }),
                )
                .await?;
            out.insert("account".into(), chat["accountId"].clone());
            out.insert("chat".into(), chat["chat"].clone());
            if !value_to_string(chat.get("serverId")).is_empty() {
                out.insert("server".into(), chat["serverId"].clone());
            }
        }
        for key in ["server", "user", "message", "name", "text", "notify"] {
            if !text(key).is_empty() {
                out.insert(key.into(), json!(text(key)));
            }
        }
        for key in ["seconds", "offset", "on"] {
            if let Some(value) = ask
                .get(key)
                .filter(|v| v.is_i64() || v.is_u64() || v.is_boolean())
            {
                out.insert(key.into(), value.clone());
            }
        }
        Ok(out)
    }

    /// Reads something at WhatsApp or Discord that Dar does not keep.
    pub(crate) async fn look(&self, session_id: &str, ask: &Map<String, Value>) -> Result<Value> {
        let what = ask.get("what").and_then(Value::as_str).unwrap_or_default();
        if !LOOKS.contains(&what) {
            return Err(AppError::invalid());
        }
        let mut params = self.place(session_id, ask).await?;
        let account = params["account"].clone();
        params.insert("action".into(), json!(what));
        let mut found = self
            .bridge()
            .call("look", Value::Object(params), Duration::from_secs(30))
            .await?;
        if what == "blocked" {
            self.name_people(session_id, &account, &mut found["items"])
                .await?;
        }
        if what == "search" {
            // Whether Dar has the message, so that it can be gone to.
            for item in found["items"].as_array_mut().into_iter().flatten() {
                let thread = format!(
                    "{}/{}",
                    value_to_string(Some(&account)),
                    value_to_string(item.get("chat"))
                );
                let ids = json!([item["message"]["id"]]);
                let there = self
                    .call(
                        session_id,
                        "messages",
                        json!({ "threadId": thread, "ids": ids }),
                    )
                    .await;
                let is_there = there.is_ok_and(|p| p["messages"][0].is_object());
                item["threadId"] = json!(thread);
                item["stored"] = json!(is_there);
            }
        }
        Ok(found)
    }

    /// Dar's contacts have better names than numbers.
    async fn name_people(
        &self,
        session_id: &str,
        account: &Value,
        people: &mut Value,
    ) -> Result<()> {
        let list = people.as_array().into_iter().flatten();
        let jids: Vec<Value> = list.map(|p| p["jid"].clone()).take(2000).collect();
        let names = self
            .call(
                session_id,
                "names",
                json!({ "accountId": account, "jids": jids }),
            )
            .await?;
        for person in people.as_array_mut().into_iter().flatten() {
            let jid = value_to_string(person.get("jid"));
            if let Some(name) = names[&jid]["name"].as_str() {
                person["name"] = json!(name);
            }
        }
        Ok(())
    }

    /// Changes a group, server, thread or whom the account knows, at WhatsApp or Discord. When
    /// that opens a chat, the answer has its `thread`.
    pub(crate) async fn manage(&self, session_id: &str, ask: &Map<String, Value>) -> Result<Value> {
        let action = ask
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if !CHANGES.contains(&action) {
            return Err(AppError::invalid());
        }
        let mut params = self.place(session_id, ask).await?;
        let account = params["account"].clone();
        params.insert("action".into(), json!(action));
        if let Some(people) = ask.get("people") {
            let people = people.as_array().filter(|l| l.len() <= PEOPLE);
            let people = people.ok_or_else(AppError::invalid)?;
            // Phone numbers become WhatsApp's IDs.
            let wish = json!({ "accountId": account, "people": people });
            let jids = self.call(session_id, "jids", wish).await?;
            params.insert("people".into(), jids["jids"].clone());
        }
        let mut done = self
            .bridge()
            .call("manage", Value::Object(params), Duration::from_secs(60))
            .await?;
        if let Some(chat) = done["chat"].as_str() {
            let wish = json!({ "accountId": account, "chat": chat });
            done["thread"] = self.call(session_id, "find", wish).await?;
        }
        Ok(done)
    }
}
