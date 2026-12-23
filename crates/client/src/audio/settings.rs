//! Audio settings sheet: the four library folders, ReplayGain loudness, and keyboard shortcuts.

use leptos::prelude::*;
use serde_json::{Value, json};

use super::model::{
    AudioOverview, DEFAULT_BOOKS_FOLDER, DEFAULT_MUSIC_FOLDER, DEFAULT_PODCASTS_FOLDER,
    DEFAULT_RECORDINGS_FOLDER, folder_parts, section_folder_path,
};
use crate::api::BrowserSession;
use crate::settings::{SaveProblems, Saver, Segmented, SettingRow, SettingsSheet};

#[component]
fn FolderRow(
    saver: Saver,
    overview: RwSignal<Option<AudioOverview>>,
    pref_key: &'static str,
    section: &'static str,
    default_path: &'static str,
    label: &'static str,
    hint: &'static str,
) -> impl IntoView {
    let draft: RwSignal<Option<String>> = RwSignal::new(None);
    let saved = Memo::new(move |_| {
        saver
            .value(pref_key)
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                overview.with(|ov| {
                    ov.as_ref()
                        .map(|o| section_folder_path(o, section, default_path).to_owned())
                })
            })
            .unwrap_or_else(|| default_path.to_owned())
    });
    let value = Memo::new(move |_| draft.get().unwrap_or_else(|| saved.get()));
    let valid = Memo::new(move |_| folder_parts(&value.get()).is_some());

    view! {
        <SettingRow label=label hint=hint state=saver.state(pref_key) stacked=true>
            <form
                class="audio-folder-form"
                on:submit=move |ev| {
                    ev.prevent_default();
                    if let Some(parts) = folder_parts(&value.get_untracked()) {
                        let joined = parts.join("/");
                        draft.set(None);
                        saver.change(
                            pref_key,
                            json!(joined.clone()),
                            format!("{label} set to {joined}"),
                            true,
                        );
                    }
                }
            >
                <label>
                    <span class="sr-only">{label}</span>
                    <input
                        type="text"
                        maxlength="500"
                        prop:value=move || value.get()
                        on:input=move |ev| draft.set(Some(event_target_value(&ev)))
                        aria-invalid=move || (!valid.get()).to_string()
                    />
                </label>
                <button
                    type="submit"
                    class="secondary-button"
                    disabled=move || !valid.get() || value.get() == saved.get()
                >"Save"</button>
            </form>
            {move || (!valid.get()).then(|| view! {
                <p class="field-error" role="alert">
                    {format!("Use folder names separated by /, like {default_path}.")}
                </p>
            })}
        </SettingRow>
    }
}

#[component]
pub fn AudioSettings(
    session: BrowserSession,
    overview: RwSignal<Option<AudioOverview>>,
    on_close: Callback<()>,
) -> impl IntoView {
    let saver = Saver::new(session);
    let section = RwSignal::new("General");

    let loudness = Signal::derive(move || {
        saver
            .value("audioLoudness")
            .as_str()
            .unwrap_or("album")
            .to_owned()
    });

    view! {
        <SettingsSheet
            title="Audio settings"
            icon="headphones"
            sections=vec!["General", "Keyboard shortcuts"]
            section=section
            on_close=on_close
            notice=saver.notice
        >
            <SaveProblems saver=saver/>
            {move || match section.get() {
                "Keyboard shortcuts" => view! {
                    <dl class="ui-shortcuts">
                        <dt>"Ctrl / Cmd K"</dt><dd>"Search all apps"</dd>
                        <dt>"Space"</dt><dd>"Play or pause outside text fields"</dd>
                        <dt>"Escape"</dt><dd>"Close menus, queue, lyrics, editor, or settings"</dd>
                        <dt>"Tab / Shift Tab"</dt><dd>"Move between controls"</dd>
                    </dl>
                }.into_any(),
                _ if saver.preferences.with(Option::is_none) => view! {
                    <p role="status">"Loading settings\u{2026}"</p>
                }.into_any(),
                _ => view! {
                    <section class="settings-group" aria-label="Folders">
                        <h3>"Library folders"</h3>
                        <FolderRow
                            saver=saver
                            overview=overview
                            pref_key="audioMusicFolder"
                            section="music"
                            default_path=DEFAULT_MUSIC_FOLDER
                            label="Music folder"
                            hint="Albums, artists, and songs indexed from this Files folder."
                        />
                        <FolderRow
                            saver=saver
                            overview=overview
                            pref_key="audioBooksFolder"
                            section="audiobooks"
                            default_path=DEFAULT_BOOKS_FOLDER
                            label="Audiobooks folder"
                            hint="M4B chapter books and multi-file audiobooks."
                        />
                        <FolderRow
                            saver=saver
                            overview=overview
                            pref_key="audioRecordingsFolder"
                            section="recordings"
                            default_path=DEFAULT_RECORDINGS_FOLDER
                            label="Recordings folder"
                            hint="Loose voice memos and recordings grouped by folder."
                        />
                        <FolderRow
                            saver=saver
                            overview=overview
                            pref_key="audioPodcastsFolder"
                            section="podcasts"
                            default_path=DEFAULT_PODCASTS_FOLDER
                            label="Podcasts folder"
                            hint="Downloaded podcast episodes in Files."
                        />
                    </section>
                    <section class="settings-group" aria-label="Playback">
                        <h3>"Playback"</h3>
                        <SettingRow
                            label="Loudness"
                            hint="Apply ReplayGain tags to keep volume consistent without clipping."
                            state=saver.state("audioLoudness")
                            stacked=true
                        >
                            <Segmented
                                label="Loudness"
                                value=loudness
                                options=vec![("off", "Off"), ("track", "Track"), ("album", "Album")]
                                on_change=Callback::new(move |next: String| {
                                    let desc = match next.as_str() {
                                        "off" => "Loudness normalization turned off",
                                        "track" => "Loudness set to per-track ReplayGain",
                                        _ => "Loudness set to per-album ReplayGain",
                                    };
                                    saver.change("audioLoudness", Value::String(next), desc.into(), true);
                                })
                            />
                        </SettingRow>
                    </section>
                }.into_any(),
            }}
        </SettingsSheet>
    }
}
