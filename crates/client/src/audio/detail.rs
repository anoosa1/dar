//! Detail pages: Album / Podcast, Audiobook (with chapters & finished marks), Artist, and Playlist.

use std::collections::{BTreeMap, HashSet};

use leptos::prelude::*;
use leptos::task::spawn_local;
use serde_json::json;

use super::cover::{ArtistOrb, AudioCover};
use super::model::{
    API, ArtistDetail, AudioItem, AudioItemDetail, AudioLocation, AudioTitleDetail, AudioView,
    Chapter, PlaylistDetail, encode_uri_component, format_codec, format_duration,
    format_long_duration,
};
use crate::api::{self, BrowserSession};
use crate::icons::Icon;
use crate::player::use_player;
use crate::ui::{ActionMenu, Dialog, MenuAction};

/// Album, Audiobook, or Podcast detail page (`GET /api/v1/audio/titles/{id}`).
#[component]
pub fn TitleDetailPage(
    id: String,
    library: String,
    session: BrowserSession,
    reload_tick: RwSignal<u32>,
    on_navigate: Callback<AudioLocation>,
    on_edit_tags: Callback<Vec<String>>,
    on_add_to_playlist: Callback<Vec<String>>,
    on_notify: Callback<String>,
) -> impl IntoView {
    let player = use_player();
    let id_sv = StoredValue::new(id);
    let lib_sv = StoredValue::new(library);
    let csrf_sv = StoredValue::new(session.csrf_token);

    let detail: RwSignal<Option<AudioTitleDetail>> = RwSignal::new(None);
    let chapters: RwSignal<Vec<Chapter>> = RwSignal::new(Vec::new());
    let loading = RwSignal::new(true);
    let error = RwSignal::new(String::new());
    let local_reload = RwSignal::new(0u32);
    let selected: RwSignal<HashSet<String>> = RwSignal::new(HashSet::new());

    Effect::new(move |_| {
        let _ = reload_tick.get();
        let _ = local_reload.get();
        let id = id_sv.get_value();
        loading.set(true);
        error.set(String::new());
        selected.set(HashSet::new());
        chapters.set(Vec::new());
        spawn_local(async move {
            match api::get::<AudioTitleDetail>(&format!("{API}/titles/{id}")).await {
                Ok(data) => {
                    let single_book_file = (data.title.kind == "audiobook"
                        && data.files.len() == 1)
                        .then(|| data.files[0].id.clone());
                    let _ = detail.try_set(Some(data));
                    let _ = loading.try_set(false);
                    if let Some(fid) = single_book_file
                        && let Ok(item_det) =
                            api::get::<AudioItemDetail>(&format!("{API}/items/{fid}")).await
                    {
                        let _ = chapters.try_set(item_det.facts.chapters);
                    }
                }
                Err(e) => {
                    let _ = error.try_set(e.message);
                    let _ = loading.try_set(false);
                }
            }
        });
    });

    let toggle_watched = move |payload: serde_json::Value, msg: &'static str| {
        let csrf = csrf_sv.get_value();
        spawn_local(async move {
            match api::send::<serde_json::Value>(
                &format!("{API}/watched"),
                "POST",
                Some(payload),
                &csrf,
            )
            .await
            {
                Ok(_) => {
                    let _ = local_reload.try_update(|n| *n += 1);
                    on_notify.try_run(msg.into());
                }
                Err(e) => {
                    on_notify.try_run(e.message);
                }
            }
        });
    };

    let sel_count = Memo::new(move |_| selected.with(HashSet::len));

    view! {
        {move || {
            if loading.get() {
                return view! {
                    <div class="audio-sheet-head">
                        <button
                            type="button"
                            class="icon-button"
                            aria-label="Back to albums"
                            on:click=move |_| on_navigate.run(AudioLocation {
                                view: AudioView::Albums,
                                library: lib_sv.get_value(),
                            })
                        ><Icon name="back"/></button>
                        <h1>"Loading\u{2026}"</h1>
                    </div>
                    <div class="audio-sheet-scroll">
                        <div class="audio-state-box" role="status">
                            <span class="audio-spinner is-large" aria-hidden="true"></span>
                            <p>"Loading details\u{2026}"</p>
                        </div>
                    </div>
                }.into_any();
            }
            let err = error.get();
            if !err.is_empty() {
                return view! {
                    <div class="audio-sheet-head">
                        <button
                            type="button"
                            class="icon-button"
                            aria-label="Back to albums"
                            on:click=move |_| on_navigate.run(AudioLocation {
                                view: AudioView::Albums,
                                library: lib_sv.get_value(),
                            })
                        ><Icon name="back"/></button>
                        <h1>"Album"</h1>
                    </div>
                    <div class="audio-sheet-scroll">
                        <div class="audio-state-box is-error" role="alert">
                            <span class="audio-state-icon is-error"><Icon name="alert"/></span>
                            <h2>"Could not load this title"</h2>
                            <p>{err}</p>
                            <button
                                type="button"
                                class="primary-button"
                                on:click=move |_| local_reload.update(|n| *n += 1)
                            >"Try again"</button>
                        </div>
                    </div>
                }.into_any();
            }
            let Some(data) = detail.get() else {
                return ().into_any();
            };

            let t = data.title.clone();
            let is_book = t.kind == "audiobook";
            let is_podcast = t.kind == "podcast";
            let back_view = if is_book {
                AudioView::Audiobooks
            } else if is_podcast {
                AudioView::Podcasts
            } else {
                AudioView::Albums
            };
            let kind_label = if is_book {
                "Audiobook"
            } else if is_podcast {
                "Podcast"
            } else {
                "Album"
            };
            let tid = t.id.clone();
            let tid_play = tid.clone();
            let tid_shuf = tid.clone();
            let tid_q = tid.clone();
            let tid_next = tid.clone();
            let tid_watch = tid.clone();
            let lib_now = lib_sv.get_value();
            let lib_play = lib_now.clone();
            let lib_shuf = lib_now.clone();
            let lib_artist = lib_now.clone();
            let shared_title = t.shared;

            let playable_ids: Vec<String> = data
                .files
                .iter()
                .filter(|f| !f.unreadable())
                .map(|f| f.id.clone())
                .collect();
            let all_file_ids: Vec<String> = data.files.iter().map(|f| f.id.clone()).collect();
            let has_playable = !playable_ids.is_empty();
            let all_ids_edit = all_file_ids.clone();
            let all_ids_pl = playable_ids.clone();

            let resume_file = data
                .files
                .iter()
                .find(|f| {
                    !f.unreadable()
                        && f.state.as_ref().is_some_and(|s| s.position > 0.0 && !s.finished)
                })
                .or_else(|| {
                    data.files
                        .iter()
                        .find(|f| !f.unreadable() && !f.state.as_ref().is_some_and(|s| s.finished))
                })
                .or_else(|| data.files.iter().find(|f| !f.unreadable()))
                .map(|f| f.id.clone());

            let total_dur: f64 = if t.duration > 0.0 {
                t.duration
            } else {
                data.files.iter().map(|f| f.duration).sum()
            };
            let first_fmt = data
                .files
                .first()
                .map(|f| format_codec(&f.container, &f.audio))
                .unwrap_or_default();

            let more_actions = Callback::new(move |()| {
                let tid1 = tid_next.clone();
                let tid2 = tid_q.clone();
                let ids_pl = all_ids_pl.clone();
                let ids_ed = all_ids_edit.clone();
                let tid_w = tid_watch.clone();
                let is_watched = t.watched;
                let mut out = Vec::new();
                if has_playable {
                    out.push(MenuAction::new("Play next", "skipNext").run(move || {
                        player.enqueue(json!({ "source": format!("title:{tid1}") }), true);
                    }));
                    out.push(MenuAction::new("Add to queue", "queue").run(move || {
                        player.enqueue(json!({ "source": format!("title:{tid2}") }), false);
                    }));
                    out.push(MenuAction::new("Add all to playlist", "plus").run(move || {
                        on_add_to_playlist.try_run(ids_pl.clone());
                    }));
                }
                if is_book || is_podcast {
                    let next_w = !is_watched;
                    out.push(
                        MenuAction::new(
                            if is_watched { "Mark unfinished" } else { "Mark finished" },
                            "check",
                        )
                        .run(move || {
                            toggle_watched(
                                json!({ "titleId": tid_w, "watched": next_w }),
                                if next_w { "Marked finished." } else { "Marked unfinished." },
                            );
                        }),
                    );
                }
                if !shared_title && !ids_ed.is_empty() {
                    out.push(
                        MenuAction::new("Edit tags for all", "pencil")
                            .separator()
                            .run(move || {
                                on_edit_tags.try_run(ids_ed.clone());
                            }),
                    );
                }
                out
            });

            let artist_name = t.artist.clone();
            let all_edit_head = all_file_ids.clone();

            view! {
                <div class="audio-sheet-head">
                    <button
                        type="button"
                        class="icon-button"
                        aria-label="Back"
                        on:click=move |_| on_navigate.run(AudioLocation {
                            view: back_view.clone(),
                            library: lib_sv.get_value(),
                        })
                    ><Icon name="back"/></button>
                    <h2 class="audio-head-crumb">{kind_label}</h2>
                    <div class="audio-head-end">
                        {(!shared_title && !all_edit_head.is_empty()).then(|| view! {
                            <button
                                type="button"
                                class="secondary-button audio-sm-btn"
                                on:click=move |_| {
                                    on_edit_tags.try_run(all_edit_head.clone());
                                }
                            >
                                <Icon name="pencil"/>
                                <span>"Edit tags"</span>
                            </button>
                        })}
                        <ActionMenu label="Album actions" actions=more_actions>
                            <Icon name="more"/>
                        </ActionMenu>
                    </div>
                </div>

                <Show when=move || { sel_count.get() > 0 }>
                    <div class="audio-bulk-bar" role="region" aria-label="Selected tracks">
                        <strong class="num">{move || format!("{} selected", sel_count.get())}</strong>
                        <button
                            type="button"
                            class="text-button"
                            on:click=move |_| {
                                let ids: Vec<String> = selected.get_untracked().into_iter().collect();
                                if !ids.is_empty() {
                                    on_add_to_playlist.try_run(ids);
                                }
                            }
                        ><Icon name="plus"/><span>"Add to playlist"</span></button>
                        {(!shared_title).then(|| view! {
                            <button
                                type="button"
                                class="text-button"
                                on:click=move |_| {
                                    let ids: Vec<String> = selected.get_untracked().into_iter().collect();
                                    if !ids.is_empty() {
                                        on_edit_tags.try_run(ids);
                                    }
                                }
                            ><Icon name="pencil"/><span>"Edit tags"</span></button>
                        })}
                        <button
                            type="button"
                            class="text-button audio-bulk-clear"
                            on:click=move |_| selected.set(HashSet::new())
                        >"Clear"</button>
                    </div>
                </Show>

                <div class="audio-sheet-scroll is-flush">
                    <section class="audio-detail-hero">
                        <div class=if is_book { "audio-detail-cover is-tall" } else { "audio-detail-cover" }>
                            <AudioCover
                                art=t.art.clone()
                                title=t.name.clone()
                                subtitle=artist_name.clone()
                                icon=if is_book { "book" } else if is_podcast { "rss" } else { "disc" }
                            />
                        </div>
                        <div class="audio-detail-meta">
                            <h1>{t.name.clone()}</h1>
                            <div class="audio-detail-byline">
                                {(!artist_name.is_empty()).then(|| {
                                    let a_click = artist_name.clone();
                                    let lib_a = lib_artist.clone();
                                    if !is_book && !is_podcast {
                                        view! {
                                            <button
                                                type="button"
                                                class="audio-inline-link is-strong"
                                                on:click=move |_| on_navigate.run(AudioLocation {
                                                    view: AudioView::Artist(a_click.clone()),
                                                    library: lib_a.clone(),
                                                })
                                            >{artist_name.clone()}</button>
                                        }.into_any()
                                    } else {
                                        view! { <span class="audio-byline-author">{artist_name.clone()}</span> }.into_any()
                                    }
                                })}
                                {(!data.narrator.is_empty()).then(|| view! {
                                    <span class="audio-muted">{format!("Read by {}", data.narrator)}</span>
                                })}
                                <span class="audio-muted num">
                                    {format!(
                                        "{}{} {} \u{00b7} {}",
                                        if t.year > 0 { format!("{} \u{00b7} ", t.year) } else { String::new() },
                                        data.files.len(),
                                        if is_book { if data.files.len() == 1 { "file" } else { "parts" } } else if data.files.len() == 1 { "track" } else { "tracks" },
                                        format_long_duration(total_dur)
                                    )}
                                </span>
                            </div>

                            <div class="audio-detail-pills">
                                {(!first_fmt.is_empty()).then(|| view! {
                                    <span class="audio-pill is-ok">{first_fmt}</span>
                                })}
                                {shared_title.then(|| view! {
                                    <span class="audio-pill is-tonal">"Shared \u{00b7} Read-only"</span>
                                })}
                                {(is_book && t.watched).then(|| view! {
                                    <span class="audio-pill is-ok">"Finished"</span>
                                })}
                                {t.genres.iter().take(3).map(|g| view! {
                                    <span class="audio-pill">{g.clone()}</span>
                                }).collect_view()}
                            </div>

                            {(!data.overview.is_empty()).then(|| view! {
                                <p class="audio-detail-overview">{data.overview.clone()}</p>
                            })}

                            <div class="audio-detail-actions">
                                <button
                                    type="button"
                                    class="primary-button"
                                    disabled=!has_playable
                                    on:click=move |_| {
                                        player.play_source(
                                            &format!("title:{tid_play}"),
                                            &lib_play,
                                            if is_book { resume_file.clone() } else { None },
                                            false,
                                        );
                                    }
                                >
                                    <Icon name="play"/>
                                    <span>{if is_book && data.files.iter().any(|f| f.state.as_ref().is_some_and(|s| s.position > 0.0 || s.finished)) { "Resume" } else { "Play" }}</span>
                                </button>
                                {(!is_book).then(|| view! {
                                    <button
                                        type="button"
                                        class="secondary-button"
                                        disabled=!has_playable
                                        on:click=move |_| {
                                            player.play_source(&format!("title:{tid_shuf}"), &lib_shuf, None, true);
                                        }
                                    >
                                        <Icon name="shuffle"/>
                                        <span>"Shuffle"</span>
                                    </button>
                                })}
                            </div>
                        </div>
                    </section>

                    <div class="audio-detail-body">
                        {if is_book && data.files.len() == 1 {
                            let file = data.files[0].clone();
                            let file_id = file.id.clone();
                            let file_pos = file.state.as_ref().map_or(0.0, |s| s.position);
                            let file_done = file.state.as_ref().is_some_and(|s| s.finished);
                            let tid_ch = tid.clone();
                            let lib_ch = lib_now.clone();
                            view! {
                                {move || {
                                    let ch_list = chapters.get();
                                    if ch_list.is_empty() {
                                        return view! {
                                            <p class="audio-muted">"Single audio file without embedded chapter markers."</p>
                                        }.into_any();
                                    }
                                    let fid_outer = file_id.clone();
                                    let tid_outer = tid_ch.clone();
                                    let lib_outer = lib_ch.clone();
                                    view! {
                                        <div class="audio-sec-head">
                                            <h2>"Chapters"</h2>
                                            <span class="audio-head-sub num">{format!("{} chapters", ch_list.len())}</span>
                                        </div>
                                        <div class="audio-chapter-card">
                                            {ch_list.into_iter().enumerate().map(|(i, ch)| {
                                                let start = ch.start;
                                                let end = ch.end;
                                                let dur = (end - start).max(0.0);
                                                let fid = fid_outer.clone();
                                                let fid_act = fid.clone();
                                                let tid_c = tid_outer.clone();
                                                let lib_c = lib_outer.clone();
                                                let done = file_done || (file_pos >= end && end > 0.0);
                                                let is_active = Memo::new(move |_| {
                                                    let is_file = player.current.with(|c| c.as_ref().is_some_and(|t| t.id == fid_act));
                                                    if is_file {
                                                        let pos = player.position.get();
                                                        pos >= start && (end <= start || pos < end)
                                                    } else {
                                                        !file_done && file_pos >= start && file_pos < end
                                                    }
                                                });
                                                let label = if ch.title.is_empty() {
                                                    format!("Chapter {}", i + 1)
                                                } else {
                                                    ch.title
                                                };
                                                view! {
                                                    <button
                                                        type="button"
                                                        class=move || if is_active.get() { "audio-chapter-row is-active" } else { "audio-chapter-row" }
                                                        disabled=file.unreadable()
                                                        on:click=move |_| {
                                                            let same = player.current.with_untracked(|c| c.as_ref().is_some_and(|t| t.id == fid));
                                                            if same {
                                                                player.seek(start);
                                                                player.play();
                                                            } else {
                                                                player.play_source(&format!("title:{tid_c}"), &lib_c, Some(fid.clone()), false);
                                                                player.seek(start);
                                                            }
                                                        }
                                                    >
                                                        <span class="audio-chapter-mark" aria-hidden="true">
                                                            {if done {
                                                                view! { <Icon name="check"/> }.into_any()
                                                            } else {
                                                                view! { <span class="num">{i + 1}</span> }.into_any()
                                                            }}
                                                        </span>
                                                        <span class="audio-chapter-title">{label}</span>
                                                        <span class="audio-chapter-dur num">{format_duration(dur)}</span>
                                                    </button>
                                                }
                                            }).collect_view()}
                                        </div>
                                    }.into_any()
                                }}
                            }.into_any()
                        } else if is_book {
                            // Multi-file audiobook: one file per chapter with finished marks.
                            let tid_c = tid.clone();
                            let lib_c = lib_now.clone();
                            view! {
                                <div class="audio-sec-head">
                                    <h2>"Chapters"</h2>
                                    <span class="audio-head-sub num">{format!("{} of {} finished", t.finished, data.files.len())}</span>
                                </div>
                                <div class="audio-chapter-card">
                                    {data.files.into_iter().enumerate().map(|(i, f)| {
                                        let fid = f.id.clone();
                                        let fid_cur = fid.clone();
                                        let fid_play = fid.clone();
                                        let tid_p = tid_c.clone();
                                        let lib_p = lib_c.clone();
                                        let unreadable = f.unreadable();
                                        let shared_item = f.shared;
                                        let done = f.state.as_ref().is_some_and(|s| s.finished);
                                        let pos = f.state.as_ref().map_or(0.0, |s| s.position);
                                        let is_cur = Memo::new(move |_| {
                                            player.current.with(|c| c.as_ref().is_some_and(|t| t.id == fid_cur))
                                        });
                                        let actions = Callback::new(move |()| {
                                            let id1 = fid.clone();
                                            let id2 = fid.clone();
                                            let id3 = fid.clone();
                                            let id4 = fid.clone();
                                            let next_w = !done;
                                            let mut out = Vec::new();
                                            if !unreadable {
                                                out.push(MenuAction::new("Play next", "skipNext").run(move || {
                                                    player.enqueue(json!({ "source": "files", "ids": [id1.clone()] }), true);
                                                }));
                                                out.push(MenuAction::new("Add to queue", "queue").run(move || {
                                                    player.enqueue(json!({ "source": "files", "ids": [id2.clone()] }), false);
                                                }));
                                            }
                                            out.push(
                                                MenuAction::new(
                                                    if done { "Mark unfinished" } else { "Mark finished" },
                                                    "check",
                                                )
                                                .run(move || {
                                                    toggle_watched(
                                                        json!({ "ids": [id3.clone()], "watched": next_w }),
                                                        if next_w { "Chapter marked finished." } else { "Chapter marked unfinished." },
                                                    );
                                                }),
                                            );
                                            if !shared_item {
                                                out.push(
                                                    MenuAction::new("Edit tags", "pencil")
                                                        .separator()
                                                        .run(move || {
                                                            on_edit_tags.try_run(vec![id4.clone()]);
                                                        }),
                                                );
                                            }
                                            out
                                        });
                                        view! {
                                            <div class=move || if is_cur.get() { "audio-chapter-row-wrap is-active" } else { "audio-chapter-row-wrap" }>
                                                <button
                                                    type="button"
                                                    class="audio-chapter-row"
                                                    disabled=unreadable
                                                    on:click=move |_| {
                                                        player.play_source(&format!("title:{tid_p}"), &lib_p, Some(fid_play.clone()), false);
                                                    }
                                                >
                                                    <span class="audio-chapter-mark" aria-hidden="true">
                                                        {if done {
                                                            view! { <Icon name="check"/> }.into_any()
                                                        } else {
                                                            view! { <span class="num">{if f.number > 0 { f.number } else { (i + 1) as u32 }}</span> }.into_any()
                                                        }}
                                                    </span>
                                                    <span class="audio-chapter-title">{f.title.clone()}</span>
                                                    {unreadable.then(|| view! { <span class="audio-pill is-err">"Unreadable"</span> })}
                                                    {(pos > 0.0 && !done).then(|| view! {
                                                        <span class="audio-pill is-tonal num">{format!("{} left", format_duration((f.duration - pos).max(0.0)))}</span>
                                                    })}
                                                    <span class="audio-chapter-dur num">{format_duration(f.duration)}</span>
                                                </button>
                                                <ActionMenu label=format!("Actions for {}", f.title) actions=actions>
                                                    <Icon name="more"/>
                                                </ActionMenu>
                                            </div>
                                        }
                                    }).collect_view()}
                                </div>
                            }.into_any()
                        } else {
                            // Album or Podcast: tracks grouped by disc (`season.max(1)`).
                            let mut discs: BTreeMap<u32, Vec<AudioItem>> = BTreeMap::new();
                            for f in data.files {
                                discs.entry(f.season.max(1)).or_default().push(f);
                            }
                            let multi_disc = discs.len() > 1;
                            let album_artist = t.artist.clone();
                            let tid_t = tid.clone();
                            let lib_t = lib_now.clone();
                            view! {
                                <div class="audio-discs">
                                    {discs.into_iter().map(|(disc_num, tracks)| {
                                        let tid_d = tid_t.clone();
                                        let lib_d = lib_t.clone();
                                        let aa = album_artist.clone();
                                        view! {
                                            <section class="audio-disc-group">
                                                {multi_disc.then(|| view! {
                                                    <h2 class="audio-disc-heading">{format!("Disc {disc_num}")}</h2>
                                                })}
                                                <div class="audio-album-tracks">
                                                    {tracks.into_iter().enumerate().map(|(idx, tr)| {
                                                        let id = tr.id.clone();
                                                        let id_chk = id.clone();
                                                        let id_toggle = id.clone();
                                                        let id_play = id.clone();
                                                        let id_cur = id.clone();
                                                        let tid_row = tid_d.clone();
                                                        let lib_row = lib_d.clone();
                                                        let unreadable = tr.unreadable();
                                                        let shared_item = tr.shared;
                                                        let fmt = format_codec(&tr.container, &tr.audio);
                                                        let show_artist = !tr.artist.is_empty() && tr.artist != aa;
                                                        let is_playing = Memo::new(move |_| {
                                                            player.current.with(|c| c.as_ref().is_some_and(|t| t.id == id_cur))
                                                        });
                                                        let is_checked = Memo::new(move |_| selected.with(|s| s.contains(&id_chk)));
                                                        let num_display = if tr.number > 0 { tr.number } else { (idx + 1) as u32 };
                                                        let actions = Callback::new(move |()| {
                                                            let id1 = id.clone();
                                                            let id2 = id.clone();
                                                            let id3 = id.clone();
                                                            let id4 = id.clone();
                                                            let id5 = id.clone();
                                                            let mut out = Vec::new();
                                                            if !unreadable {
                                                                out.push(MenuAction::new("Play", "play").run(move || {
                                                                    player.play_files(vec![id1.clone()], Some(id1.clone()));
                                                                }));
                                                                out.push(MenuAction::new("Play next", "skipNext").run(move || {
                                                                    player.enqueue(json!({ "source": "files", "ids": [id2.clone()] }), true);
                                                                }));
                                                                out.push(MenuAction::new("Add to queue", "queue").run(move || {
                                                                    player.enqueue(json!({ "source": "files", "ids": [id3.clone()] }), false);
                                                                }));
                                                            }
                                                            out.push(MenuAction::new("Add to playlist", "plus").run(move || {
                                                                on_add_to_playlist.try_run(vec![id4.clone()]);
                                                            }));
                                                            if !shared_item {
                                                                out.push(
                                                                    MenuAction::new("Edit tags", "pencil")
                                                                        .separator()
                                                                        .run(move || {
                                                                            on_edit_tags.try_run(vec![id5.clone()]);
                                                                        }),
                                                                );
                                                            }
                                                            out
                                                        });
                                                        view! {
                                                            <div class=move || {
                                                                let mut cls = String::from("audio-track-row");
                                                                if is_playing.get() {
                                                                    cls.push_str(" is-playing");
                                                                }
                                                                if unreadable {
                                                                    cls.push_str(" is-unreadable");
                                                                }
                                                                cls
                                                            }>
                                                                {(!shared_item).then(|| view! {
                                                                    <input
                                                                        type="checkbox"
                                                                        class="audio-track-chk"
                                                                        aria-label=format!("Select {}", tr.title)
                                                                        prop:checked=move || is_checked.get()
                                                                        on:change=move |_| {
                                                                            selected.update(|s| {
                                                                                if !s.remove(&id_toggle) {
                                                                                    s.insert(id_toggle.clone());
                                                                                }
                                                                            });
                                                                        }
                                                                    />
                                                                })}
                                                                <button
                                                                    type="button"
                                                                    class="audio-track-main"
                                                                    disabled=unreadable
                                                                    on:click=move |_| {
                                                                        player.play_source(
                                                                            &format!("title:{tid_row}"),
                                                                            &lib_row,
                                                                            Some(id_play.clone()),
                                                                            false,
                                                                        );
                                                                    }
                                                                >
                                                                    <span class="audio-track-num num">
                                                                        {move || if is_playing.get() {
                                                                            view! { <Icon name="speaker"/> }.into_any()
                                                                        } else {
                                                                            view! { <span>{num_display}</span> }.into_any()
                                                                        }}
                                                                    </span>
                                                                    <span class="audio-track-meta">
                                                                        <strong>{tr.title.clone()}</strong>
                                                                        {show_artist.then(|| view! { <small>{tr.artist.clone()}</small> })}
                                                                    </span>
                                                                    {if unreadable {
                                                                        view! { <span class="audio-pill is-err">"Unreadable"</span> }.into_any()
                                                                    } else if !fmt.is_empty() {
                                                                        view! { <span class="audio-pill audio-hide-phone">{fmt}</span> }.into_any()
                                                                    } else {
                                                                        ().into_any()
                                                                    }}
                                                                    <span class="audio-track-dur num">
                                                                        {if unreadable { "Error".to_owned() } else { format_duration(tr.duration) }}
                                                                    </span>
                                                                </button>
                                                                <ActionMenu label=format!("Actions for {}", tr.title) actions=actions>
                                                                    <Icon name="more"/>
                                                                </ActionMenu>
                                                            </div>
                                                        }
                                                    }).collect_view()}
                                                </div>
                                            </section>
                                        }
                                    }).collect_view()}
                                </div>
                            }.into_any()
                        }}
                    </div>
                </div>
            }.into_any()
        }}
    }
}

/// Artist detail page (`GET /api/v1/audio/artist?name=...`).
#[component]
pub fn ArtistDetailPage(
    name: String,
    library: String,
    reload_tick: RwSignal<u32>,
    on_navigate: Callback<AudioLocation>,
    on_edit_tags: Callback<Vec<String>>,
    on_add_to_playlist: Callback<Vec<String>>,
) -> impl IntoView {
    let player = use_player();
    let name_sv = StoredValue::new(name);
    let lib_sv = StoredValue::new(library);
    let detail: RwSignal<Option<ArtistDetail>> = RwSignal::new(None);
    let loading = RwSignal::new(true);
    let error = RwSignal::new(String::new());
    let local_reload = RwSignal::new(0u32);

    Effect::new(move |_| {
        let _ = reload_tick.get();
        let _ = local_reload.get();
        let n = name_sv.get_value();
        let lib = lib_sv.get_value();
        loading.set(true);
        error.set(String::new());
        let mut url = format!("{API}/artist?name={}", encode_uri_component(&n));
        if !lib.is_empty() {
            url.push_str(&format!("&library={}", encode_uri_component(&lib)));
        }
        spawn_local(async move {
            match api::get::<ArtistDetail>(&url).await {
                Ok(data) => {
                    let _ = detail.try_set(Some(data));
                    let _ = loading.try_set(false);
                }
                Err(e) => {
                    let _ = error.try_set(e.message);
                    let _ = loading.try_set(false);
                }
            }
        });
    });

    view! {
        <div class="audio-sheet-head">
            <button
                type="button"
                class="icon-button"
                aria-label="Back to artists"
                on:click=move |_| on_navigate.run(AudioLocation {
                    view: AudioView::Artists,
                    library: lib_sv.get_value(),
                })
            ><Icon name="back"/></button>
            <h2 class="audio-head-crumb">"Artist"</h2>
        </div>

        <div class="audio-sheet-scroll is-flush">
            {move || {
                if loading.get() {
                    return view! {
                        <div class="audio-state-box" role="status">
                            <span class="audio-spinner is-large" aria-hidden="true"></span>
                            <p>"Loading artist\u{2026}"</p>
                        </div>
                    }.into_any();
                }
                let err = error.get();
                if !err.is_empty() {
                    return view! {
                        <div class="audio-state-box is-error" role="alert">
                            <span class="audio-state-icon is-error"><Icon name="alert"/></span>
                            <h2>"Could not load artist"</h2>
                            <p>{err}</p>
                            <button
                                type="button"
                                class="primary-button"
                                on:click=move |_| local_reload.update(|n| *n += 1)
                            >"Try again"</button>
                        </div>
                    }.into_any();
                }
                let Some(data) = detail.get() else {
                    return ().into_any();
                };
                let ar_name = data.name.clone();
                let ar_play = ar_name.clone();
                let ar_shuf = ar_name.clone();
                let lib_val = lib_sv.get_value();
                let lib_p = lib_val.clone();
                let lib_s = lib_val.clone();
                let first_art = data.albums.first().map(|a| a.art.clone()).unwrap_or_default();
                let track_count: u32 = data.albums.iter().map(|a| a.items).sum();

                view! {
                    <section class="audio-detail-hero">
                        <ArtistOrb art=first_art name=ar_name.clone() large=true />
                        <div class="audio-detail-meta">
                            <h1>{ar_name.clone()}</h1>
                            <div class="audio-muted num">
                                {format!(
                                    "{} {} \u{00b7} {} {}",
                                    data.albums.len(),
                                    if data.albums.len() == 1 { "album" } else { "albums" },
                                    track_count,
                                    if track_count == 1 { "song" } else { "songs" }
                                )}
                            </div>
                            <div class="audio-detail-actions">
                                <button
                                    type="button"
                                    class="primary-button"
                                    on:click=move |_| {
                                        player.play_source(&format!("artist:{ar_play}"), &lib_p, None, false);
                                    }
                                ><Icon name="play"/><span>"Play all"</span></button>
                                <button
                                    type="button"
                                    class="secondary-button"
                                    on:click=move |_| {
                                        player.play_source(&format!("artist:{ar_shuf}"), &lib_s, None, true);
                                    }
                                ><Icon name="shuffle"/><span>"Shuffle"</span></button>
                            </div>
                        </div>
                    </section>

                    <div class="audio-detail-body">
                        {(!data.albums.is_empty()).then(|| {
                            let lib_al = lib_val.clone();
                            view! {
                                <section class="audio-sec">
                                    <div class="audio-sec-head"><h2>"Albums"</h2></div>
                                    <div class="audio-album-grid">
                                        {data.albums.into_iter().map(|alb| {
                                            let id = alb.id.clone();
                                            let id_play = id.clone();
                                            let lib_o = lib_al.clone();
                                            let lib_pl = lib_al.clone();
                                            let title = alb.name.clone();
                                            let sub = if alb.year > 0 {
                                                format!("{} \u{00b7} {} tracks", alb.year, alb.items)
                                            } else {
                                                format!("{} tracks", alb.items)
                                            };
                                            view! {
                                                <div class="audio-album-card">
                                                    <button
                                                        type="button"
                                                        class="audio-album-open"
                                                        on:click=move |_| on_navigate.run(AudioLocation {
                                                            view: AudioView::Title(id.clone()),
                                                            library: lib_o.clone(),
                                                        })
                                                    >
                                                        <span class="audio-album-cover">
                                                            <AudioCover art=alb.art title=title.clone() subtitle=alb.artist icon="disc" />
                                                        </span>
                                                        <span class="audio-album-title">{title.clone()}</span>
                                                        <span class="audio-album-sub num">{sub}</span>
                                                    </button>
                                                    <button
                                                        type="button"
                                                        class="audio-card-play"
                                                        aria-label=format!("Play {title}")
                                                        on:click=move |_| {
                                                            player.play_source(&format!("title:{id_play}"), &lib_pl, None, false);
                                                        }
                                                    ><Icon name="play"/></button>
                                                </div>
                                            }
                                        }).collect_view()}
                                    </div>
                                </section>
                            }
                        })}

                        {(!data.appears_on.is_empty()).then(|| view! {
                            <section class="audio-sec">
                                <div class="audio-sec-head"><h2>"Appears on"</h2></div>
                                <div class="audio-album-tracks">
                                    {data.appears_on.into_iter().enumerate().map(|(i, tr)| {
                                        let id = tr.id.clone();
                                        let id_play = id.clone();
                                        let unreadable = tr.unreadable();
                                        let shared_item = tr.shared;
                                        let actions = Callback::new(move |()| {
                                            let id1 = id.clone();
                                            let id2 = id.clone();
                                            let id3 = id.clone();
                                            let id4 = id.clone();
                                            let mut out = Vec::new();
                                            if !unreadable {
                                                out.push(MenuAction::new("Play next", "skipNext").run(move || {
                                                    player.enqueue(json!({ "source": "files", "ids": [id1.clone()] }), true);
                                                }));
                                                out.push(MenuAction::new("Add to queue", "queue").run(move || {
                                                    player.enqueue(json!({ "source": "files", "ids": [id2.clone()] }), false);
                                                }));
                                            }
                                            out.push(MenuAction::new("Add to playlist", "plus").run(move || {
                                                on_add_to_playlist.try_run(vec![id3.clone()]);
                                            }));
                                            if !shared_item {
                                                out.push(MenuAction::new("Edit tags", "pencil").separator().run(move || {
                                                    on_edit_tags.try_run(vec![id4.clone()]);
                                                }));
                                            }
                                            out
                                        });
                                        view! {
                                            <div class="audio-track-row">
                                                <button
                                                    type="button"
                                                    class="audio-track-main"
                                                    disabled=unreadable
                                                    on:click=move |_| {
                                                        player.play_files(vec![id_play.clone()], Some(id_play.clone()));
                                                    }
                                                >
                                                    <span class="audio-track-num num">{i + 1}</span>
                                                    <span class="audio-track-meta">
                                                        <strong>{tr.title.clone()}</strong>
                                                        <small>{tr.album.clone()}</small>
                                                    </span>
                                                    <span class="audio-track-dur num">{format_duration(tr.duration)}</span>
                                                </button>
                                                <ActionMenu label=format!("Actions for {}", tr.title) actions=actions>
                                                    <Icon name="more"/>
                                                </ActionMenu>
                                            </div>
                                        }
                                    }).collect_view()}
                                </div>
                            </section>
                        })}
                    </div>
                }.into_any()
            }}
        </div>
    }
}

/// Playlist detail page: rename, delete with confirm dialog, drag & keyboard reorder, remove.
#[component]
pub fn PlaylistDetailPage(
    id: String,
    session: BrowserSession,
    reload_tick: RwSignal<u32>,
    on_navigate: Callback<AudioLocation>,
    on_lists_changed: Callback<()>,
    on_notify: Callback<String>,
) -> impl IntoView {
    let player = use_player();
    let id_sv = StoredValue::new(id);
    let csrf_sv = StoredValue::new(session.csrf_token);

    let detail: RwSignal<Option<PlaylistDetail>> = RwSignal::new(None);
    let loading = RwSignal::new(true);
    let error = RwSignal::new(String::new());
    let local_reload = RwSignal::new(0u32);

    let dragging_row: RwSignal<Option<String>> = RwSignal::new(None);
    let drag_over_row: RwSignal<Option<String>> = RwSignal::new(None);

    let rename_open = RwSignal::new(false);
    let rename_val = RwSignal::new(String::new());
    let rename_desc = RwSignal::new(String::new());
    let rename_err = RwSignal::new(String::new());
    let rename_busy = RwSignal::new(false);

    let delete_open = RwSignal::new(false);
    let delete_busy = RwSignal::new(false);
    let delete_err = RwSignal::new(String::new());

    Effect::new(move |_| {
        let _ = reload_tick.get();
        let _ = local_reload.get();
        let id = id_sv.get_value();
        loading.set(true);
        error.set(String::new());
        spawn_local(async move {
            match api::get::<PlaylistDetail>(&format!("{API}/lists/{id}")).await {
                Ok(data) => {
                    let _ = detail.try_set(Some(data));
                    let _ = loading.try_set(false);
                }
                Err(e) => {
                    let _ = error.try_set(e.message);
                    let _ = loading.try_set(false);
                }
            }
        });
    });

    let move_row = move |row_id: String, before: Option<String>| {
        let id = id_sv.get_value();
        let csrf = csrf_sv.get_value();
        spawn_local(async move {
            let res = api::send::<serde_json::Value>(
                &format!("{API}/lists/{id}/move"),
                "POST",
                Some(json!({ "rowId": row_id, "before": before })),
                &csrf,
            )
            .await;
            match res {
                Ok(_) => {
                    let _ = local_reload.try_update(|n| *n += 1);
                }
                Err(e) => {
                    on_notify.try_run(e.message);
                }
            }
        });
    };

    let remove_row = move |row_id: String| {
        let id = id_sv.get_value();
        let csrf = csrf_sv.get_value();
        spawn_local(async move {
            let res = api::send::<serde_json::Value>(
                &format!("{API}/lists/{id}/remove"),
                "POST",
                Some(json!({ "rowIds": [row_id] })),
                &csrf,
            )
            .await;
            match res {
                Ok(_) => {
                    let _ = local_reload.try_update(|n| *n += 1);
                    on_lists_changed.try_run(());
                    on_notify.try_run("Removed from playlist.".into());
                }
                Err(e) => {
                    on_notify.try_run(e.message);
                }
            }
        });
    };

    let submit_rename = move |ev: web_sys::SubmitEvent| {
        ev.prevent_default();
        let name = rename_val.get_untracked().trim().to_owned();
        if name.is_empty() {
            rename_err.set("Enter a playlist name.".into());
            return;
        }
        let Some(cur) = detail.get_untracked() else {
            return;
        };
        rename_busy.set(true);
        rename_err.set(String::new());
        let id = id_sv.get_value();
        let desc = rename_desc.get_untracked();
        let csrf = csrf_sv.get_value();
        spawn_local(async move {
            match api::send::<PlaylistDetail>(
                &format!("{API}/lists/{id}"),
                "PUT",
                Some(json!({ "name": name, "description": desc, "revision": cur.revision })),
                &csrf,
            )
            .await
            {
                Ok(updated) => {
                    let _ = detail.try_set(Some(updated));
                    let _ = rename_open.try_set(false);
                    on_lists_changed.try_run(());
                    on_notify.try_run("Playlist renamed.".into());
                }
                Err(e) => {
                    let _ = rename_err.try_set(e.message);
                }
            }
            let _ = rename_busy.try_set(false);
        });
    };

    let confirm_delete = move |_| {
        let Some(cur) = detail.get_untracked() else {
            return;
        };
        delete_busy.set(true);
        delete_err.set(String::new());
        let id = id_sv.get_value();
        let csrf = csrf_sv.get_value();
        spawn_local(async move {
            match api::send::<serde_json::Value>(
                &format!("{API}/lists/{id}"),
                "DELETE",
                Some(json!({ "revision": cur.revision })),
                &csrf,
            )
            .await
            {
                Ok(_) => {
                    let _ = delete_open.try_set(false);
                    on_lists_changed.try_run(());
                    on_notify.try_run("Playlist deleted.".into());
                    on_navigate.run(AudioLocation {
                        view: AudioView::Playlists,
                        library: String::new(),
                    });
                }
                Err(e) => {
                    let _ = delete_err.try_set(e.message);
                }
            }
            let _ = delete_busy.try_set(false);
        });
    };

    view! {
        {move || {
            if loading.get() {
                return view! {
                    <div class="audio-sheet-head"><h1>"Playlist"</h1></div>
                    <div class="audio-sheet-scroll">
                        <div class="audio-state-box" role="status">
                            <span class="audio-spinner is-large" aria-hidden="true"></span>
                            <p>"Loading playlist\u{2026}"</p>
                        </div>
                    </div>
                }.into_any();
            }
            let err = error.get();
            if !err.is_empty() {
                return view! {
                    <div class="audio-sheet-head"><h1>"Playlist"</h1></div>
                    <div class="audio-sheet-scroll">
                        <div class="audio-state-box is-error" role="alert">
                            <span class="audio-state-icon is-error"><Icon name="alert"/></span>
                            <h2>"Could not load playlist"</h2>
                            <p>{err}</p>
                            <button
                                type="button"
                                class="primary-button"
                                on:click=move |_| local_reload.update(|n| *n += 1)
                            >"Try again"</button>
                        </div>
                    </div>
                }.into_any();
            }
            let Some(pl) = detail.get() else {
                return ().into_any();
            };

            let pl_id = pl.id.clone();
            let pl_play = pl_id.clone();
            let pl_shuf = pl_id.clone();
            let pl_name = pl.name.clone();
            let pl_desc = pl.description.clone();
            let count = pl.items.len();
            let has_items = count > 0;
            let row_ids: Vec<String> = pl.items.iter().map(|i| i.row_id.clone()).collect();

            view! {
                <div class="audio-sheet-head">
                    <h1>{pl_name.clone()}</h1>
                    <span class="audio-count-pill num">
                        {format!("{} {} \u{00b7} {}", count, if count == 1 { "track" } else { "tracks" }, format_long_duration(pl.duration))}
                    </span>
                    <div class="audio-head-end">
                        <button
                            type="button"
                            class="primary-button audio-sm-btn"
                            disabled=!has_items
                            on:click=move |_| player.play_source(&format!("list:{pl_play}"), "", None, false)
                        >
                            <Icon name="play"/><span>"Play"</span>
                        </button>
                        <button
                            type="button"
                            class="secondary-button audio-sm-btn"
                            disabled=!has_items
                            on:click=move |_| player.play_source(&format!("list:{pl_shuf}"), "", None, true)
                        >
                            <Icon name="shuffle"/><span>"Shuffle"</span>
                        </button>
                        <button
                            type="button"
                            class="secondary-button audio-sm-btn"
                            on:click=move |_| {
                                rename_val.set(pl_name.clone());
                                rename_desc.set(pl_desc.clone());
                                rename_err.set(String::new());
                                rename_open.set(true);
                            }
                        >
                            <Icon name="pencil"/><span>"Rename"</span>
                        </button>
                        <button
                            type="button"
                            class="secondary-button audio-sm-btn audio-btn-danger"
                            on:click=move |_| {
                                delete_err.set(String::new());
                                delete_open.set(true);
                            }
                        >
                            <Icon name="trash"/><span>"Delete"</span>
                        </button>
                    </div>
                </div>

                <div class="audio-sheet-scroll">
                    {if pl.items.is_empty() {
                        view! {
                            <div class="audio-state-box">
                                <span class="audio-state-icon"><Icon name="list"/></span>
                                <h2>"This playlist is empty"</h2>
                                <p>"Add songs from any album or from the Songs list."</p>
                                <button
                                    type="button"
                                    class="secondary-button"
                                    on:click=move |_| on_navigate.run(AudioLocation {
                                        view: AudioView::Songs { genre: String::new() },
                                        library: String::new(),
                                    })
                                >"Browse songs"</button>
                            </div>
                        }.into_any()
                    } else {
                        view! {
                            <p class="audio-pl-hint">"Drag rows by the grip handle or use the up and down buttons to reorder tracks."</p>
                            <div class="audio-pl-list" role="list" aria-label="Playlist tracks">
                                {pl.items.into_iter().enumerate().map(|(idx, tr)| {
                                    let row_id = tr.row_id.clone();
                                    let rid_drag = row_id.clone();
                                    let rid_over = row_id.clone();
                                    let rid_leave = row_id.clone();
                                    let rid_drop = row_id.clone();
                                    let rid_cls = row_id.clone();
                                    let rid_cls2 = row_id.clone();
                                    let rid_up = row_id.clone();
                                    let rid_down = row_id.clone();
                                    let rid_rem = row_id.clone();
                                    let prev_rid = idx.checked_sub(1).and_then(|p| row_ids.get(p)).cloned();
                                    let after_next_rid = row_ids.get(idx + 2).cloned();
                                    let pl_row_id = pl_id.clone();
                                    let file_id = tr.id.clone();
                                    let file_cur = file_id.clone();
                                    let unreadable = tr.unreadable();
                                    let is_playing = Memo::new(move |_| {
                                        player.current.with(|c| c.as_ref().is_some_and(|t| t.id == file_cur))
                                    });
                                    let sub = match (tr.artist.is_empty(), tr.album.is_empty()) {
                                        (false, false) => format!("{} \u{00b7} {}", tr.artist, tr.album),
                                        (false, true) => tr.artist.clone(),
                                        (true, false) => tr.album.clone(),
                                        (true, true) => String::new(),
                                    };
                                    view! {
                                        <div
                                            role="listitem"
                                            draggable="true"
                                            class=move || {
                                                let mut cls = String::from("audio-pl-row");
                                                if is_playing.get() {
                                                    cls.push_str(" is-playing");
                                                }
                                                if dragging_row.get().as_deref() == Some(rid_cls.as_str()) {
                                                    cls.push_str(" is-dragging");
                                                }
                                                if drag_over_row.get().as_deref() == Some(rid_cls2.as_str()) {
                                                    cls.push_str(" is-drag-over");
                                                }
                                                cls
                                            }
                                            on:dragstart=move |ev| {
                                                dragging_row.set(Some(rid_drag.clone()));
                                                if let Some(dt) = ev.data_transfer() {
                                                    let _ = dt.set_data("text/plain", &rid_drag);
                                                    dt.set_effect_allowed("move");
                                                }
                                            }
                                            on:dragend=move |_| {
                                                dragging_row.set(None);
                                                drag_over_row.set(None);
                                            }
                                            on:dragover=move |ev| {
                                                ev.prevent_default();
                                                if dragging_row.get_untracked().as_deref() != Some(rid_over.as_str()) {
                                                    drag_over_row.set(Some(rid_over.clone()));
                                                }
                                            }
                                            on:dragleave=move |_| {
                                                if drag_over_row.get_untracked().as_deref() == Some(rid_leave.as_str()) {
                                                    drag_over_row.set(None);
                                                }
                                            }
                                            on:drop=move |ev| {
                                                ev.prevent_default();
                                                if let Some(from) = dragging_row.get_untracked()
                                                    && from != rid_drop
                                                {
                                                    move_row(from, Some(rid_drop.clone()));
                                                }
                                                dragging_row.set(None);
                                                drag_over_row.set(None);
                                            }
                                        >
                                            <span class="audio-drag-grip" aria-hidden="true">
                                                <Icon name="grip"/>
                                            </span>
                                            <button
                                                type="button"
                                                class="audio-pl-main"
                                                disabled=unreadable
                                                on:click=move |_| {
                                                    player.play_source(
                                                        &format!("list:{pl_row_id}"),
                                                        "",
                                                        Some(file_id.clone()),
                                                        false,
                                                    );
                                                }
                                            >
                                                <span class="audio-pl-thumb">
                                                    <AudioCover art=tr.art title=tr.title.clone() size="small" />
                                                </span>
                                                <span class="audio-pl-meta">
                                                    <strong>{tr.title.clone()}</strong>
                                                    {(!sub.is_empty()).then(|| view! { <small>{sub}</small> })}
                                                </span>
                                                <span class="audio-pl-dur num">{format_duration(tr.duration)}</span>
                                            </button>
                                            <div class="audio-pl-ctrls">
                                                <button
                                                    type="button"
                                                    class="icon-button"
                                                    disabled={idx == 0}
                                                    aria-label=format!("Move {} up", tr.title)
                                                    on:click=move |_| {
                                                        if let Some(before) = prev_rid.clone() {
                                                            move_row(rid_up.clone(), Some(before));
                                                        }
                                                    }
                                                ><Icon name="arrowUp"/></button>
                                                <button
                                                    type="button"
                                                    class="icon-button"
                                                    disabled={idx + 1 >= count}
                                                    aria-label=format!("Move {} down", tr.title)
                                                    on:click=move |_| {
                                                        move_row(rid_down.clone(), after_next_rid.clone());
                                                    }
                                                ><Icon name="arrowDown"/></button>
                                                <button
                                                    type="button"
                                                    class="icon-button"
                                                    aria-label=format!("Remove {} from playlist", tr.title)
                                                    on:click=move |_| remove_row(rid_rem.clone())
                                                ><Icon name="close"/></button>
                                            </div>
                                        </div>
                                    }
                                }).collect_view()}
                            </div>
                        }.into_any()
                    }}
                </div>
            }.into_any()
        }}

        <Show when=move || rename_open.get()>
            <Dialog
                title="Rename playlist"
                on_close=Callback::new(move |_| rename_open.set(false))
            >
                <form class="audio-dialog-form" on:submit=submit_rename>
                    <label>
                        "Name"
                        <input
                            type="text"
                            maxlength="200"
                            required
                            autofocus
                            prop:value=move || rename_val.get()
                            on:input=move |ev| rename_val.set(event_target_value(&ev))
                        />
                    </label>
                    {move || (!rename_err.get().is_empty()).then(|| view! {
                        <p class="error" role="alert">{rename_err.get()}</p>
                    })}
                    <div class="dialog-actions">
                        <button
                            type="button"
                            class="secondary-button"
                            on:click=move |_| rename_open.set(false)
                        >"Cancel"</button>
                        <button
                            type="submit"
                            class="primary-button"
                            disabled=move || rename_busy.get()
                        >{move || if rename_busy.get() { "Saving\u{2026}" } else { "Save" }}</button>
                    </div>
                </form>
            </Dialog>
        </Show>

        <Show when=move || delete_open.get()>
            <Dialog
                title="Delete playlist"
                on_close=Callback::new(move |_| delete_open.set(false))
            >
                <p>
                    {move || {
                        let name = detail.with(|d| d.as_ref().map(|p| p.name.clone()).unwrap_or_default());
                        format!(
                            "Delete playlist \"{name}\"? Your audio files in Files will not be affected."
                        )
                    }}
                </p>
                {move || (!delete_err.get().is_empty()).then(|| view! {
                    <p class="error" role="alert">{delete_err.get()}</p>
                })}
                <div class="dialog-actions">
                    <button
                        type="button"
                        class="secondary-button"
                        on:click=move |_| delete_open.set(false)
                    >"Cancel"</button>
                    <button
                        type="button"
                        class="danger-button"
                        disabled=move || delete_busy.get()
                        on:click=confirm_delete
                    >{move || if delete_busy.get() { "Deleting\u{2026}" } else { "Delete playlist" }}</button>
                </div>
            </Dialog>
        </Show>
    }
}
