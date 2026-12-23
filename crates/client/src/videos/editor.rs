//! Right panes (`EditorPane`) for Edit details (`PATCH videos/titles/{id}`) and Fix match
//! (`POST videos/identify` with optional online `GET videos/search`).

use std::collections::HashSet;

use leptos::prelude::*;
use leptos::task::spawn_local;
use serde_json::{Map, Value, json};

use super::model::{
    API, IdentifyResponse, OnlineSearchItem, OnlineSearchResponse, VideoTitleDetail,
    encode_uri_component,
};
use super::poster::VideoPoster;
use super::tmdb::TmdbNotice;
use crate::api::{self, BrowserSession};
use crate::icons::Icon;
use crate::settings::Segmented;
use crate::ui::EditorPane;

#[derive(Clone, Debug, PartialEq)]
pub enum FixTarget {
    Title {
        id: String,
        kind: String,
        name: String,
        year: u32,
    },
    Files {
        ids: Vec<String>,
        kind: String,
        name: String,
        year: u32,
        season: u32,
        number: u32,
        title: String,
    },
}

/// Edit title details right pane: edits `name`, `year`, `tagline`, `overview`, `genres`,
/// `director`, `studio`, `certification`, `released`; displays `locked` fields with unlock
/// toggles; handles 409 conflicts with reload.
#[component]
pub fn TitleEditorPane(
    session: BrowserSession,
    initial: VideoTitleDetail,
    on_saved: Callback<String>,
    on_close: Callback<()>,
) -> impl IntoView {
    let csrf_sv = StoredValue::new(session.csrf_token);
    let title_id = StoredValue::new(initial.title.id.clone());

    let revision = RwSignal::new(initial.title.revision);
    let locked: RwSignal<HashSet<String>> = RwSignal::new(initial.locked.iter().cloned().collect());
    let unlock: RwSignal<HashSet<String>> = RwSignal::new(HashSet::new());
    let dirty: RwSignal<HashSet<&'static str>> = RwSignal::new(HashSet::new());

    let name = RwSignal::new(initial.title.name.clone());
    let year = RwSignal::new(if initial.title.year > 0 {
        initial.title.year.to_string()
    } else {
        String::new()
    });
    let tagline = RwSignal::new(initial.tagline.clone());
    let overview = RwSignal::new(initial.overview.clone());
    let genres = RwSignal::new(initial.title.genres.join(", "));
    let director = RwSignal::new(initial.director.clone());
    let studio = RwSignal::new(initial.studio.clone());
    let certification = RwSignal::new(initial.certification.clone());
    let released = RwSignal::new(initial.released.clone());

    let busy = RwSignal::new(false);
    let error = RwSignal::new(String::new());
    let conflict = RwSignal::new(false);

    let is_dirty =
        Signal::derive(move || !dirty.with(HashSet::is_empty) || !unlock.with(HashSet::is_empty));

    let mark_dirty = move |field: &'static str| {
        dirty.update(|s| {
            s.insert(field);
        });
        unlock.update(|u| {
            u.remove(field);
        });
    };

    let toggle_unlock = move |field: &'static str| {
        unlock.update(|u| {
            if u.contains(field) {
                u.remove(field);
            } else {
                u.insert(field.to_owned());
            }
        });
    };

    let reload_title = move |_| {
        busy.set(true);
        error.set(String::new());
        let tid = title_id.get_value();
        spawn_local(async move {
            match api::get::<VideoTitleDetail>(&format!("{API}/titles/{tid}")).await {
                Ok(d) => {
                    let _ = revision.try_set(d.title.revision);
                    let _ = locked.try_set(d.locked.into_iter().collect());
                    let _ = unlock.try_set(HashSet::new());
                    let _ = dirty.try_set(HashSet::new());
                    let _ = name.try_set(d.title.name);
                    let _ = year.try_set(if d.title.year > 0 {
                        d.title.year.to_string()
                    } else {
                        String::new()
                    });
                    let _ = tagline.try_set(d.tagline);
                    let _ = overview.try_set(d.overview);
                    let _ = genres.try_set(d.title.genres.join(", "));
                    let _ = director.try_set(d.director);
                    let _ = studio.try_set(d.studio);
                    let _ = certification.try_set(d.certification);
                    let _ = released.try_set(d.released);
                    let _ = conflict.try_set(false);
                }
                Err(e) => {
                    let _ = error.try_set(e.message);
                }
            }
            let _ = busy.try_set(false);
        });
    };

    let submit = move |ev: web_sys::SubmitEvent| {
        ev.prevent_default();
        let changed = dirty.get_untracked();
        let to_unlock: Vec<String> = unlock.get_untracked().into_iter().collect();
        if changed.is_empty() && to_unlock.is_empty() {
            on_close.try_run(());
            return;
        }
        let mut fields = Map::new();
        for key in &changed {
            match *key {
                "name" => {
                    let v = name.get_untracked().trim().to_owned();
                    if v.is_empty() {
                        error.set("Title cannot be empty.".into());
                        return;
                    }
                    fields.insert("name".into(), json!(v));
                }
                "year" => {
                    let raw = year.get_untracked();
                    let trimmed = raw.trim();
                    let n = if trimmed.is_empty() {
                        0u64
                    } else {
                        match trimmed.parse::<u64>() {
                            Ok(n) if n <= 9999 => n,
                            _ => {
                                error.set("Year must be a number between 0 and 9999.".into());
                                return;
                            }
                        }
                    };
                    fields.insert("year".into(), json!(n));
                }
                "tagline" => {
                    fields.insert("tagline".into(), json!(tagline.get_untracked().trim()));
                }
                "overview" => {
                    fields.insert("overview".into(), json!(overview.get_untracked().trim()));
                }
                "genres" => {
                    let list: Vec<String> = genres
                        .get_untracked()
                        .split(',')
                        .map(|s| s.trim().to_owned())
                        .filter(|s| !s.is_empty())
                        .take(20)
                        .collect();
                    fields.insert("genres".into(), json!(list));
                }
                "director" => {
                    fields.insert("director".into(), json!(director.get_untracked().trim()));
                }
                "studio" => {
                    fields.insert("studio".into(), json!(studio.get_untracked().trim()));
                }
                "certification" => {
                    fields.insert(
                        "certification".into(),
                        json!(certification.get_untracked().trim()),
                    );
                }
                "released" => {
                    fields.insert("released".into(), json!(released.get_untracked().trim()));
                }
                _ => {}
            }
        }

        busy.set(true);
        error.set(String::new());
        conflict.set(false);
        let tid = title_id.get_value();
        let rev = revision.get_untracked();
        let csrf = csrf_sv.get_value();
        spawn_local(async move {
            let mut body = json!({
                "revision": rev,
                "fields": Value::Object(fields),
            });
            if !to_unlock.is_empty() {
                body["unlock"] = json!(to_unlock);
            }
            match api::send::<VideoTitleDetail>(
                &format!("{API}/titles/{tid}"),
                "PATCH",
                Some(body),
                &csrf,
            )
            .await
            {
                Ok(updated) => {
                    let _ = revision.try_set(updated.title.revision);
                    let _ = locked.try_set(updated.locked.into_iter().collect());
                    let _ = unlock.try_set(HashSet::new());
                    let _ = dirty.try_set(HashSet::new());
                    let _ = busy.try_set(false);
                    on_saved.try_run("Details saved.".into());
                    on_close.try_run(());
                }
                Err(e) => {
                    if e.status == 409 {
                        let _ = conflict.try_set(true);
                        let _ = error.try_set(
                            "This title was changed elsewhere. Reload to get the latest details."
                                .into(),
                        );
                    } else {
                        let _ = error.try_set(e.message);
                    }
                    let _ = busy.try_set(false);
                }
            }
        });
    };

    let lock_badge = move |field: &'static str| {
        move || {
            let is_locked = locked.with(|s| s.contains(field));
            let will_unlock = unlock.with(|u| u.contains(field));
            is_locked.then(|| {
                view! {
                    <button
                        type="button"
                        class=if will_unlock { "vid-lock-chip is-unlocking" } else { "vid-lock-chip" }
                        aria-pressed=will_unlock.to_string()
                        on:click=move |_| toggle_unlock(field)
                    >
                        <Icon name=if will_unlock { "unlock" } else { "lock" }/>
                        <span>{if will_unlock { "Will unlock" } else { "Locked \u{00b7} Unlock" }}</span>
                    </button>
                }
            })
        }
    };

    view! {
        <EditorPane title="Edit details" on_close=on_close dirty=is_dirty>
            <form class="vid-editor-form" on:submit=submit>
                <p class="vid-editor-hint">
                    "Fields you edit are locked so future library scans will not overwrite them. Unlock a field to give it back."
                </p>

                {move || (!error.get().is_empty()).then(|| view! {
                    <div class="vid-banner is-error" role="alert">
                        <Icon name="alert"/>
                        <div class="vid-banner-text">
                            <span>{error.get()}</span>
                        </div>
                        {conflict.get().then(|| view! {
                            <button
                                type="button"
                                class="secondary-button vid-sm-btn"
                                disabled=move || busy.get()
                                on:click=reload_title
                            >"Reload"</button>
                        })}
                    </div>
                })}

                <div class="vid-field-row">
                    <div class="vid-field">
                        <div class="vid-field-head">
                            <label for="vid-edit-name">"Title"</label>
                            {lock_badge("name")}
                        </div>
                        <input
                            id="vid-edit-name"
                            type="text"
                            maxlength="200"
                            required
                            autofocus
                            prop:value=move || name.get()
                            on:input=move |ev| {
                                name.set(event_target_value(&ev));
                                mark_dirty("name");
                            }
                        />
                    </div>
                    <div class="vid-field vid-field-year">
                        <div class="vid-field-head">
                            <label for="vid-edit-year">"Year"</label>
                            {lock_badge("year")}
                        </div>
                        <input
                            id="vid-edit-year"
                            type="text"
                            inputmode="numeric"
                            maxlength="4"
                            placeholder="2024"
                            prop:value=move || year.get()
                            on:input=move |ev| {
                                year.set(event_target_value(&ev));
                                mark_dirty("year");
                            }
                        />
                    </div>
                </div>

                <div class="vid-field">
                    <div class="vid-field-head">
                        <label for="vid-edit-tagline">"Tagline"</label>
                        {lock_badge("tagline")}
                    </div>
                    <input
                        id="vid-edit-tagline"
                        type="text"
                        maxlength="500"
                        prop:value=move || tagline.get()
                        on:input=move |ev| {
                            tagline.set(event_target_value(&ev));
                            mark_dirty("tagline");
                        }
                    />
                </div>

                <div class="vid-field">
                    <div class="vid-field-head">
                        <label for="vid-edit-overview">"Overview"</label>
                        {lock_badge("overview")}
                    </div>
                    <textarea
                        id="vid-edit-overview"
                        rows="4"
                        maxlength="10000"
                        prop:value=move || overview.get()
                        on:input=move |ev| {
                            overview.set(event_target_value(&ev));
                            mark_dirty("overview");
                        }
                    ></textarea>
                </div>

                <div class="vid-field">
                    <div class="vid-field-head">
                        <label for="vid-edit-genres">"Genres"</label>
                        {lock_badge("genres")}
                    </div>
                    <input
                        id="vid-edit-genres"
                        type="text"
                        maxlength="500"
                        placeholder="Drama, Science fiction"
                        prop:value=move || genres.get()
                        on:input=move |ev| {
                            genres.set(event_target_value(&ev));
                            mark_dirty("genres");
                        }
                    />
                </div>

                <div class="vid-field-row">
                    <div class="vid-field">
                        <div class="vid-field-head">
                            <label for="vid-edit-director">"Director"</label>
                            {lock_badge("director")}
                        </div>
                        <input
                            id="vid-edit-director"
                            type="text"
                            maxlength="500"
                            prop:value=move || director.get()
                            on:input=move |ev| {
                                director.set(event_target_value(&ev));
                                mark_dirty("director");
                            }
                        />
                    </div>
                    <div class="vid-field">
                        <div class="vid-field-head">
                            <label for="vid-edit-studio">"Studio"</label>
                            {lock_badge("studio")}
                        </div>
                        <input
                            id="vid-edit-studio"
                            type="text"
                            maxlength="500"
                            prop:value=move || studio.get()
                            on:input=move |ev| {
                                studio.set(event_target_value(&ev));
                                mark_dirty("studio");
                            }
                        />
                    </div>
                </div>

                <div class="vid-field-row">
                    <div class="vid-field">
                        <div class="vid-field-head">
                            <label for="vid-edit-cert">"Certification"</label>
                            {lock_badge("certification")}
                        </div>
                        <input
                            id="vid-edit-cert"
                            type="text"
                            maxlength="50"
                            placeholder="PG-13"
                            prop:value=move || certification.get()
                            on:input=move |ev| {
                                certification.set(event_target_value(&ev));
                                mark_dirty("certification");
                            }
                        />
                    </div>
                    <div class="vid-field">
                        <div class="vid-field-head">
                            <label for="vid-edit-released">"Released"</label>
                            {lock_badge("released")}
                        </div>
                        <input
                            id="vid-edit-released"
                            type="text"
                            maxlength="50"
                            placeholder="2024-05-12"
                            prop:value=move || released.get()
                            on:input=move |ev| {
                                released.set(event_target_value(&ev));
                                mark_dirty("released");
                            }
                        />
                    </div>
                </div>

                <div class="vid-editor-footer">
                    <button type="button" class="secondary-button">"Cancel"</button>
                    <button
                        type="submit"
                        class="primary-button"
                        disabled=move || busy.get() || !is_dirty.get()
                    >{move || if busy.get() { "Saving\u{2026}" } else { "Save details" }}</button>
                </div>
            </form>
        </EditorPane>
    }
}

/// Fix match right pane (`POST videos/identify`, plus `GET videos/search` when `online_video` is true).
#[component]
pub fn FixMatchPane(
    session: BrowserSession,
    target: FixTarget,
    online_video: bool,
    on_saved: Callback<(Option<String>, String)>,
    on_close: Callback<()>,
) -> impl IntoView {
    let csrf_sv = StoredValue::new(session.csrf_token);
    let target_sv = StoredValue::new(target.clone());

    let (init_kind, init_name, init_year, init_season, init_number, init_ep_title, is_files) =
        match &target {
            FixTarget::Title {
                kind, name, year, ..
            } => (
                if kind == "series" { "series" } else { "movie" }.to_owned(),
                name.clone(),
                if *year > 0 {
                    year.to_string()
                } else {
                    String::new()
                },
                String::new(),
                String::new(),
                String::new(),
                false,
            ),
            FixTarget::Files {
                kind,
                name,
                year,
                season,
                number,
                title,
                ..
            } => (
                if kind == "series" { "series" } else { "movie" }.to_owned(),
                name.clone(),
                if *year > 0 {
                    year.to_string()
                } else {
                    String::new()
                },
                if *season > 0 {
                    season.to_string()
                } else {
                    String::new()
                },
                if *number > 0 {
                    number.to_string()
                } else {
                    String::new()
                },
                title.clone(),
                true,
            ),
        };

    let kind = RwSignal::new(init_kind);
    let name = RwSignal::new(init_name);
    let year = RwSignal::new(init_year);
    let season = RwSignal::new(init_season);
    let number = RwSignal::new(init_number);
    let ep_title = RwSignal::new(init_ep_title);

    let search_results: RwSignal<Vec<OnlineSearchItem>> = RwSignal::new(Vec::new());
    let search_busy = RwSignal::new(false);
    let search_error = RwSignal::new(String::new());
    let searched = RwSignal::new(false);
    let selected_idx: RwSignal<Option<usize>> = RwSignal::new(None);
    let selected_info: RwSignal<Option<Value>> = RwSignal::new(None);

    let busy = RwSignal::new(false);
    let error = RwSignal::new(String::new());
    let changed = RwSignal::new(false);

    let run_search = move || {
        let q = name.get_untracked().trim().to_owned();
        if q.is_empty() {
            search_error.set("Enter a title to search.".into());
            return;
        }
        let k = kind.get_untracked();
        let y = year.get_untracked().trim().to_owned();
        let mut qs = vec![
            format!("kind={}", encode_uri_component(&k)),
            format!("query={}", encode_uri_component(&q)),
        ];
        if !y.is_empty() {
            qs.push(format!("year={}", encode_uri_component(&y)));
        }
        search_busy.set(true);
        search_error.set(String::new());
        selected_idx.set(None);
        selected_info.set(None);
        spawn_local(async move {
            match api::get::<OnlineSearchResponse>(&format!("{API}/search?{}", qs.join("&"))).await
            {
                Ok(resp) => {
                    let _ = search_results.try_set(resp.items);
                    let _ = searched.try_set(true);
                    let _ = search_busy.try_set(false);
                }
                Err(e) => {
                    let _ = search_error.try_set(e.message);
                    let _ = search_busy.try_set(false);
                }
            }
        });
    };

    let submit = move |ev: web_sys::SubmitEvent| {
        ev.prevent_default();
        let title_name = name.get_untracked().trim().to_owned();
        if title_name.is_empty() {
            error.set("Enter a name.".into());
            return;
        }
        let y_raw = year.get_untracked();
        let year_val = if y_raw.trim().is_empty() {
            0u64
        } else {
            match y_raw.trim().parse::<u64>() {
                Ok(n) if n <= 9999 => n,
                _ => {
                    error.set("Year must be a number between 0 and 9999.".into());
                    return;
                }
            }
        };
        let k = kind.get_untracked();
        let mut body = Map::new();
        match target_sv.get_value() {
            FixTarget::Title { id, .. } => {
                body.insert("titleId".into(), json!(id));
            }
            FixTarget::Files { ids, .. } => {
                body.insert("ids".into(), json!(ids));
            }
        }
        body.insert("kind".into(), json!(k));
        body.insert("name".into(), json!(title_name));
        if year_val > 0 {
            body.insert("year".into(), json!(year_val));
        }
        if is_files && k == "series" {
            let s_raw = season.get_untracked();
            if !s_raw.trim().is_empty() {
                match s_raw.trim().parse::<u64>() {
                    Ok(n) => {
                        body.insert("season".into(), json!(n));
                    }
                    Err(_) => {
                        error.set("Season must be a whole number.".into());
                        return;
                    }
                }
            }
            let n_raw = number.get_untracked();
            if !n_raw.trim().is_empty() {
                match n_raw.trim().parse::<u64>() {
                    Ok(n) => {
                        body.insert("number".into(), json!(n));
                    }
                    Err(_) => {
                        error.set("Episode number must be a whole number.".into());
                        return;
                    }
                }
            }
            let et = ep_title.get_untracked().trim().to_owned();
            if !et.is_empty() {
                body.insert("title".into(), json!(et));
            }
        }
        if let Some(info) = selected_info.get_untracked() {
            body.insert("info".into(), info);
        }

        busy.set(true);
        error.set(String::new());
        let csrf = csrf_sv.get_value();
        spawn_local(async move {
            match api::send::<IdentifyResponse>(
                &format!("{API}/identify"),
                "POST",
                Some(Value::Object(body)),
                &csrf,
            )
            .await
            {
                Ok(resp) => {
                    let _ = changed.try_set(false);
                    let _ = busy.try_set(false);
                    let next_id = resp.titles.into_iter().next();
                    on_saved.try_run((next_id, "Match updated.".into()));
                    on_close.try_run(());
                }
                Err(e) => {
                    let _ = error.try_set(e.message);
                    let _ = busy.try_set(false);
                }
            }
        });
    };

    view! {
        <EditorPane title="Fix match" on_close=on_close dirty=Signal::derive(move || changed.get())>
            <form class="vid-editor-form" on:submit=submit>
                {if !online_video {
                    view! {
                        <p class="vid-editor-hint">
                            "Online lookup is turned off on this server. Enter the title details below."
                        </p>
                    }.into_any()
                } else {
                    view! {
                        <p class="vid-editor-hint">
                            "Search online for a match, or enter the title details manually."
                        </p>
                    }.into_any()
                }}

                {move || (!error.get().is_empty()).then(|| view! {
                    <div class="vid-banner is-error" role="alert">
                        <Icon name="alert"/>
                        <span>{error.get()}</span>
                    </div>
                })}

                <div class="vid-field">
                    <span class="vid-field-label">"Type"</span>
                    <Segmented
                        label="Video type"
                        value=Signal::derive(move || kind.get())
                        options=vec![("movie", "Movie"), ("series", "Series")]
                        on_change=Callback::new(move |next: String| {
                            kind.set(next);
                            selected_idx.set(None);
                            selected_info.set(None);
                            changed.set(true);
                        })
                    />
                </div>

                <div class="vid-field-row">
                    <div class="vid-field">
                        <label for="vid-fix-name">"Name"</label>
                        <input
                            id="vid-fix-name"
                            type="text"
                            maxlength="200"
                            required
                            autofocus
                            prop:value=move || name.get()
                            on:input=move |ev| {
                                name.set(event_target_value(&ev));
                                selected_idx.set(None);
                                selected_info.set(None);
                                changed.set(true);
                            }
                        />
                    </div>
                    <div class="vid-field vid-field-year">
                        <label for="vid-fix-year">"Year"</label>
                        <input
                            id="vid-fix-year"
                            type="text"
                            inputmode="numeric"
                            maxlength="4"
                            placeholder="2024"
                            prop:value=move || year.get()
                            on:input=move |ev| {
                                year.set(event_target_value(&ev));
                                changed.set(true);
                            }
                        />
                    </div>
                </div>

                {move || (is_files && kind.get() == "series").then(|| view! {
                    <div class="vid-field-row">
                        <div class="vid-field">
                            <label for="vid-fix-season">"Season"</label>
                            <input
                                id="vid-fix-season"
                                type="text"
                                inputmode="numeric"
                                placeholder="1"
                                prop:value=move || season.get()
                                on:input=move |ev| {
                                    season.set(event_target_value(&ev));
                                    changed.set(true);
                                }
                            />
                        </div>
                        <div class="vid-field">
                            <label for="vid-fix-number">"Episode"</label>
                            <input
                                id="vid-fix-number"
                                type="text"
                                inputmode="numeric"
                                placeholder="1"
                                prop:value=move || number.get()
                                on:input=move |ev| {
                                    number.set(event_target_value(&ev));
                                    changed.set(true);
                                }
                            />
                        </div>
                    </div>
                    <div class="vid-field">
                        <label for="vid-fix-ep-title">"Episode title"</label>
                        <input
                            id="vid-fix-ep-title"
                            type="text"
                            maxlength="300"
                            placeholder="Optional"
                            prop:value=move || ep_title.get()
                            on:input=move |ev| {
                                ep_title.set(event_target_value(&ev));
                                changed.set(true);
                            }
                        />
                    </div>
                })}

                {online_video.then(|| view! {
                    <div class="vid-online-search-sec">
                        <div class="vid-online-search-bar">
                            <button
                                type="button"
                                class="secondary-button vid-sm-btn"
                                disabled=move || search_busy.get()
                                on:click=move |_| run_search()
                            >
                                <Icon name="search"/>
                                <span>{move || if search_busy.get() { "Searching\u{2026}" } else { "Search online" }}</span>
                            </button>
                            {move || selected_idx.get().map(|_| view! {
                                <span class="vid-pill is-ok">"Match selected"</span>
                            })}
                        </div>
                        {move || (!search_error.get().is_empty()).then(|| view! {
                            <p class="field-error" role="alert">{search_error.get()}</p>
                        })}
                        {move || {
                            let list = search_results.get();
                            if list.is_empty() {
                                return searched.get().then(|| view! {
                                    <p class="vid-editor-hint">"No online results found."</p>
                                }).into_any();
                            }
                            view! {
                                <div class="vid-search-results" role="listbox" aria-label="Online matches">
                                    {list.into_iter().enumerate().map(|(idx, item)| {
                                        let item_name = item.name.clone();
                                        let item_year = item.year;
                                        let item_info = item.info.clone();
                                        let art = item.art.clone().unwrap_or_default();
                                        view! {
                                            <button
                                                type="button"
                                                role="option"
                                                aria-selected=move || (selected_idx.get() == Some(idx)).to_string()
                                                class=move || if selected_idx.get() == Some(idx) { "vid-match-cand is-active" } else { "vid-match-cand" }
                                                on:click=move |_| {
                                                    selected_idx.set(Some(idx));
                                                    selected_info.set(Some(item_info.clone()));
                                                    name.set(item_name.clone());
                                                    if item_year > 0 {
                                                        year.set(item_year.to_string());
                                                    }
                                                    changed.set(true);
                                                }
                                            >
                                                <span class="vid-mini-poster">
                                                    <VideoPoster art=art title=item.name.clone() size="small" />
                                                </span>
                                                <span class="vid-match-cand-body">
                                                    <strong>
                                                        {if item.year > 0 {
                                                            format!("{} ({})", item.name, item.year)
                                                        } else {
                                                            item.name.clone()
                                                        }}
                                                    </strong>
                                                    {(!item.overview.is_empty()).then(|| view! {
                                                        <small>{item.overview.clone()}</small>
                                                    })}
                                                </span>
                                                {move || (selected_idx.get() == Some(idx)).then(|| view! {
                                                    <Icon name="check"/>
                                                })}
                                            </button>
                                        }
                                    }).collect_view()}
                                </div>
                            }.into_any()
                        }}
                        <TmdbNotice/>
                    </div>
                })}

                <div class="vid-editor-footer">
                    <button type="button" class="secondary-button">"Cancel"</button>
                    <button
                        type="submit"
                        class="primary-button"
                        disabled=move || busy.get()
                    >{move || if busy.get() { "Saving\u{2026}" } else { "Save match" }}</button>
                </div>
            </form>
        </EditorPane>
    }
}
