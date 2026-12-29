//! Mentioning people, roles and channels while writing.

use std::time::Duration;

use leptos::prelude::*;
use leptos::task::spawn_local;
use serde::Deserialize;

use super::super::{BASE, ChatAvatar, ChatRef, Face, account_of, search_params};
use crate::api;
use crate::icons::Icon;

/// What is being typed right before the caret: where it starts, its sign and the name so far.
pub(super) fn mention_at(before: &str, channels: bool) -> Option<(usize, char, &str)> {
    let (start, sign) = before
        .char_indices()
        .rev()
        .take(40)
        .find(|(_, c)| *c == '@' || channels && *c == '#')?;
    let open = before[..start]
        .chars()
        .next_back()
        .is_none_or(|c| c.is_whitespace() || c == '(');
    let name = &before[start + 1..];
    let one_line = !name.contains('\n') && !name.starts_with(' ');
    // Names have spaces, but a finished mention with more words after it is not one.
    (open && one_line && name.matches(' ').count() < 3).then_some((start, sign, name))
}

#[derive(Clone, Copy)]
pub(super) struct Mentions {
    thread_id: StoredValue<String>,
    pub items: RwSignal<Vec<ChatRef>>,
    pub at: RwSignal<usize>,
    /// Where the typed part starts and ends in the text.
    span: StoredValue<(usize, usize)>,
    ticket: StoredValue<u32>,
}

impl Mentions {
    pub fn new(thread_id: StoredValue<String>) -> Self {
        Self {
            thread_id,
            items: RwSignal::new(Vec::new()),
            at: RwSignal::new(0),
            span: StoredValue::new((0, 0)),
            ticket: StoredValue::new(0),
        }
    }

    pub fn close(self) {
        self.ticket.update_value(|t| *t += 1);
        if !self.items.with_untracked(Vec::is_empty) {
            self.items.set(Vec::new());
        }
    }

    /// Looks up what is typed before the caret, a byte index into the text.
    pub fn typed(self, text: &str, caret: usize, channels: bool) {
        let Some((start, sign, name)) = mention_at(&text[..caret], channels) else {
            self.close();
            return;
        };
        self.span.set_value((start, caret));
        self.ticket.update_value(|t| *t += 1);
        let ticket = self.ticket.get_value();
        let name = name.to_owned();
        set_timeout(
            move || {
                if self.ticket.try_get_value() != Some(ticket) {
                    return;
                }
                spawn_local(async move {
                    #[derive(Deserialize)]
                    struct Items {
                        items: Vec<ChatRef>,
                    }
                    let id = self.thread_id.get_value();
                    let found = api::get::<Items>(&format!(
                        "{BASE}/mentionable?{}",
                        search_params(&[("threadId", &id), ("q", &name)])
                    ))
                    .await;
                    if self.ticket.try_get_value() != Some(ticket) {
                        return;
                    }
                    let mut items = found.map(|f| f.items).unwrap_or_default();
                    items.retain(|r| (r.kind == "channel") == (sign == '#'));
                    items.truncate(8);
                    self.at.set(0);
                    self.items.set(items);
                });
            },
            Duration::from_millis(120),
        );
    }

    pub fn step(self, by: isize) {
        let len = self.items.with_untracked(Vec::len) as isize;
        if len > 0 {
            self.at
                .update(|at| *at = (*at as isize + by).rem_euclid(len) as usize);
        }
    }

    /// Takes one of the names: where it goes in the text, and what it is.
    pub fn take(self, index: usize) -> Option<((usize, usize), ChatRef)> {
        let chosen = self.items.with_untracked(|l| l.get(index).cloned())?;
        self.close();
        Some((self.span.get_value(), chosen))
    }
}

#[component]
pub(super) fn MentionList(mentions: Mentions, on_take: Callback<usize>) -> impl IntoView {
    view! {
        <div id="chat-mentions" class="chat-mentions-pop" role="listbox" aria-label="Mention">
            {move || mentions.items.get().into_iter().enumerate().map(|(i, r)| {
                let detail = match r.kind.as_str() {
                    "role" => "Role",
                    "everyone" if r.name == "here" => "Everyone who is online",
                    "everyone" => "Everyone in this chat",
                    _ => "",
                };
                let icon = match r.kind.as_str() {
                    "channel" => Some("hash"),
                    "user" => None,
                    _ => Some("contacts"),
                };
                view! {
                    <button
                        type="button"
                        id=format!("chat-mention-{i}")
                        role="option"
                        tabindex="-1"
                        aria-selected=move || (mentions.at.get() == i).to_string()
                        // The message field keeps the focus.
                        on:pointerdown=|e| e.prevent_default()
                        on:click=move |_| { on_take.try_run(i); }
                    >
                        {match icon {
                            Some(icon) => view! { <span class="chat-mention-icon" aria-hidden="true"><Icon name=icon/></span> }.into_any(),
                            None => view! { <ChatAvatar name=r.name.clone() group=false size="is-small" face=mentions.thread_id.with_value(|id| Face::person(account_of(id), &r.id))/> }.into_any(),
                        }}
                        <b>{r.name.clone()}</b>
                        {(!detail.is_empty()).then(|| view! { <small>{detail}</small> })}
                    </button>
                }
            }).collect_view()}
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_name_being_typed() {
        assert_eq!(mention_at("@", false), Some((0, '@', "")));
        assert_eq!(mention_at("Hi @An", false), Some((3, '@', "An")));
        assert_eq!(mention_at("@Ann Le", false), Some((0, '@', "Ann Le")));
        assert_eq!(mention_at("سلام @سا", false), Some((9, '@', "سا")));
        assert_eq!(mention_at("in #gen", true), Some((3, '#', "gen")));
        assert_eq!(mention_at("in #gen", false), None);
        assert_eq!(mention_at("me@example", false), None);
        assert_eq!(mention_at("@Ann\nand", false), None);
        assert_eq!(mention_at("@Ann do you want to", false), None);
    }
}
