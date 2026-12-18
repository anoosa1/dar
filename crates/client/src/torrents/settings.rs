//! Torrents settings sheet (Settings Sheet B): General, Speed & Limits, and Keyboard shortcuts.
//! Saves directly to account preferences via `crate::settings::Saver` with save-as-you-go,
//! Undo notices, and 412 conflict reload.

use leptos::prelude::*;

use crate::api::BrowserSession;
use crate::settings::{SaveProblems, Saver, SettingRow, SettingSwitch, SettingsSheet};

fn valid_torrents_folder(value: &str) -> Option<String> {
    let parts: Vec<&str> = value
        .split('/')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect();
    if parts.is_empty()
        || parts.len() > 8
        || value.encode_utf16().count() > 500
        || parts.iter().any(|p| {
            p.encode_utf16().count() > 255
                || *p == "."
                || *p == ".."
                || p.chars().any(|c| (c as u32) < 0x20 || c == '\\')
        })
    {
        return None;
    }
    Some(parts.join("/"))
}

#[component]
pub fn TorrentsSettings(
    session: BrowserSession,
    on_close: Callback<()>,
) -> impl IntoView {
    let saver = Saver::new(session);
    let section = RwSignal::new("General");
    let folder_draft: RwSignal<Option<String>> = RwSignal::new(None);

    let flag = move |key: &'static str, default: bool| {
        Signal::derive(move || saver.value(key).as_bool().unwrap_or(default))
    };
    let u64_val = move |key: &'static str, default: u64| {
        Signal::derive(move || saver.value(key).as_u64().unwrap_or(default))
    };
    let f64_val = move |key: &'static str, default: f64| {
        Signal::derive(move || saver.value(key).as_f64().unwrap_or(default))
    };

    let down_draft = RwSignal::new(String::new());
    let up_draft = RwSignal::new(String::new());
    let alt_down_draft = RwSignal::new(String::new());
    let alt_up_draft = RwSignal::new(String::new());
    let ratio_draft = RwSignal::new(String::new());
    let seed_mins_draft = RwSignal::new(String::new());

    let down_err: RwSignal<Option<&'static str>> = RwSignal::new(None);
    let up_err: RwSignal<Option<&'static str>> = RwSignal::new(None);
    let alt_down_err: RwSignal<Option<&'static str>> = RwSignal::new(None);
    let alt_up_err: RwSignal<Option<&'static str>> = RwSignal::new(None);
    let ratio_err: RwSignal<Option<&'static str>> = RwSignal::new(None);
    let seed_mins_err: RwSignal<Option<&'static str>> = RwSignal::new(None);

    // Sync numeric text drafts when preferences load or reload.
    Effect::new(move |_| {
        if saver.preferences.with(Option::is_none) {
            return;
        }
        let _ = down_draft.try_set(u64_val("torrentsDownLimitKib", 0).get().to_string());
        let _ = up_draft.try_set(u64_val("torrentsUpLimitKib", 0).get().to_string());
        let _ = alt_down_draft.try_set(u64_val("torrentsAltDownLimitKib", 2048).get().to_string());
        let _ = alt_up_draft.try_set(u64_val("torrentsAltUpLimitKib", 512).get().to_string());
        let ratio = f64_val("torrentsRatioLimit", 2.0).get();
        let _ = ratio_draft.try_set(if ratio > 0.0 {
            format!("{ratio:.2}")
        } else {
            "0".to_owned()
        });
        let _ = seed_mins_draft.try_set(u64_val("torrentsSeedMinutes", 0).get().to_string());
    });

    let save_u64 = move |key: &'static str,
                         draft: RwSignal<String>,
                         err_sig: RwSignal<Option<&'static str>>,
                         label: &'static str| {
        let raw = draft.get_untracked();
        let trimmed = raw.trim();
        match trimmed.parse::<u64>() {
            Ok(v) => {
                err_sig.set(None);
                let msg = if v == 0 {
                    format!("{label} set to unlimited")
                } else {
                    format!("{label} saved")
                };
                saver.change(key, serde_json::json!(v), msg, true);
            }
            Err(_) => {
                err_sig.set(Some("Enter a whole number (0 for unlimited)."));
            }
        }
    };

    let save_ratio = move || {
        let raw = ratio_draft.get_untracked();
        let trimmed = raw.trim();
        match trimmed.parse::<f64>() {
            Ok(v) if v.is_finite() && (0.0..=100.0).contains(&v) => {
                ratio_err.set(None);
                let rounded = (v * 100.0).round() / 100.0;
                let msg = if rounded == 0.0 {
                    "Default seed ratio set to unlimited".to_owned()
                } else {
                    format!("Default seed ratio set to {rounded:.2}")
                };
                saver.change("torrentsRatioLimit", serde_json::json!(rounded), msg, true);
            }
            _ => {
                ratio_err.set(Some("Enter a number from 0 to 100 (0 for unlimited)."));
            }
        }
    };

    let save_seed_minutes = move || {
        let raw = seed_mins_draft.get_untracked();
        let trimmed = raw.trim();
        match trimmed.parse::<u64>() {
            Ok(v) if v <= 525_600 => {
                seed_mins_err.set(None);
                let msg = if v == 0 {
                    "Seed time limit set to unlimited".to_owned()
                } else {
                    format!("Seed time limit set to {v} minutes")
                };
                saver.change("torrentsSeedMinutes", serde_json::json!(v), msg, true);
            }
            _ => {
                seed_mins_err.set(Some("Enter whole minutes from 0 to 525600 (0 for unlimited)."));
            }
        }
    };

    let saved_folder = Memo::new(move |_| {
        saver
            .value("torrentsFolder")
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("downloads")
            .to_owned()
    });
    let folder_value = Memo::new(move |_| folder_draft.get().unwrap_or_else(|| saved_folder.get()));
    let folder_valid = Memo::new(move |_| valid_torrents_folder(&folder_value.get()).is_some());

    view! {
        <SettingsSheet
            title="Torrents settings"
            icon="download"
            sections=vec!["General", "Speed & Limits", "Keyboard shortcuts"]
            section=section
            on_close=on_close
            notice=saver.notice
        >
            <SaveProblems saver=saver/>

            {move || match section.get() {
                "Keyboard shortcuts" => view! {
                    <dl class="ui-shortcuts">
                        <dt>"N"</dt><dd>"Add a new .torrent file or magnet link"</dd>
                        <dt>"J / K"</dt><dd>"Select next or previous torrent in the queue"</dd>
                        <dt>"Space"</dt><dd>"Pause or resume the selected torrent"</dd>
                        <dt>"F"</dt><dd>"Open or close the Full-Stage File Explorer"</dd>
                        <dt>"/"</dt><dd>"Focus file tree search (supports !exclude)"</dd>
                        <dt>"O"</dt><dd>"Open destination folder in Dar Files"</dd>
                        <dt>"X"</dt><dd>"Toggle bulk selection on the current torrent"</dd>
                        <dt>"A"</dt><dd>"Toggle Turtle alternate speed limits"</dd>
                        <dt>"Ctrl / Cmd K"</dt><dd>"Search all apps including Torrents"</dd>
                        <dt>"Escape"</dt><dd>"Close File Explorer, Add view, dialog, or settings"</dd>
                    </dl>
                }.into_any(),

                _ if saver.preferences.with(Option::is_none) => view! {
                    <p role="status">"Loading settings\u{2026}"</p>
                }.into_any(),

                "Speed & Limits" => view! {
                    <section class="settings-group" aria-label="Bandwidth caps">
                        <h3>"Normal speed limits"</h3>
                        <SettingRow
                            label="Download cap (KiB/s)"
                            hint="0 means unlimited"
                            state=saver.state("torrentsDownLimitKib")
                        >
                            <div>
                                <input
                                    type="text"
                                    inputmode="numeric"
                                    aria-label="Normal download limit in KiB/s"
                                    prop:value=move || down_draft.get()
                                    aria-invalid=move || down_err.get().is_some().to_string()
                                    on:input=move |ev| {
                                        down_draft.set(event_target_value(&ev));
                                        down_err.set(None);
                                    }
                                    on:blur=move |_| save_u64("torrentsDownLimitKib", down_draft, down_err, "Download cap")
                                    on:keydown=move |ev| {
                                        if ev.key() == "Enter" {
                                            ev.prevent_default();
                                            save_u64("torrentsDownLimitKib", down_draft, down_err, "Download cap");
                                        }
                                    }
                                />
                                {move || down_err.get().map(|m| view! { <p class="field-error" role="alert">{m}</p> })}
                            </div>
                        </SettingRow>

                        <SettingRow
                            label="Upload cap (KiB/s)"
                            hint="0 means unlimited"
                            state=saver.state("torrentsUpLimitKib")
                        >
                            <div>
                                <input
                                    type="text"
                                    inputmode="numeric"
                                    aria-label="Normal upload limit in KiB/s"
                                    prop:value=move || up_draft.get()
                                    aria-invalid=move || up_err.get().is_some().to_string()
                                    on:input=move |ev| {
                                        up_draft.set(event_target_value(&ev));
                                        up_err.set(None);
                                    }
                                    on:blur=move |_| save_u64("torrentsUpLimitKib", up_draft, up_err, "Upload cap")
                                    on:keydown=move |ev| {
                                        if ev.key() == "Enter" {
                                            ev.prevent_default();
                                            save_u64("torrentsUpLimitKib", up_draft, up_err, "Upload cap");
                                        }
                                    }
                                />
                                {move || up_err.get().map(|m| view! { <p class="field-error" role="alert">{m}</p> })}
                            </div>
                        </SettingRow>
                    </section>

                    <section class="settings-group" aria-label="Turtle alternate speed limits">
                        <h3>"Turtle alternate speed"</h3>
                        <SettingRow
                            label="Alt download cap (KiB/s)"
                            hint="Applied while Turtle mode is active"
                            state=saver.state("torrentsAltDownLimitKib")
                        >
                            <div>
                                <input
                                    type="text"
                                    inputmode="numeric"
                                    aria-label="Alternate download limit in KiB/s"
                                    prop:value=move || alt_down_draft.get()
                                    aria-invalid=move || alt_down_err.get().is_some().to_string()
                                    on:input=move |ev| {
                                        alt_down_draft.set(event_target_value(&ev));
                                        alt_down_err.set(None);
                                    }
                                    on:blur=move |_| save_u64("torrentsAltDownLimitKib", alt_down_draft, alt_down_err, "Alt download cap")
                                    on:keydown=move |ev| {
                                        if ev.key() == "Enter" {
                                            ev.prevent_default();
                                            save_u64("torrentsAltDownLimitKib", alt_down_draft, alt_down_err, "Alt download cap");
                                        }
                                    }
                                />
                                {move || alt_down_err.get().map(|m| view! { <p class="field-error" role="alert">{m}</p> })}
                            </div>
                        </SettingRow>

                        <SettingRow
                            label="Alt upload cap (KiB/s)"
                            hint="Applied while Turtle mode is active"
                            state=saver.state("torrentsAltUpLimitKib")
                        >
                            <div>
                                <input
                                    type="text"
                                    inputmode="numeric"
                                    aria-label="Alternate upload limit in KiB/s"
                                    prop:value=move || alt_up_draft.get()
                                    aria-invalid=move || alt_up_err.get().is_some().to_string()
                                    on:input=move |ev| {
                                        alt_up_draft.set(event_target_value(&ev));
                                        alt_up_err.set(None);
                                    }
                                    on:blur=move |_| save_u64("torrentsAltUpLimitKib", alt_up_draft, alt_up_err, "Alt upload cap")
                                    on:keydown=move |ev| {
                                        if ev.key() == "Enter" {
                                            ev.prevent_default();
                                            save_u64("torrentsAltUpLimitKib", alt_up_draft, alt_up_err, "Alt upload cap");
                                        }
                                    }
                                />
                                {move || alt_up_err.get().map(|m| view! { <p class="field-error" role="alert">{m}</p> })}
                            </div>
                        </SettingRow>
                    </section>

                    <section class="settings-group" aria-label="Seeding limits">
                        <h3>"Seeding"</h3>
                        <SettingRow
                            label="Default seed ratio"
                            hint="Pause seeding once reached (0 for unlimited)"
                            state=saver.state("torrentsRatioLimit")
                        >
                            <div>
                                <input
                                    type="text"
                                    inputmode="decimal"
                                    aria-label="Default seed ratio limit"
                                    prop:value=move || ratio_draft.get()
                                    aria-invalid=move || ratio_err.get().is_some().to_string()
                                    on:input=move |ev| {
                                        ratio_draft.set(event_target_value(&ev));
                                        ratio_err.set(None);
                                    }
                                    on:blur=move |_| save_ratio()
                                    on:keydown=move |ev| {
                                        if ev.key() == "Enter" {
                                            ev.prevent_default();
                                            save_ratio();
                                        }
                                    }
                                />
                                {move || ratio_err.get().map(|m| view! { <p class="field-error" role="alert">{m}</p> })}
                            </div>
                        </SettingRow>

                        <SettingRow
                            label="Seed time limit (minutes)"
                            hint="Stop seeding after this duration (0 for unlimited)"
                            state=saver.state("torrentsSeedMinutes")
                        >
                            <div>
                                <input
                                    type="text"
                                    inputmode="numeric"
                                    aria-label="Seed time limit in minutes"
                                    prop:value=move || seed_mins_draft.get()
                                    aria-invalid=move || seed_mins_err.get().is_some().to_string()
                                    on:input=move |ev| {
                                        seed_mins_draft.set(event_target_value(&ev));
                                        seed_mins_err.set(None);
                                    }
                                    on:blur=move |_| save_seed_minutes()
                                    on:keydown=move |ev| {
                                        if ev.key() == "Enter" {
                                            ev.prevent_default();
                                            save_seed_minutes();
                                        }
                                    }
                                />
                                {move || seed_mins_err.get().map(|m| view! { <p class="field-error" role="alert">{m}</p> })}
                            </div>
                        </SettingRow>
                    </section>
                }.into_any(),

                _ => view! {
                    <section class="settings-group" aria-label="Dar Files destination">
                        <h3>"Files integration"</h3>
                        <SettingRow
                            label="Default destination folder"
                            hint=format!("New transfers save under Files \u{203a} {} unless overridden.", saved_folder.get())
                            state=saver.state("torrentsFolder")
                            stacked=true
                        >
                            <form
                                class="photos-folder-form"
                                on:submit=move |ev| {
                                    ev.prevent_default();
                                    if let Some(joined) = valid_torrents_folder(&folder_value.get_untracked()) {
                                        folder_draft.set(None);
                                        saver.change(
                                            "torrentsFolder",
                                            serde_json::json!(joined.clone()),
                                            format!("Default destination set to {joined}"),
                                            true,
                                        );
                                    }
                                }
                            >
                                <label>
                                    <span class="sr-only">"Default destination folder"</span>
                                    <input
                                        type="text"
                                        prop:value=move || folder_value.get()
                                        maxlength="500"
                                        aria-invalid=move || (!folder_valid.get()).to_string()
                                        on:input=move |ev| folder_draft.set(Some(event_target_value(&ev)))
                                    />
                                </label>
                                <button
                                    type="submit"
                                    class="secondary-button"
                                    disabled=move || !folder_valid.get() || folder_value.get() == saved_folder.get()
                                >
                                    "Save"
                                </button>
                            </form>
                            {move || (!folder_valid.get()).then(|| view! {
                                <p class="field-error" role="alert">"Use folder names separated by /, like downloads."</p>
                            })}
                        </SettingRow>

                        <SettingSwitch
                            label="Create subfolder for multi-file torrents"
                            hint="Keeps each torrent's files grouped under its torrent name"
                            state=saver.state("torrentsCreateSubfolder")
                            checked=flag("torrentsCreateSubfolder", true)
                            on_change=Callback::new(move |v: bool| {
                                saver.change(
                                    "torrentsCreateSubfolder",
                                    v.into(),
                                    if v { "Subfolder creation enabled" } else { "Subfolder creation disabled" }.into(),
                                    true,
                                );
                            })
                        />

                        <SettingSwitch
                            label="Auto-commit completed files to Dar Files"
                            hint="Moves each finished file into Dar Files without waiting for the whole torrent"
                            state=saver.state("torrentsAutoCommitFiles")
                            checked=flag("torrentsAutoCommitFiles", true)
                            on_change=Callback::new(move |v: bool| {
                                saver.change(
                                    "torrentsAutoCommitFiles",
                                    v.into(),
                                    if v { "Auto-commit to Files enabled" } else { "Auto-commit to Files disabled" }.into(),
                                    true,
                                );
                            })
                        />

                        <SettingSwitch
                            label="Quota guard"
                            hint="Prevent starting transfers that exceed remaining Dar Files storage"
                            state=saver.state("torrentsQuotaGuard")
                            checked=flag("torrentsQuotaGuard", true)
                            on_change=Callback::new(move |v: bool| {
                                saver.change(
                                    "torrentsQuotaGuard",
                                    v.into(),
                                    if v { "Quota guard enabled" } else { "Quota guard disabled" }.into(),
                                    true,
                                );
                            })
                        />
                    </section>

                    <section class="settings-group" aria-label="Network">
                        <h3>"Network"</h3>
                        <SettingSwitch
                            label="Enable DHT for public torrents"
                            hint="Private torrents (BEP-27) always disable DHT and PEX"
                            state=saver.state("torrentsDht")
                            checked=flag("torrentsDht", true)
                            on_change=Callback::new(move |v: bool| {
                                saver.change(
                                    "torrentsDht",
                                    v.into(),
                                    if v { "DHT enabled for public torrents" } else { "DHT disabled" }.into(),
                                    true,
                                );
                            })
                        />
                    </section>
                }.into_any(),
            }}
        </SettingsSheet>
    }
}
