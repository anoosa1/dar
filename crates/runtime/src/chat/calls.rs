//! Calls that ring on WhatsApp and Discord. Every page and app of the person shows one until it is
//! answered or declined somewhere, or the caller gives up. Kept in memory only.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Map, Value, json};

use super::runtime::{ChatInner, ChatRuntime};
use super::value_to_string;
use crate::error::{AppError, Result};

/// No phone rings longer, even when nobody says that it stopped.
const LONGEST: Duration = Duration::from_secs(75);

struct Ring {
    /// Whose call it is, once that is known.
    owner: String,
    /// What the pages hear.
    told: Value,
    number: u64,
}

#[derive(Default)]
struct Known {
    /// By account and call.
    rings: HashMap<(String, String), Ring>,
    number: u64,
}

#[derive(Default)]
pub(super) struct Rings(Mutex<Known>);

impl Rings {
    fn add(&self, key: &(String, String), told: Value) -> u64 {
        let mut known = self.0.lock().expect("rings");
        known.number += 1;
        let ring = Ring {
            owner: String::new(),
            told,
            number: known.number,
        };
        known.rings.insert(key.clone(), ring);
        known.number
    }

    /// Gives a ring its owner; nothing when it is over already.
    fn own(&self, key: &(String, String), number: u64, owner: &str) -> Option<Value> {
        let mut known = self.0.lock().expect("rings");
        let ring = known.rings.get_mut(key).filter(|r| r.number == number)?;
        ring.owner = owner.to_owned();
        Some(ring.told.clone())
    }

    fn end(&self, key: &(String, String), number: Option<u64>) -> Option<String> {
        let mut known = self.0.lock().expect("rings");
        let ring = known.rings.get(key)?;
        if number.is_some_and(|n| n != ring.number) {
            return None;
        }
        known.rings.remove(key).map(|r| r.owner)
    }

    fn of_account(&self, account_id: &str) -> Vec<(String, String)> {
        let known = self.0.lock().expect("rings");
        let keys = known.rings.keys().filter(|k| k.0 == account_id);
        keys.cloned().collect()
    }

    /// What rings for a person right now.
    pub fn of(&self, owner: &str) -> Vec<Value> {
        let known = self.0.lock().expect("rings");
        let own = known.rings.values().filter(|r| r.owner == owner);
        own.map(|r| r.told.clone()).collect()
    }
}

impl ChatInner {
    pub(super) fn ring_event(self: &Arc<Self>, account_id: &str, data: &Map<String, Value>) {
        let text = |key: &str| -> String {
            let text = value_to_string(data.get(key));
            text.chars().take(120).collect()
        };
        let flag = |key: &str| data.get(key) == Some(&Value::Bool(true));
        let (id, chat) = (text("id"), text("chat"));
        if id.is_empty() || chat.is_empty() {
            return;
        }
        let key = (account_id.to_owned(), id);
        if !flag("on") {
            self.ring_over(&key, None);
            return;
        }
        // Only Discord's calls can be taken here.
        let is_whatsapp = chat.contains('@');
        let told = json!({
            "type": "ring", "on": true, "id": key.1, "accountId": account_id,
            "threadId": format!("{account_id}/{chat}"), "sender": text("sender"), "name": text("name"),
            "place": text("place"), "video": flag("video"), "canAnswer": !is_whatsapp,
        });
        let number = self.rings.add(&key, told);
        let inner = self.clone();
        tokio::spawn(async move {
            let owner = inner.owner_of(&key.0).await.unwrap_or_default();
            let Some(told) = inner.rings.own(&key, number, &owner) else {
                return;
            };
            inner.presence.tell(&owner, &told);
            if !inner.presence.is_looking(&owner) {
                inner.push_ring(&owner, &told);
            }
            tokio::time::sleep(LONGEST).await;
            inner.ring_over(&key, Some(number));
        });
    }

    fn push_ring(self: &Arc<Self>, owner: &str, ring: &Value) {
        let said = |key: &str| ring[key].as_str().unwrap_or_default().to_owned();
        let video = ring["video"] == json!(true);
        let mut body = if video { "Video call" } else { "Voice call" }.to_owned();
        if ring["canAnswer"] == json!(false) {
            body += " on WhatsApp";
        }
        if !said("place").is_empty() {
            body += &format!(" in {}", said("place"));
        }
        self.push_to(owner, &said("threadId"), &said("name"), &body, LONGEST);
    }

    fn ring_over(self: &Arc<Self>, key: &(String, String), number: Option<u64>) {
        let Some(owner) = self.rings.end(key, number) else {
            return;
        };
        let over = json!({ "type": "ring", "on": false, "id": key.1, "accountId": key.0 });
        self.presence.tell(&owner, &over);
    }

    /// Nobody hears any more how the calls of an account without a connection go on.
    pub(super) fn rings_lost(self: &Arc<Self>, account_id: &str) {
        for key in self.rings.of_account(account_id) {
            self.ring_over(&key, None);
        }
    }
}

impl ChatRuntime {
    /// Declines a call; the caller hears that.
    pub(crate) async fn decline(
        &self,
        session_id: &str,
        account_id: &str,
        id: &str,
    ) -> Result<Value> {
        self.call(session_id, "account", json!({ "accountId": account_id }))
            .await?;
        let key = (account_id.to_owned(), id.to_owned());
        if !self.inner().rings.of_account(account_id).contains(&key) {
            return Err(AppError::with(
                "notFound",
                404,
                "This call does not ring any more.",
            ));
        }
        let params = json!({ "account": account_id, "id": id });
        let done = self
            .bridge()
            .call("callDecline", params, Duration::from_secs(30))
            .await;
        if done.as_ref().err().is_none_or(|e| e.code == "notFound") {
            self.inner().ring_over(&key, None);
        }
        done.map(|_| json!({ "ok": true }))
    }
}
