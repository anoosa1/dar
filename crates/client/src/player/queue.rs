//! Queue panel: jump, drag-and-drop or keyboard reorder, remove, clear, and save as playlist.

use leptos::prelude::*;
use leptos::task::spawn_local;
use serde_json::json;

use super::{PlayerCover, art_small, format_time};
use crate::api::{self, BrowserSession};
use crate::icons::Icon;
use crate::player::use_player;
use crate::ui::{Dialog, window};

#[component]
pub fn QueuePanel() -> impl IntoView {
    let player = use_player();
    let dragging_key: RwSignal<Option<u32>> = RwSignal::new(None);
    let drag_over_key: RwSignal<Option<u32>> = RwSignal::new(None);
    let save_open = RwSignal::new(false);
    let save_name = RwSignal::new(String::new());
    let save_busy = RwSignal::new(false);
    let save_error = RwSignal::new(String::new());
    let save_notice = RwSignal::new(String::new());

    let submit_save = move |ev: web_sys::SubmitEvent| {
        ev.prevent_default();
        let name = save_name.get_untracked().trim().to_owned();
        if name.is_empty() {
            save_error.set("Enter a playlist name.".into());
            return;
        }
        let ids: Vec<String> = player
            .queue
            .with_untracked(|q| q.iter().map(|t| t.id.clone()).collect());
        if ids.is_empty() {
            save_error.set("The queue is empty.".into());
            return;
        }
        save_busy.set(true);
        save_error.set(String::new());
        spawn_local(async move {
            let session = match api::get::<BrowserSession>("/api/v1/auth/session").await {
                Ok(s) => s,
                Err(e) => {
                    let _ = save_error.try_set(e.message);
                    let _ = save_busy.try_set(false);
                    return;
                }
            };
            let res = api::send::<serde_json::Value>(
                "/api/v1/audio/lists",
                "POST",
                Some(json!({ "name": name, "ids": ids })),
                &session.csrf_token,
            )
            .await;
            match res {
                Ok(_) => {
                    let _ = save_open.try_set(false);
                    let _ = save_name.try_set(String::new());
                    let _ = save_notice.try_set(format!("Saved playlist \"{name}\"."));
                    if let Ok(ev) = web_sys::Event::new("dar:audio-lists") {
                        let _ = window().dispatch_event(&ev);
                    }
                }
                Err(e) => {
                    let _ = save_error.try_set(e.message);
                }
            }
            let _ = save_busy.try_set(false);
        });
    };

    let queue_len = Memo::new(move |_| player.queue.with(Vec::len));

    view! {
        <div class="pb-queue-panel">
            <div class="pb-queue-actions">
                <span class="pb-queue-count num">
                    {move || {
                        let n = queue_len.get();
                        if n == 1 { "1 track".to_owned() } else { format!("{n} tracks") }
                    }}
                </span>
                <div class="pb-queue-btns">
                    <button
                        type="button"
                        class="pb-text-btn"
                        disabled={move || queue_len.get() == 0}
                        on:click=move |_| {
                            save_error.set(String::new());
                            save_notice.set(String::new());
                            save_name.set(String::new());
                            save_open.set(true);
                        }
                    >
                        <Icon name="plus" class="pb-ic-xs"/>
                        <span>"Save as playlist"</span>
                    </button>
                    <button
                        type="button"
                        class="pb-text-btn is-danger"
                        disabled={move || queue_len.get() == 0}
                        on:click=move |_| player.clear()
                    >
                        <span>"Clear"</span>
                    </button>
                </div>
            </div>

            {move || (!save_notice.get().is_empty()).then(|| view! {
                <p class="pb-inline-status" role="status">{save_notice.get()}</p>
            })}

            <div class="pb-queue-list" role="list" aria-label="Playback queue">
                <Show
                    when=move || { queue_len.get() > 0 }
                    fallback=move || view! {
                        <p class="pb-panel-empty">"The queue is empty."</p>
                    }
                >
                    <For
                        each=move || {
                            let tracks = player.queue.get();
                            let len = tracks.len();
                            tracks
                                .into_iter()
                                .enumerate()
                                .map(move |(idx, track)| (idx, len, track))
                        }
                        key=|(_, _, track)| track.key
                        children=move |(idx, len, track)| {
                            let key = track.key;
                            let title_for_aria = track.title.clone();
                            let title_up = title_for_aria.clone();
                            let title_down = title_for_aria.clone();
                            let title_rem = title_for_aria.clone();
                            let is_current = Memo::new(move |_| {
                                player.current.with(|c| c.as_ref().is_some_and(|t| t.key == key))
                            });
                            let art = art_small(&track.art);
                            let seed = format!("{}{}", track.album, track.title);
                            view! {
                                <div
                                    role="listitem"
                                    class=move || {
                                        let mut cls = String::from("pb-queue-row");
                                        if is_current.get() {
                                            cls.push_str(" is-current");
                                        }
                                        if dragging_key.get() == Some(key) {
                                            cls.push_str(" is-dragging");
                                        }
                                        if drag_over_key.get() == Some(key) {
                                            cls.push_str(" is-drag-over");
                                        }
                                        cls
                                    }
                                    draggable="true"
                                    on:dragstart=move |ev| {
                                        dragging_key.set(Some(key));
                                        if let Some(dt) = ev.data_transfer() {
                                            let _ = dt.set_data("text/plain", &key.to_string());
                                            dt.set_effect_allowed("move");
                                        }
                                    }
                                    on:dragend=move |_| {
                                        dragging_key.set(None);
                                        drag_over_key.set(None);
                                    }
                                    on:dragover=move |ev| {
                                        ev.prevent_default();
                                        if dragging_key.get_untracked() != Some(key) {
                                            drag_over_key.set(Some(key));
                                        }
                                    }
                                    on:dragleave=move |_| {
                                        if drag_over_key.get_untracked() == Some(key) {
                                            drag_over_key.set(None);
                                        }
                                    }
                                    on:drop=move |ev| {
                                        ev.prevent_default();
                                        if let Some(from) = dragging_key.get_untracked()
                                            && from != key
                                        {
                                            player.reorder(from, Some(key));
                                        }
                                        dragging_key.set(None);
                                        drag_over_key.set(None);
                                    }
                                >
                                    <span class="pb-drag-grip" aria-hidden="true">
                                        <Icon name="grip" class="pb-ic-xs"/>
                                    </span>
                                    <button
                                        type="button"
                                        class="pb-queue-jump"
                                        aria-current=move || is_current.get().then_some("true")
                                        on:click=move |_| player.jump(key)
                                    >
                                        <span class="pb-queue-thumb">
                                            <PlayerCover art=art seed=seed alt="" />
                                        </span>
                                        <span class="pb-queue-meta">
                                            <strong class="pb-queue-title">{track.title.clone()}</strong>
                                            <small class="pb-queue-sub">
                                                {if track.artist.is_empty() { track.album.clone() } else { track.artist.clone() }}
                                            </small>
                                        </span>
                                        <span class="pb-queue-dur num">{format_time(track.duration)}</span>
                                    </button>
                                    <div class="pb-queue-row-ctrls">
                                        <button
                                            type="button"
                                            class="pb-mini-btn"
                                            disabled={idx == 0}
                                            aria-label=format!("Move {title_up} up in queue")
                                            on:click=move |_| {
                                                let prev_key = player.queue.with_untracked(|q| {
                                                    let pos = q.iter().position(|t| t.key == key)?;
                                                    pos.checked_sub(1).and_then(|p| q.get(p)).map(|t| t.key)
                                                });
                                                if let Some(before) = prev_key {
                                                    player.reorder(key, Some(before));
                                                }
                                            }
                                        >
                                            <Icon name="arrowUp" class="pb-ic-xs"/>
                                        </button>
                                        <button
                                            type="button"
                                            class="pb-mini-btn"
                                            disabled={idx + 1 >= len}
                                            aria-label=format!("Move {title_down} down in queue")
                                            on:click=move |_| {
                                                let after_key = player.queue.with_untracked(|q| {
                                                    let pos = q.iter().position(|t| t.key == key)?;
                                                    if pos + 1 >= q.len() {
                                                        return None;
                                                    }
                                                    Some(q.get(pos + 2).map(|t| t.key))
                                                });
                                                if let Some(before) = after_key {
                                                    player.reorder(key, before);
                                                }
                                            }
                                        >
                                            <Icon name="arrowDown" class="pb-ic-xs"/>
                                        </button>
                                        <button
                                            type="button"
                                            class="pb-mini-btn"
                                            aria-label=format!("Remove {title_rem} from queue")
                                            on:click=move |_| player.remove(key)
                                        >
                                            <Icon name="close" class="pb-ic-xs"/>
                                        </button>
                                    </div>
                                </div>
                            }
                        }
                    />
                </Show>
            </div>

            <Show when=move || save_open.get()>
                <Dialog
                    title="Save queue as playlist"
                    on_close=Callback::new(move |_| save_open.set(false))
                >
                    <form class="pb-save-pl-form" on:submit=submit_save>
                        <label>
                            "Playlist name"
                            <input
                                type="text"
                                maxlength="200"
                                required
                                autofocus
                                placeholder="Evening queue"
                                prop:value=move || save_name.get()
                                on:input=move |ev| save_name.set(event_target_value(&ev))
                            />
                        </label>
                        {move || (!save_error.get().is_empty()).then(|| view! {
                            <p class="error" role="alert">{save_error.get()}</p>
                        })}
                        <div class="dialog-actions">
                            <button
                                type="button"
                                class="secondary-button"
                                on:click=move |_| save_open.set(false)
                            >"Cancel"</button>
                            <button
                                type="submit"
                                class="primary-button"
                                disabled=move || save_busy.get()
                            >
                                {move || if save_busy.get() { "Saving\u{2026}" } else { "Save playlist" }}
                            </button>
                        </div>
                    </form>
                </Dialog>
            </Show>
        </div>
    }
}
