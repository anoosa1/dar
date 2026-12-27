//! What a chat message carries besides text and files: whom it mentions, link previews, polls,
//! places and contacts. Kept as JSON in the message's `details`, empty for most messages.

use serde_json::{Map, Value, json};

use crate::tables::ChatMessage;

type Doc = Map<String, Value>;

const REFS: usize = 100;
const CARDS: usize = 5;
const OPTIONS: usize = 20;
const PEOPLE: usize = 50;
/// A small JPEG in base64.
const THUMB: usize = 34_000;
const VOTERS_SHOWN: usize = 20;

fn cut(value: &Value, max: usize) -> String {
    let text = value.as_str().unwrap_or_default();
    match text.char_indices().nth(max) {
        Some((end, _)) => text[..end].to_owned(),
        None => text.to_owned(),
    }
}

fn number(value: &Value, max: f64) -> f64 {
    value.as_f64().unwrap_or(0.0).clamp(0.0, max)
}

fn list<'a>(value: &'a Value, max: usize) -> impl Iterator<Item = &'a Value> {
    value.as_array().into_iter().flatten().take(max)
}

fn web_address(value: &Value) -> String {
    let address = cut(value, 2000);
    if address.starts_with("https://") || address.starts_with("http://") {
        address
    } else {
        String::new()
    }
}

fn thumb(value: &Value) -> Option<String> {
    let data = value
        .as_str()
        .filter(|s| !s.is_empty() && s.len() <= THUMB)?;
    data.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b))
        .then(|| data.to_owned())
}

/// Leaves out empty strings, zeros and `false`, which are what a missing key means.
fn compact(value: Value) -> Value {
    let Value::Object(mut fields) = value else {
        return value;
    };
    fields.retain(|_, v| match v {
        Value::Null => false,
        Value::String(s) => !s.is_empty(),
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64() != Some(0.0),
        _ => true,
    });
    Value::Object(fields)
}

/// The known parts of details from the bridge or a client, each within its limits. Anything else
/// is left out: what a platform adds must never keep a message from being stored.
pub fn clean(value: Option<&Value>) -> Doc {
    let mut out = Doc::new();
    let Some(v) = value.filter(|v| v.is_object()) else {
        return out;
    };
    if v["refs"].is_array() {
        let refs: Vec<Value> = list(&v["refs"], REFS)
            .filter(|r| {
                ["user", "role", "everyone", "channel", "emoji"]
                    .contains(&r["kind"].as_str().unwrap_or_default())
                    && r["name"].as_str().is_some_and(|n| !n.is_empty())
            })
            .map(|r| compact(json!({ "kind": r["kind"], "id": cut(&r["id"], 120), "name": cut(&r["name"], 200), "animated": r["animated"] == true })))
            .collect();
        out.insert("refs".into(), json!(refs));
    }
    if v["cards"].is_array() {
        let cards: Vec<Value> = list(&v["cards"], CARDS)
            .map(|c| {
                let kind = match c["kind"].as_str() {
                    Some(k @ ("image" | "gif")) => k,
                    _ => "link",
                };
                compact(json!({ "kind": kind, "url": web_address(&c["url"]), "title": cut(&c["title"], 300), "text": cut(&c["text"], 2000), "site": cut(&c["site"], 100),
                    "image": web_address(&c["image"]), "video": web_address(&c["video"]), "thumb": thumb(&c["thumb"]),
                    "width": number(&c["width"], 1e5) as u32, "height": number(&c["height"], 1e5) as u32 }))
            })
            .collect();
        out.insert("cards".into(), json!(cards));
    }
    if v["poll"].is_object() {
        let p = &v["poll"];
        let options: Vec<Value> = list(&p["options"], OPTIONS)
            .map(|o| compact(json!({ "id": cut(&o["id"], 64), "text": cut(&o["text"], 300), "count": number(&o["count"], 1e9) as u32, "me": o["me"] == true })))
            .collect();
        out.insert(
            "poll".into(),
            compact(json!({ "options": options, "max": number(&p["max"], 100.0) as u32, "ends": number(&p["ends"], 1e14), "closed": p["closed"] == true, "hours": number(&p["hours"], 768.0) as u32 })),
        );
    }
    if let (Some(lat), Some(lon)) = (v["place"]["lat"].as_f64(), v["place"]["lon"].as_f64())
        && lat.abs() <= 90.0
        && lon.abs() <= 180.0
    {
        let p = &v["place"];
        let mut place = compact(
            json!({ "address": cut(&p["address"], 500), "live": p["live"] == true, "thumb": thumb(&p["thumb"]) }),
        );
        place["lat"] = json!(lat);
        place["lon"] = json!(lon);
        out.insert("place".into(), place);
    }
    if v["people"].is_array() {
        let people: Vec<Value> = list(&v["people"], PEOPLE)
            .map(|p| json!({ "name": cut(&p["name"], 200), "phones": list(&p["phones"], 10).map(|n| cut(n, 60)).collect::<Vec<_>>() }))
            .collect();
        out.insert("people".into(), json!(people));
    }
    let forwarded = number(&v["forwarded"], 1e6) as u32;
    if forwarded > 0 {
        out.insert("forwarded".into(), json!(forwarded));
    }
    // How Dar sends it, kept for another try: a message passed on, or a server's sticker.
    if v["forward"].is_object() {
        let f = &v["forward"];
        out.insert(
            "forward".into(),
            json!({ "chat": cut(&f["chat"], 120), "id": cut(&f["id"], 128) }),
        );
    }
    if v["sticker"].is_string() {
        out.insert("sticker".into(), json!(cut(&v["sticker"], 30)));
    }
    out
}

pub fn pack(details: &Doc) -> String {
    if details.is_empty() {
        String::new()
    } else {
        Value::Object(details.clone()).to_string()
    }
}

pub fn unpack(details: &str) -> Doc {
    serde_json::from_str(details).unwrap_or_default()
}

/// The text a message without one is known by in lists: its first card's title.
pub fn title(details: &str) -> String {
    if details.is_empty() {
        return String::new();
    }
    let d = Value::Object(unpack(details));
    d["cards"][0]["title"]
        .as_str()
        .or(d["cards"][0]["url"].as_str())
        .unwrap_or_default()
        .to_owned()
}

/// An edit's details: what the text names and shows is new, the rest stays.
pub fn edited(old: &str, new: &Doc) -> String {
    let mut details = unpack(old);
    for key in ["refs", "cards"] {
        details.remove(key);
        if let Some(value) = new.get(key)
            && value.as_array().is_some_and(|l| !l.is_empty())
        {
            details.insert(key.into(), value.clone());
        }
    }
    pack(&details)
}

pub fn with_error(old: &str, error: &str) -> String {
    let mut details = unpack(old);
    details.remove("error");
    if !error.is_empty() {
        details.insert("error".into(), json!(error));
    }
    pack(&details)
}

/// WhatsApp's pins end on their own; 0 means that this one stays.
pub fn pinned_until(old: &str, until: f64) -> String {
    let mut details = unpack(old);
    details.remove("pinnedUntil");
    if until > 0.0 {
        details.insert("pinnedUntil".into(), json!(until));
    }
    pack(&details)
}

pub fn pin_ended(details: &str, now: f64) -> bool {
    details.contains("pinnedUntil")
        && unpack(details)
            .get("pinnedUntil")
            .and_then(Value::as_f64)
            .is_some_and(|until| until < now)
}

/// Someone's vote: `delta` for one answer more or less (Discord), otherwise their whole choice.
/// Without a voter it is the account's own choice where only counts are known.
pub struct Vote<'a> {
    pub voter: &'a str,
    pub name: &'a str,
    pub me: bool,
    pub ids: Vec<String>,
    pub delta: i64,
    pub at: f64,
}

/// Records a vote; `None` when it changes nothing.
pub fn voted(old: &str, vote: &Vote) -> Option<String> {
    let mut details = unpack(old);
    let poll = details.get_mut("poll")?;
    if vote.delta != 0 {
        for option in poll["options"].as_array_mut()? {
            if !vote
                .ids
                .iter()
                .any(|id| option["id"].as_str() == Some(id.as_str()))
            {
                continue;
            }
            let chosen = vote.delta > 0;
            // Dar has already counted a vote made here when Discord tells about it.
            if vote.me && (option["me"] == true) == chosen {
                return None;
            }
            choose(option, vote.me.then_some(chosen), vote.delta.signum());
        }
    } else if vote.voter.is_empty() {
        // The account's whole choice on Discord, where only counts are known.
        for option in poll["options"].as_array_mut()? {
            let chosen = vote
                .ids
                .iter()
                .any(|id| option["id"].as_str() == Some(id.as_str()));
            let before = option["me"] == true;
            if chosen != before {
                choose(option, Some(chosen), if chosen { 1 } else { -1 });
            }
        }
    } else {
        let votes = poll.as_object_mut()?.entry("votes").or_insert(json!({}));
        let who = if vote.me { "me" } else { vote.voter };
        if votes[who]["at"].as_f64().is_some_and(|at| at > vote.at) {
            return None;
        }
        votes[who] = json!({ "name": vote.name, "ids": vote.ids, "at": vote.at });
    }
    Some(pack(&details))
}

fn choose(option: &mut Value, me: Option<bool>, delta: i64) {
    if let Some(me) = me {
        option["me"] = json!(me);
    }
    option["count"] = json!((option["count"].as_i64().unwrap_or(0) + delta).max(0));
}

/// New parts for a stored message, such as embeds that arrive later or a poll's result.
pub fn changed(old: &str, change: &Doc) -> String {
    let mut details = unpack(old);
    if let Some(cards) = change.get("cards") {
        if cards.as_array().is_some_and(Vec::is_empty) {
            details.remove("cards");
        } else {
            details.insert("cards".into(), cards.clone());
        }
    }
    if let Some(poll) = change.get("poll") {
        let votes = details.get("poll").and_then(|p| p.get("votes")).cloned();
        let mut poll = poll.clone();
        if let Some(votes) = votes {
            poll["votes"] = votes;
        }
        details.insert("poll".into(), poll);
    }
    pack(&details)
}

fn counted(poll: &Value) -> Value {
    let votes = poll["votes"].as_object();
    let options: Vec<Value> = list(&poll["options"], OPTIONS)
        .map(|o| {
            let mut count = o["count"].as_u64().unwrap_or(0);
            let mut me = o["me"] == true;
            let mut names = Vec::new();
            for (who, vote) in votes.into_iter().flatten() {
                if !list(&vote["ids"], OPTIONS).any(|id| *id == o["id"]) {
                    continue;
                }
                count += 1;
                if who == "me" {
                    me = true;
                } else if names.len() < VOTERS_SHOWN {
                    names.push(match vote["name"].as_str() {
                        Some(name) if !name.is_empty() => name.to_owned(),
                        _ => who.split('@').next().unwrap_or_default().to_owned(),
                    });
                }
            }
            json!({ "id": o["id"], "text": o["text"], "count": count, "me": me, "names": names })
        })
        .collect();
    json!({ "options": options, "max": poll["max"].as_u64().unwrap_or(0), "ends": poll["ends"].as_f64().unwrap_or(0.0), "closed": poll["closed"] == true })
}

/// What a client sees. Pictures are named, not included: it asks for them one by one.
pub fn expose(message: &ChatMessage) -> Value {
    if message.details.is_empty() || message.deleted {
        return json!({});
    }
    let details = unpack(&message.details);
    let mut out = Doc::new();
    for key in ["refs", "forwarded", "people", "error"] {
        if let Some(value) = details.get(key) {
            out.insert(key.into(), value.clone());
        }
    }
    if let Some(cards) = details.get("cards") {
        let cards: Vec<Value> = list(cards, CARDS)
            .map(|c| {
                let mut c = c.clone();
                let picture = !c["thumb"].is_null() || !c["image"].is_null();
                let video = !c["video"].is_null();
                if let Some(o) = c.as_object_mut() {
                    o.remove("thumb");
                    o.remove("image");
                    o.remove("video");
                }
                c["picture"] = json!(picture);
                c["video"] = json!(video);
                c
            })
            .collect();
        out.insert("cards".into(), json!(cards));
    }
    if let Some(poll) = details.get("poll") {
        out.insert("poll".into(), counted(poll));
    }
    if let Some(place) = details.get("place") {
        let mut place = place.clone();
        let picture = !place["thumb"].is_null();
        if let Some(o) = place.as_object_mut() {
            o.remove("thumb");
        }
        place["picture"] = json!(picture);
        out.insert("place".into(), place);
    }
    Value::Object(out)
}

/// The details as the bridge and a forwarded copy need them: without votes and results.
pub fn to_send(details: &str) -> Value {
    let mut details = unpack(details);
    details.remove("error");
    details.remove("pinnedUntil");
    if let Some(poll) = details.get_mut("poll") {
        if let Some(o) = poll.as_object_mut() {
            o.remove("votes");
            o.remove("closed");
            o.remove("ends");
        }
        for option in poll["options"].as_array_mut().into_iter().flatten() {
            *option = json!({ "id": option["id"], "text": option["text"] });
        }
    }
    Value::Object(details)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn poll(options: Value) -> String {
        json!({ "poll": { "options": options, "max": 1 } }).to_string()
    }

    fn vote<'a>(voter: &'a str, me: bool, ids: &[&str], delta: i64, at: f64) -> Vote<'a> {
        Vote {
            voter,
            name: voter,
            me,
            ids: ids.iter().map(|s| s.to_string()).collect(),
            delta,
            at,
        }
    }

    fn counts(details: &str) -> Vec<(u64, bool)> {
        let d = Value::Object(unpack(details));
        counted(&d["poll"])["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|o| (o["count"].as_u64().unwrap(), o["me"] == true))
            .collect()
    }

    #[test]
    fn a_whole_choice_replaces_the_one_before() {
        let d = poll(json!([{ "id": "a", "text": "A" }, { "id": "b", "text": "B" }]));
        let d = voted(&d, &vote("ann@s", false, &["a"], 0, 10.0)).unwrap();
        let d = voted(&d, &vote("me@s", true, &["a"], 0, 11.0)).unwrap();
        assert_eq!(counts(&d), [(2, true), (0, false)]);
        let d = voted(&d, &vote("ann@s", false, &["b"], 0, 12.0)).unwrap();
        assert_eq!(counts(&d), [(1, true), (1, false)]);
        // History can bring an older vote later.
        assert!(voted(&d, &vote("ann@s", false, &["a"], 0, 5.0)).is_none());
        let d = voted(&d, &vote("me@s", true, &[], 0, 13.0)).unwrap();
        assert_eq!(counts(&d), [(0, false), (1, false)]);
    }

    #[test]
    fn counted_votes_are_not_counted_twice() {
        let d = poll(json!([{ "id": "1", "text": "A", "count": 3 }, { "id": "2", "text": "B" }]));
        let d = voted(&d, &vote("", true, &["2"], 0, 1.0)).unwrap();
        assert_eq!(counts(&d), [(3, false), (1, true)]);
        assert!(voted(&d, &vote("7", true, &["2"], 1, 2.0)).is_none());
        let d = voted(&d, &vote("8", false, &["1"], -1, 3.0)).unwrap();
        assert_eq!(counts(&d), [(2, false), (1, true)]);
    }

    #[test]
    fn only_known_parts_are_kept() {
        let d = clean(Some(&json!({
            "refs": [{ "kind": "user", "id": "1", "name": "Ann", "x": 1 }, { "kind": "odd", "name": "x" }],
            "cards": [{ "url": "javascript:alert(1)", "title": "T", "thumb": "<b>" }],
            "place": { "lat": 91, "lon": 0 }, "other": true,
        })));
        assert_eq!(
            Value::Object(d.clone()),
            json!({ "refs": [{ "kind": "user", "id": "1", "name": "Ann" }], "cards": [{ "kind": "link", "title": "T" }] })
        );
        assert_eq!(title(&pack(&d)), "T");
        assert_eq!(edited(&pack(&d), &Doc::new()), "");
        assert_eq!(
            changed(&pack(&d), &clean(Some(&json!({ "cards": [] })))),
            pack(&clean(Some(
                &json!({ "refs": [{ "kind": "user", "id": "1", "name": "Ann" }] })
            )))
        );
    }
}
