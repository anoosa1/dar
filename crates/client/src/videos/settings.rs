//! Videos settings sheet (`SettingsSheet`): three library folders, quality, subtitles,
//! subtitle size, autoplay, intro skipping, keyboard shortcuts, and TMDB notice when online.

use leptos::prelude::*;
use serde_json::{Value, json};

use super::model::{
    DEFAULT_HOME_FOLDER, DEFAULT_MOVIES_FOLDER, DEFAULT_SERIES_FOLDER, VideoOverview, folder_parts,
    section_folder_path,
};
use super::tmdb::TmdbNotice;
use crate::api::BrowserSession;
use crate::settings::{SaveProblems, Saver, Segmented, SettingRow, SettingSwitch, SettingsSheet};
use crate::ui::Select;

#[component]
fn FolderRow(
    saver: Saver,
    overview: RwSignal<Option<VideoOverview>>,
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
                class="vid-folder-form"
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
pub fn VideosSettings(
    session: BrowserSession,
    overview: RwSignal<Option<VideoOverview>>,
    on_close: Callback<()>,
) -> impl IntoView {
    let saver = Saver::new(session);
    let section = RwSignal::new("General");

    let quality_sig = RwSignal::new("original".to_owned());
    Effect::new(move |_| {
        let q = saver
            .value("videosQuality")
            .as_str()
            .unwrap_or("original")
            .to_owned();
        if quality_sig.get_untracked() != q {
            quality_sig.set(q);
        }
    });

    let subtitles = Signal::derive(move || {
        saver
            .value("videosSubtitles")
            .as_str()
            .unwrap_or("forced")
            .to_owned()
    });

    let subtitle_size = Signal::derive(move || {
        saver
            .value("videosSubtitleSize")
            .as_str()
            .unwrap_or("md")
            .to_owned()
    });

    let autoplay = Signal::derive(move || saver.value("videosAutoplay").as_bool().unwrap_or(true));

    let intros = Signal::derive(move || {
        saver
            .value("videosIntros")
            .as_str()
            .unwrap_or("button")
            .to_owned()
    });

    let online_video =
        Memo::new(move |_| overview.with(|ov| ov.as_ref().is_some_and(|o| o.online.video)));

    view! {
        <SettingsSheet
            title="Videos settings"
            icon="video"
            sections=vec!["General", "Keyboard shortcuts"]
            section=section
            on_close=on_close
            notice=saver.notice
        >
            <SaveProblems saver=saver/>
            {move || match section.get() {
                "Keyboard shortcuts" => view! {
                    <dl class="ui-shortcuts">
                        <dt>"Space / K"</dt><dd>"Play or pause video"</dd>
                        <dt>"Left / Right"</dt><dd>"Seek back or forward 5 seconds"</dd>
                        <dt>"J / L"</dt><dd>"Seek back or forward 10 seconds"</dd>
                        <dt>"Up / Down"</dt><dd>"Raise or lower volume"</dd>
                        <dt>"M"</dt><dd>"Mute or unmute"</dd>
                        <dt>"F"</dt><dd>"Toggle full screen"</dd>
                        <dt>"C"</dt><dd>"Toggle or cycle subtitles"</dd>
                        <dt>"N"</dt><dd>"Play next episode"</dd>
                        <dt>"0\u{2013}9"</dt><dd>"Jump to 0%\u{2013}90% of the video"</dd>
                        <dt>"Escape"</dt><dd>"Close open menus, player, editor, or settings"</dd>
                        <dt>"Ctrl / Cmd K"</dt><dd>"Search all apps"</dd>
                    </dl>
                }.into_any(),
                _ if saver.preferences.with(Option::is_none) => view! {
                    <p role="status">"Loading settings\u{2026}"</p>
                }.into_any(),
                _ => view! {
                    <section class="settings-group" aria-label="Library folders">
                        <h3>"Library folders"</h3>
                        <FolderRow
                            saver=saver
                            overview=overview
                            pref_key="videosMoviesFolder"
                            section="movies"
                            default_path=DEFAULT_MOVIES_FOLDER
                            label="Movies folder"
                            hint="Movies and local posters or .nfo sidecars indexed from Files."
                        />
                        <FolderRow
                            saver=saver
                            overview=overview
                            pref_key="videosSeriesFolder"
                            section="series"
                            default_path=DEFAULT_SERIES_FOLDER
                            label="Series folder"
                            hint="Series organized by show and season folders in Files."
                        />
                        <FolderRow
                            saver=saver
                            overview=overview
                            pref_key="videosHomeFolder"
                            section="home"
                            default_path=DEFAULT_HOME_FOLDER
                            label="Home videos folder"
                            hint="Personal clips browsed by folder."
                        />
                    </section>

                    <section class="settings-group" aria-label="Playback">
                        <h3>"Playback"</h3>
                        <SettingRow
                            label="Preferred quality"
                            hint="Original plays directly when your browser supports the file."
                            state=saver.state("videosQuality")
                        >
                            <Select
                                aria_label="Preferred quality"
                                value=quality_sig
                                options=vec![
                                    ("original".into(), "Original".into()),
                                    ("1080".into(), "1080p".into()),
                                    ("720".into(), "720p".into()),
                                    ("480".into(), "480p".into()),
                                    ("360".into(), "360p".into()),
                                ]
                                on_change=Callback::new(move |next: String| {
                                    let desc = if next == "original" {
                                        "Preferred quality set to Original".to_owned()
                                    } else {
                                        format!("Preferred quality set to {next}p")
                                    };
                                    saver.change("videosQuality", Value::String(next), desc, true);
                                })
                            />
                        </SettingRow>

                        <SettingRow
                            label="Subtitles"
                            hint="Which subtitle tracks turn on when playback starts."
                            state=saver.state("videosSubtitles")
                            stacked=true
                        >
                            <Segmented
                                label="Subtitles"
                                value=subtitles
                                options=vec![("off", "Off"), ("forced", "Forced"), ("always", "Always")]
                                on_change=Callback::new(move |next: String| {
                                    let desc = match next.as_str() {
                                        "off" => "Default subtitles turned off",
                                        "always" => "Subtitles turned on automatically",
                                        _ => "Forced subtitles enabled by default",
                                    };
                                    saver.change("videosSubtitles", Value::String(next), desc.into(), true);
                                })
                            />
                        </SettingRow>

                        <SettingRow
                            label="Subtitle size"
                            hint="Size of rendered text subtitle captions."
                            state=saver.state("videosSubtitleSize")
                            stacked=true
                        >
                            <Segmented
                                label="Subtitle size"
                                value=subtitle_size
                                options=vec![("sm", "Small"), ("md", "Medium"), ("lg", "Large")]
                                on_change=Callback::new(move |next: String| {
                                    let desc = match next.as_str() {
                                        "sm" => "Subtitle size set to Small",
                                        "lg" => "Subtitle size set to Large",
                                        _ => "Subtitle size set to Medium",
                                    };
                                    saver.change("videosSubtitleSize", Value::String(next), desc.into(), true);
                                })
                            />
                        </SettingRow>

                        <SettingSwitch
                            label="Auto-play next episode"
                            hint="Start a 10-second countdown to the next episode at credits or end."
                            state=saver.state("videosAutoplay")
                            checked=autoplay
                            on_change=Callback::new(move |next: bool| {
                                let desc = if next {
                                    "Auto-play next episode turned on"
                                } else {
                                    "Auto-play next episode turned off"
                                };
                                saver.change("videosAutoplay", Value::Bool(next), desc.into(), true);
                            })
                        />

                        <SettingRow
                            label="Intro markers"
                            hint="Show a Skip intro button or skip detected intros automatically."
                            state=saver.state("videosIntros")
                            stacked=true
                        >
                            <Segmented
                                label="Intro markers"
                                value=intros
                                options=vec![("button", "Show button"), ("skip", "Skip automatically")]
                                on_change=Callback::new(move |next: String| {
                                    let desc = if next == "skip" {
                                        "Detected intros will skip automatically"
                                    } else {
                                        "Detected intros will show a Skip intro button"
                                    };
                                    saver.change("videosIntros", Value::String(next), desc.into(), true);
                                })
                            />
                        </SettingRow>
                    </section>

                    {move || online_video.get().then(|| view! {
                        <section class="settings-group" aria-label="Online metadata">
                            <h3>"Online metadata"</h3>
                            <TmdbNotice/>
                        </section>
                    })}
                }.into_any(),
            }}
        </SettingsSheet>
    }
}
