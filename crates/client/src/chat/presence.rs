//! What happens in Chat right now, over one live connection (`/api/v1/chat/live`): who is online
//! or typing, whose picture changed, and what others may see of this user.

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use futures::StreamExt;
use leptos::prelude::*;
use leptos::task::spawn_local;
use serde::Deserialize;
use serde_json::{Value, json};

use super::model::{BASE, ChatPrefs, ChatThread, day_label, now, search_params};
use crate::dates::local_time;
use crate::socket::{self, Connection, Signal as Heard};
use crate::ui::{document, listen, window};

/// How long someone counts as typing when nothing says that they stopped.
const TYPING: f64 = 25_000.0;
const TYPING_DISCORD: f64 = 10_000.0;
/// Typing is told again while it lasts, and ends after a rest.
const AGAIN: f64 = 4_000.0;
const REST: Duration = Duration::from_secs(6);
/// How long nobody is asked again for a picture that is not there.
const NO_PICTURE: f64 = 600_000.0;

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Person {
    /// `online`, `idle`, `dnd`, `offline`, or empty when unknown.
    pub state: String,
    pub last_seen: f64,
}

impl Person {
    pub fn is_here(&self) -> bool {
        matches!(self.state.as_str(), "online" | "idle" | "dnd")
    }

    pub fn words(&self) -> Option<String> {
        Some(match self.state.as_str() {
            "online" => "Online".into(),
            "idle" => "Idle".into(),
            "dnd" => "Do not disturb".into(),
            "offline" if self.last_seen > 0.0 => {
                let day = match day_label(self.last_seen).as_str() {
                    "Today" => "today".into(),
                    "Yesterday" => "yesterday".into(),
                    other => format!("on {other}"),
                };
                let time = local_time(
                    self.last_seen,
                    &[("hour", "numeric"), ("minute", "2-digit")],
                );
                format!("Last seen {day} at {time}")
            }
            "offline" => "Offline".into(),
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Typist {
    id: String,
    name: String,
    voice: bool,
    until: f64,
}

/// `direct` leaves the name out: only one person can be meant.
fn typing_words(typists: &[Typist], direct: bool) -> Option<String> {
    let name = |t: &Typist| match t.name.as_str() {
        "" => "Someone".to_owned(),
        name => name.to_owned(),
    };
    Some(match typists {
        [] => return None,
        [one] if direct && one.voice => "Recording audio\u{2026}".into(),
        [_] if direct => "Typing\u{2026}".into(),
        [one] if one.voice => format!("{} is recording audio\u{2026}", name(one)),
        [one] => format!("{} is typing\u{2026}", name(one)),
        [one, two] => format!("{} and {} are typing\u{2026}", name(one), name(two)),
        many => format!("{} people are typing\u{2026}", many.len()),
    })
}

#[derive(Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
enum Message {
    Presence {
        people: HashMap<String, Person>,
    },
    Typing {
        thread_id: String,
        sender: String,
        name: String,
        on: bool,
        voice: bool,
    },
    Picture {
        account_id: String,
        id: String,
    },
    Ring(Ring),
}

/// A call that begins or stops to ring.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Ring {
    pub on: bool,
    pub id: String,
    pub account_id: String,
    pub thread_id: String,
    /// Who calls.
    pub sender: String,
    pub name: String,
    /// The group that is called.
    pub place: String,
    pub video: bool,
    pub can_answer: bool,
}

/// Whose picture an avatar shows. An empty one has initials only.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Face {
    account: String,
    kind: &'static str,
    id: String,
}

impl Face {
    pub fn chat(thread: &ChatThread) -> Self {
        Self::new(&thread.account_id, "chat", &thread.jid)
    }

    pub fn person(account_id: &str, id: &str) -> Self {
        Self::new(account_id, "person", id)
    }

    /// Someone on WhatsApp by phone number.
    pub fn phone(account_id: &str, phone: &str) -> Self {
        let digits: String = phone.chars().filter(char::is_ascii_digit).collect();
        if digits.is_empty() {
            return Self::default();
        }
        Self::person(account_id, &format!("{digits}@s.whatsapp.net"))
    }

    pub fn server(account_id: &str, id: &str) -> Self {
        Self::new(account_id, "server", id)
    }

    fn new(account_id: &str, kind: &'static str, id: &str) -> Self {
        if account_id.is_empty() || id.is_empty() {
            return Self::default();
        }
        Self {
            account: account_id.into(),
            kind,
            id: id.into(),
        }
    }
}

/// What was last told about typing here.
struct Said {
    thread_id: String,
    at: f64,
    end: Option<TimeoutHandle>,
}

#[derive(Clone, Copy)]
pub struct Presence {
    /// By chat.
    people: RwSignal<HashMap<String, Person>>,
    typing: RwSignal<HashMap<String, Vec<Typist>>>,
    /// How often a picture changed, by account and person.
    pictures: RwSignal<HashMap<(String, String), u32>>,
    missing: StoredValue<HashMap<String, f64>>,
    pub rings: RwSignal<Vec<Ring>>,
    /// Whether this page is in front of the user.
    pub active: RwSignal<bool>,
    live: RwSignal<bool>,
    socket: StoredValue<Option<web_sys::WebSocket>, LocalStorage>,
    said: StoredValue<Option<Said>>,
}

impl Presence {
    /// Connects until the component that called this goes away. `open` is the chat on the page.
    pub fn connect(open: Signal<String>, prefs: Signal<ChatPrefs>) -> Self {
        let here = Self {
            people: RwSignal::new(HashMap::new()),
            typing: RwSignal::new(HashMap::new()),
            pictures: RwSignal::new(HashMap::new()),
            missing: StoredValue::new(HashMap::new()),
            rings: RwSignal::new(Vec::new()),
            active: RwSignal::new(in_front()),
            live: RwSignal::new(false),
            socket: StoredValue::new_local(None),
            said: StoredValue::new(None),
        };
        let look = move |_| {
            let now = in_front();
            if here.active.try_get_untracked() == Some(!now) {
                here.active.try_set(now);
            }
        };
        listen(&document(), "visibilitychange", false, look);
        listen(&window(), "focus", false, look);
        listen(&window(), "blur", false, look);

        let shows = Memo::new(move |_| prefs.with(|p| (p.show_online, p.show_typing)));
        Effect::new(move |_| {
            // Dar reads the saved choice again. A memo is not followed until it is read.
            shows.get();
            let (live, active, thread_id) = (here.live.get(), here.active.get(), open.get());
            let elsewhere = here.said.with_value(|s| {
                s.as_ref()
                    .is_some_and(|s| !active || s.thread_id != thread_id)
            });
            if elsewhere {
                here.rests();
            }
            if live {
                here.say(json!({ "type": "here", "active": active, "threadId": thread_id }));
            }
        });

        let stop = Rc::new(Cell::new(false));
        spawn_local(here.run(stop.clone()));
        let stop = send_wrapper::SendWrapper::new(stop);
        on_cleanup(move || {
            stop.set(true);
            here.rests();
            here.socket.try_with_value(|socket| {
                if let Some(socket) = socket {
                    let _ = socket.close();
                }
            });
        });
        here
    }

    async fn run(self, stop: Rc<Cell<bool>>) {
        let mut failures = 0u32;
        while !stop.get() {
            let Some(mut connection) = Connection::open(&format!("{BASE}/live")) else {
                return;
            };
            self.socket.try_set_value(Some(connection.socket.clone()));
            while let Some(heard) = connection.signals.next().await {
                if stop.get() {
                    return;
                }
                match heard {
                    Heard::Open => {
                        failures = 0;
                        self.live.set(true);
                    }
                    Heard::Text(text) => {
                        if let Ok(message) = serde_json::from_str(&text) {
                            self.hear(message);
                        }
                    }
                    Heard::Closed => break,
                }
            }
            drop(connection);
            if stop.get() {
                return;
            }
            self.live.set(false);
            // Nobody says any more when they go.
            self.people.update(HashMap::clear);
            self.typing.update(HashMap::clear);
            self.rings.update(Vec::clear);
            failures += 1;
            crate::sleep(500 << failures.min(5)).await;
        }
    }

    fn hear(self, message: Message) {
        match message {
            Message::Presence { people } => self.people.update(|all| {
                for (id, person) in people {
                    if person.state.is_empty() {
                        all.remove(&id);
                    } else {
                        all.insert(id, person);
                    }
                }
            }),
            Message::Typing {
                thread_id,
                sender,
                name,
                on,
                voice,
            } => {
                // Only WhatsApp's chats have an address of that form.
                let lasts = if thread_id.contains('@') {
                    TYPING
                } else {
                    TYPING_DISCORD
                };
                self.typing.update(|all| {
                    let typists = all.entry(thread_id.clone()).or_default();
                    typists.retain(|t| t.id != sender);
                    if on {
                        typists.push(Typist {
                            id: sender,
                            name,
                            voice,
                            until: now() + lasts,
                        });
                    }
                    if typists.is_empty() {
                        all.remove(&thread_id);
                    }
                });
                if on {
                    let expire = move || self.expire();
                    set_timeout(expire, Duration::from_millis(lasts as u64 + 50));
                }
            }
            Message::Ring(ring) => self.rings.update(|all| {
                all.retain(|r| (&r.account_id, &r.id) != (&ring.account_id, &ring.id));
                if ring.on {
                    all.push(ring);
                }
            }),
            Message::Picture { account_id, id } => self.pictures.update(|all| {
                *all.entry((account_id, id)).or_default() += 1;
            }),
        }
    }

    fn expire(self) {
        let past = move |t: &Typist| t.until <= now();
        let any = self
            .typing
            .try_with_untracked(|all| all.values().flatten().any(past));
        if any == Some(true) {
            self.typing.update(|all| {
                all.values_mut()
                    .for_each(|typists| typists.retain(|t| !past(t)));
                all.retain(|_, typists| !typists.is_empty());
            });
        }
    }

    fn say(self, value: Value) {
        self.socket.try_with_value(|socket| {
            if let Some(socket) = socket {
                socket::say(socket, &value);
            }
        });
    }

    // What others do.

    /// Who types in a chat, in words.
    pub fn typing(self, thread_id: &str, direct: bool) -> Option<String> {
        self.typing.with(|all| {
            all.get(thread_id)
                .and_then(|typists| typing_words(typists, direct))
        })
    }

    /// The other person of a direct chat, as far as they are known.
    pub fn person(self, thread_id: &str) -> Option<Person> {
        self.people.with(|all| all.get(thread_id).cloned())
    }

    /// The address of a picture, unless there is none.
    pub fn picture(self, face: &Face) -> Option<String> {
        if face.id.is_empty() {
            return None;
        }
        let key = (face.account.clone(), face.id.clone());
        let version = self.pictures.with(|all| all.get(&key).copied());
        let version = version.map(|n| n.to_string()).unwrap_or_default();
        let mut pairs = vec![
            ("accountId", face.account.as_str()),
            ("person", &face.id),
            ("kind", face.kind),
        ];
        if !version.is_empty() {
            pairs.push(("v", &version));
        }
        let address = format!("{BASE}/picture?{}", search_params(&pairs));
        let missing = self
            .missing
            .with_value(|m| m.get(&address).is_some_and(|until| *until > now()));
        (!missing).then_some(address)
    }

    pub fn no_picture(self, address: String) {
        self.missing.try_update_value(|m| {
            m.insert(address, now() + NO_PICTURE);
        });
    }

    // What this user does.

    /// The user writes in the open chat, or emptied the field.
    pub fn writes(self, thread_id: &str, empty: bool) {
        if empty {
            self.rests();
        } else {
            self.types(thread_id, false);
        }
    }

    pub fn records(self, thread_id: &str) {
        self.types(thread_id, true);
    }

    fn types(self, thread_id: &str, voice: bool) {
        let end = set_timeout_with_handle(move || self.rests(), REST).ok();
        let told = self.said.try_update_value(|said| {
            let before = said.take().filter(|s| s.thread_id == thread_id);
            if let Some(old) = before.as_ref().and_then(|s| s.end) {
                old.clear();
            }
            let fresh = before.as_ref().is_none_or(|s| now() - s.at >= AGAIN);
            *said = Some(Said {
                thread_id: thread_id.to_owned(),
                at: before.filter(|_| !fresh).map_or_else(now, |s| s.at),
                end,
            });
            fresh
        });
        if told == Some(true) {
            self.say(
                json!({ "type": "typing", "threadId": thread_id, "on": true, "voice": voice }),
            );
        }
    }

    /// Nothing more is being written: it was sent, dropped or left.
    pub fn rests(self) {
        let said = self.said.try_update_value(Option::take).flatten();
        if let Some(said) = said {
            if let Some(end) = said.end {
                end.clear();
            }
            self.say(json!({ "type": "typing", "threadId": said.thread_id, "on": false }));
        }
    }
}

fn in_front() -> bool {
    !document().hidden() && document().has_focus().unwrap_or(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typist(name: &str, voice: bool) -> Typist {
        Typist {
            id: name.into(),
            name: name.into(),
            voice,
            until: 0.0,
        }
    }

    #[test]
    fn typing_has_words() {
        let (ann, bo) = (typist("Ann", false), typist("Bo", true));
        let words = |list: &[Typist], direct| typing_words(list, direct);
        assert_eq!(words(&[], true), None);
        assert_eq!(words(&[ann.clone()], true).unwrap(), "Typing\u{2026}");
        assert_eq!(
            words(&[bo.clone()], true).unwrap(),
            "Recording audio\u{2026}"
        );
        assert_eq!(
            words(&[ann.clone()], false).unwrap(),
            "Ann is typing\u{2026}"
        );
        assert_eq!(
            words(&[bo.clone()], false).unwrap(),
            "Bo is recording audio\u{2026}"
        );
        assert_eq!(
            words(&[ann.clone(), bo.clone()], false).unwrap(),
            "Ann and Bo are typing\u{2026}"
        );
        assert_eq!(
            words(&[ann, bo, typist("", false)], false).unwrap(),
            "3 people are typing\u{2026}"
        );
        assert_eq!(
            words(&[typist("", false)], false).unwrap(),
            "Someone is typing\u{2026}"
        );
    }

    #[test]
    fn faces_need_someone() {
        assert_eq!(Face::person("a", ""), Face::default());
        assert_eq!(Face::phone("a", "call me"), Face::default());
        assert_eq!(
            Face::phone("a", "+1 555-0100").id,
            "15550100@s.whatsapp.net"
        );
    }
}
