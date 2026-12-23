//! Edit tags right pane (`EditorPane`): edit one or several owner files, write to file, and reset.

use std::collections::HashSet;

use leptos::prelude::*;
use leptos::task::spawn_local;
use serde_json::{Map, Value, json};

use super::cover::AudioCover;
use super::model::{API, AudioItemDetail, TagsResponse};
use crate::api::{self, BrowserSession};
use crate::icons::Icon;
use crate::ui::EditorPane;

#[derive(Clone, Default)]
struct TagFields {
    title: String,
    artist: String,
    album_artist: String,
    album: String,
    genre: String,
    year: String,
    disc: String,
    number: String,
    various: HashSet<&'static str>,
}

fn read_str_field(
    tags: &Map<String, Value>,
    key: &'static str,
    various: &mut HashSet<&'static str>,
) -> String {
    match tags.get(key) {
        Some(Value::Null) => {
            various.insert(key);
            String::new()
        }
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => {
            let v = n.as_u64().unwrap_or(0);
            if v == 0 { String::new() } else { v.to_string() }
        }
        _ => String::new(),
    }
}

#[component]
pub fn TagEditorPane(
    session: BrowserSession,
    ids: Vec<String>,
    on_saved: Callback<String>,
    on_close: Callback<()>,
) -> impl IntoView {
    let ids_sv = StoredValue::new(ids.clone());
    let csrf_sv = StoredValue::new(session.csrf_token);
    let count = ids.len();

    let loading = RwSignal::new(true);
    let load_error = RwSignal::new(String::new());
    let reload = RwSignal::new(0u32);
    let edited = RwSignal::new(false);
    let single_detail: RwSignal<Option<AudioItemDetail>> = RwSignal::new(None);

    let title = RwSignal::new(String::new());
    let artist = RwSignal::new(String::new());
    let album_artist = RwSignal::new(String::new());
    let album = RwSignal::new(String::new());
    let genre = RwSignal::new(String::new());
    let year = RwSignal::new(String::new());
    let disc = RwSignal::new(String::new());
    let number = RwSignal::new(String::new());
    let various: RwSignal<HashSet<&'static str>> = RwSignal::new(HashSet::new());
    let dirty_fields: RwSignal<HashSet<&'static str>> = RwSignal::new(HashSet::new());

    let busy = RwSignal::new(false);
    let write_busy = RwSignal::new(false);
    let action_error = RwSignal::new(String::new());
    let action_status = RwSignal::new(String::new());

    Effect::new(move |_| {
        let _ = reload.get();
        let ids = ids_sv.get_value();
        let csrf = csrf_sv.get_value();
        loading.set(true);
        load_error.set(String::new());
        action_error.set(String::new());
        spawn_local(async move {
            let tags_res = api::send::<TagsResponse>(
                &format!("{API}/tags"),
                "POST",
                Some(json!({ "ids": ids })),
                &csrf,
            )
            .await;
            let detail_res = if ids.len() == 1 {
                api::get::<AudioItemDetail>(&format!("{API}/items/{}", ids[0]))
                    .await
                    .ok()
            } else {
                None
            };
            match tags_res {
                Ok(resp) => {
                    let mut var = HashSet::new();
                    let f = TagFields {
                        title: read_str_field(&resp.tags, "title", &mut var),
                        artist: read_str_field(&resp.tags, "artist", &mut var),
                        album_artist: read_str_field(&resp.tags, "albumArtist", &mut var),
                        album: read_str_field(&resp.tags, "album", &mut var),
                        genre: read_str_field(&resp.tags, "genre", &mut var),
                        year: read_str_field(&resp.tags, "year", &mut var),
                        disc: read_str_field(&resp.tags, "disc", &mut var),
                        number: read_str_field(&resp.tags, "number", &mut var),
                        various: var,
                    };
                    let _ = title.try_set(f.title);
                    let _ = artist.try_set(f.artist);
                    let _ = album_artist.try_set(f.album_artist);
                    let _ = album.try_set(f.album);
                    let _ = genre.try_set(f.genre);
                    let _ = year.try_set(f.year);
                    let _ = disc.try_set(f.disc);
                    let _ = number.try_set(f.number);
                    let _ = various.try_set(f.various);
                    let _ = dirty_fields.try_set(HashSet::new());
                    let _ = edited.try_set(resp.edited);
                    let _ = single_detail.try_set(detail_res);
                    let _ = loading.try_set(false);
                }
                Err(e) => {
                    let _ = load_error.try_set(e.message);
                    let _ = loading.try_set(false);
                }
            }
        });
    });

    let mark_dirty = move |key: &'static str| {
        dirty_fields.update(|s| {
            s.insert(key);
        });
        various.update(|v| {
            v.remove(key);
        });
    };

    let is_dirty = Signal::derive(move || !dirty_fields.with(HashSet::is_empty));

    let save_tags = move |ev: web_sys::SubmitEvent| {
        ev.prevent_default();
        let changed = dirty_fields.get_untracked();
        if changed.is_empty() {
            on_close.try_run(());
            return;
        }
        let mut payload = Map::new();
        let parse_num = |raw: &str, label: &str| -> Result<u64, String> {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Ok(0);
            }
            trimmed
                .parse::<u64>()
                .map_err(|_| format!("{label} must be a whole number."))
        };
        for key in &changed {
            match *key {
                "title" => {
                    payload.insert("title".into(), json!(title.get_untracked().trim()));
                }
                "artist" => {
                    payload.insert("artist".into(), json!(artist.get_untracked().trim()));
                }
                "albumArtist" => {
                    payload.insert(
                        "albumArtist".into(),
                        json!(album_artist.get_untracked().trim()),
                    );
                }
                "album" => {
                    payload.insert("album".into(), json!(album.get_untracked().trim()));
                }
                "genre" => {
                    payload.insert("genre".into(), json!(genre.get_untracked().trim()));
                }
                "year" => match parse_num(&year.get_untracked(), "Year") {
                    Ok(n) => {
                        payload.insert("year".into(), json!(n));
                    }
                    Err(msg) => {
                        action_error.set(msg);
                        return;
                    }
                },
                "disc" => match parse_num(&disc.get_untracked(), "Disc") {
                    Ok(n) => {
                        payload.insert("disc".into(), json!(n));
                    }
                    Err(msg) => {
                        action_error.set(msg);
                        return;
                    }
                },
                "number" => match parse_num(&number.get_untracked(), "Track") {
                    Ok(n) => {
                        payload.insert("number".into(), json!(n));
                    }
                    Err(msg) => {
                        action_error.set(msg);
                        return;
                    }
                },
                _ => {}
            }
        }
        busy.set(true);
        action_error.set(String::new());
        action_status.set(String::new());
        let ids = ids_sv.get_value();
        let csrf = csrf_sv.get_value();
        spawn_local(async move {
            match api::send::<serde_json::Value>(
                &format!("{API}/tags"),
                "PATCH",
                Some(json!({ "ids": ids, "tags": Value::Object(payload) })),
                &csrf,
            )
            .await
            {
                Ok(_) => {
                    let _ = dirty_fields.try_set(HashSet::new());
                    let _ = edited.try_set(true);
                    let _ = busy.try_set(false);
                    on_saved.try_run("Tags saved in Dar.".into());
                }
                Err(e) => {
                    let _ = action_error.try_set(e.message);
                    let _ = busy.try_set(false);
                }
            }
        });
    };

    let write_to_file = move |_| {
        write_busy.set(true);
        action_error.set(String::new());
        action_status.set(String::new());
        let ids = ids_sv.get_value();
        let csrf = csrf_sv.get_value();
        spawn_local(async move {
            let mut written = 0usize;
            for id in &ids {
                match api::send::<serde_json::Value>(
                    &format!("{API}/items/{id}/writeTags"),
                    "POST",
                    Some(json!({})),
                    &csrf,
                )
                .await
                {
                    Ok(_) => written += 1,
                    Err(e) => {
                        let _ = action_error.try_set(e.message);
                        let _ = write_busy.try_set(false);
                        return;
                    }
                }
            }
            let msg = if written == 1 {
                "Wrote tags to file. A new version was saved in Files.".to_owned()
            } else {
                format!("Wrote tags to {written} files. New versions were saved in Files.")
            };
            let _ = action_status.try_set(msg.clone());
            let _ = write_busy.try_set(false);
            on_saved.try_run(msg);
        });
    };

    let reset_edits = move |_| {
        busy.set(true);
        action_error.set(String::new());
        action_status.set(String::new());
        let ids = ids_sv.get_value();
        let csrf = csrf_sv.get_value();
        spawn_local(async move {
            match api::send::<serde_json::Value>(
                &format!("{API}/resetEdits"),
                "POST",
                Some(json!({ "ids": ids })),
                &csrf,
            )
            .await
            {
                Ok(_) => {
                    let _ = busy.try_set(false);
                    let _ = reload.try_update(|n| *n += 1);
                    on_saved.try_run("Tag edits reset to file metadata.".into());
                }
                Err(e) => {
                    let _ = action_error.try_set(e.message);
                    let _ = busy.try_set(false);
                }
            }
        });
    };

    let pane_title = if count == 1 {
        "Edit tags".to_owned()
    } else {
        format!("Edit tags ({count} files)")
    };

    let placeholder_for = move |key: &'static str| {
        if various.with(|v| v.contains(key)) {
            "Various"
        } else {
            ""
        }
    };

    view! {
        <EditorPane title=pane_title on_close=on_close dirty=is_dirty>
            {move || {
                if loading.get() {
                    return view! { <p role="status">"Loading tags\u{2026}"</p> }.into_any();
                }
                let err = load_error.get();
                if !err.is_empty() {
                    return view! {
                        <div class="audio-inline-error" role="alert">
                            <p>{err}</p>
                            <button
                                type="button"
                                class="secondary-button"
                                on:click=move |_| reload.update(|n| *n += 1)
                            >"Try again"</button>
                        </div>
                    }.into_any();
                }
                view! {
                    <form class="audio-tags-form" on:submit=save_tags>
                        {move || single_detail.get().map(|d| view! {
                            <div class="audio-tags-file">
                                <div class="audio-tags-art">
                                    <AudioCover art=d.item.art title=d.item.title size="small" />
                                </div>
                                <div class="audio-tags-file-meta">
                                    <strong>{d.item.name}</strong>
                                    <small class="mono">{d.path}</small>
                                </div>
                            </div>
                        })}
                        {(count > 1).then(|| view! {
                            <p class="field-hint">
                                {format!("Editing {count} files. Fields marked \"Various\" stay unchanged unless you edit them.")}
                            </p>
                        })}

                        <label class="audio-field">
                            <span>"Title"</span>
                            <input
                                type="text"
                                maxlength="300"
                                placeholder=move || placeholder_for("title")
                                prop:value=move || title.get()
                                on:input=move |ev| {
                                    title.set(event_target_value(&ev));
                                    mark_dirty("title");
                                }
                            />
                        </label>

                        <div class="audio-field-row">
                            <label class="audio-field">
                                <span>"Artist"</span>
                                <input
                                    type="text"
                                    maxlength="300"
                                    placeholder=move || placeholder_for("artist")
                                    prop:value=move || artist.get()
                                    on:input=move |ev| {
                                        artist.set(event_target_value(&ev));
                                        mark_dirty("artist");
                                    }
                                />
                            </label>
                            <label class="audio-field">
                                <span>"Album artist"</span>
                                <input
                                    type="text"
                                    maxlength="300"
                                    placeholder=move || placeholder_for("albumArtist")
                                    prop:value=move || album_artist.get()
                                    on:input=move |ev| {
                                        album_artist.set(event_target_value(&ev));
                                        mark_dirty("albumArtist");
                                    }
                                />
                            </label>
                        </div>

                        <div class="audio-field-row">
                            <label class="audio-field">
                                <span>"Album"</span>
                                <input
                                    type="text"
                                    maxlength="300"
                                    placeholder=move || placeholder_for("album")
                                    prop:value=move || album.get()
                                    on:input=move |ev| {
                                        album.set(event_target_value(&ev));
                                        mark_dirty("album");
                                    }
                                />
                            </label>
                            <label class="audio-field">
                                <span>"Genre"</span>
                                <input
                                    type="text"
                                    maxlength="300"
                                    placeholder=move || placeholder_for("genre")
                                    prop:value=move || genre.get()
                                    on:input=move |ev| {
                                        genre.set(event_target_value(&ev));
                                        mark_dirty("genre");
                                    }
                                />
                            </label>
                        </div>

                        <div class="audio-field-row is-triple">
                            <label class="audio-field">
                                <span>"Year"</span>
                                <input
                                    type="text"
                                    inputmode="numeric"
                                    maxlength="10"
                                    placeholder=move || placeholder_for("year")
                                    prop:value=move || year.get()
                                    on:input=move |ev| {
                                        year.set(event_target_value(&ev));
                                        mark_dirty("year");
                                    }
                                />
                            </label>
                            <label class="audio-field">
                                <span>"Track"</span>
                                <input
                                    type="text"
                                    inputmode="numeric"
                                    maxlength="10"
                                    placeholder=move || placeholder_for("number")
                                    prop:value=move || number.get()
                                    on:input=move |ev| {
                                        number.set(event_target_value(&ev));
                                        mark_dirty("number");
                                    }
                                />
                            </label>
                            <label class="audio-field">
                                <span>"Disc"</span>
                                <input
                                    type="text"
                                    inputmode="numeric"
                                    maxlength="10"
                                    placeholder=move || placeholder_for("disc")
                                    prop:value=move || disc.get()
                                    on:input=move |ev| {
                                        disc.set(event_target_value(&ev));
                                        mark_dirty("disc");
                                    }
                                />
                            </label>
                        </div>

                        {move || (!action_error.get().is_empty()).then(|| view! {
                            <p class="error" role="alert">{action_error.get()}</p>
                        })}
                        {move || (!action_status.get().is_empty()).then(|| view! {
                            <p class="audio-tags-status" role="status">{action_status.get()}</p>
                        })}

                        <div class="audio-write-file-box">
                            <div class="audio-write-file-title">"File write-back"</div>
                            <p>
                                "Saving keeps changes in Dar without modifying the original file. Writing tags to the file creates a new version in Files that counts toward your storage quota."
                            </p>
                            <div class="audio-write-file-actions">
                                <button
                                    type="button"
                                    class="secondary-button"
                                    disabled=move || write_busy.get() || busy.get()
                                    on:click=write_to_file
                                >
                                    <Icon name="file"/>
                                    <span>{move || if write_busy.get() { "Writing\u{2026}" } else { "Write to file" }}</span>
                                </button>
                                <button
                                    type="button"
                                    class="text-button"
                                    disabled=move || !edited.get() || busy.get() || write_busy.get()
                                    on:click=reset_edits
                                >"Reset"</button>
                            </div>
                        </div>

                        <div class="audio-tags-foot">
                            <button type="button" class="secondary-button">"Cancel"</button>
                            <button
                                type="submit"
                                class="primary-button"
                                disabled=move || busy.get() || !is_dirty.get()
                            >
                                {move || if busy.get() { "Saving\u{2026}" } else { "Save in Dar" }}
                            </button>
                        </div>
                    </form>
                }.into_any()
            }}
        </EditorPane>
    }
}
