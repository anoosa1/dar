//! Find in the open thread. Older messages load first, so nothing is missed.

use leptos::html;
use leptos::prelude::*;
use leptos::task::spawn_local;

use super::store::{Kind, Pcs};
use crate::icons::Icon;

/// `found` becomes the entry to show.
#[component]
pub fn Find(pcs: Pcs, found: RwSignal<Option<String>>, on_close: Callback<()>) -> impl IntoView {
    let field = NodeRef::<html::Input>::new();
    let query = RwSignal::new(String::new());
    let at = RwSignal::new(0usize);
    let loading = RwSignal::new(true);
    Effect::new(move |_| {
        if let Some(field) = field.get() {
            let _ = field.focus();
        }
    });
    spawn_local(async move {
        while pcs.next_before.try_get_untracked().flatten().is_some() {
            if pcs.earlier().await.is_err() {
                break;
            }
        }
        loading.try_set(false);
    });
    let matches = Memo::new(move |_| {
        let query = query.with(|q| q.trim().to_lowercase());
        if query.is_empty() {
            return Vec::new();
        }
        pcs.rows.with(|rows| {
            rows.iter()
                .filter(|r| r.parent.is_none())
                .filter(|r| matches!(r.kind, Kind::User | Kind::Text | Kind::Plan))
                .filter(|r| {
                    r.entry.with_untracked(|e| {
                        super::entries::text_of(e).to_lowercase().contains(&query)
                    })
                })
                .map(|r| r.id.clone())
                .collect::<Vec<_>>()
        })
    });
    // The newest match first: that is where the user reads.
    Effect::new(move |_| {
        let next =
            matches.with(|m| (!m.is_empty()).then(|| m[m.len() - 1 - at.get() % m.len()].clone()));
        found.set(next);
    });
    on_cleanup(move || {
        found.try_set(None);
    });
    let step = move |forward: bool| {
        let len = matches.with_untracked(Vec::len);
        if len > 0 {
            at.update(|n| *n = (*n + if forward { len - 1 } else { 1 }) % len);
        }
    };
    view! {
        <div class="agent-find">
            <Icon name="search"/>
            <input node_ref=field type="search" aria-label="Find in thread" placeholder="Find in this thread"
                prop:value=query
                on:input=move |e| { query.set(event_target_value(&e)); at.set(0); }
                on:keydown=move |e| match e.key().as_str() {
                    "Escape" => { e.prevent_default(); e.stop_propagation(); on_close.run(()); }
                    "Enter" => { e.prevent_default(); step(e.shift_key()); }
                    _ => {}
                }/>
            <span role="status">{move || {
                let len = matches.with(Vec::len);
                if len > 0 {
                    format!("{} / {len}", len - at.get() % len)
                } else if loading.get() {
                    "Loading\u{2026}".into()
                } else if query.with(|q| !q.trim().is_empty()) {
                    "No matches".into()
                } else {
                    String::new()
                }
            }}</span>
            <button type="button" class="icon-button pc-up" aria-label="Previous match" disabled=move || matches.with(Vec::is_empty) on:click=move |_| step(false)><Icon name="chevron"/></button>
            <button type="button" class="icon-button pc-down" aria-label="Next match" disabled=move || matches.with(Vec::is_empty) on:click=move |_| step(true)><Icon name="chevron"/></button>
            <button type="button" class="icon-button" aria-label="Close find" on:click=move |_| on_close.run(())><Icon name="close"/></button>
        </div>
    }
}
