//! Videos Home view (Variant B Cinema Stage): resume banner with Next up rail,
//! Continue watching, Next up, Recently added, indexing banner, and empty library guide.

use leptos::prelude::*;

use super::model::{
    DEFAULT_HOME_FOLDER, DEFAULT_MOVIES_FOLDER, DEFAULT_SERIES_FOLDER, PlayRequest, ResumeEntry,
    VideoOverview, VideoTitle, VideosLocation, VideosView, episode_code, format_duration,
    format_long_duration, format_remaining, format_resolution, section_folder_path,
};
use super::poster::{VideoPoster, VideoStill};
use crate::icons::Icon;

fn entry_title(entry: &ResumeEntry) -> String {
    entry
        .title
        .as_ref()
        .map(|t| t.name.clone())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| entry.item.display_title())
}

fn entry_backdrop(entry: &ResumeEntry) -> String {
    entry
        .title
        .as_ref()
        .map(|t| t.backdrop.clone())
        .filter(|b| !b.is_empty())
        .or_else(|| {
            if !entry.item.art.is_empty() {
                Some(entry.item.art.clone())
            } else {
                entry
                    .title
                    .as_ref()
                    .map(|t| t.art.clone())
                    .filter(|a| !a.is_empty())
            }
        })
        .unwrap_or_default()
}

fn entry_subtitle(entry: &ResumeEntry) -> String {
    let ep = episode_code(entry.item.season, entry.item.number, entry.item.number_end);
    let mut parts = Vec::new();
    if !ep.is_empty() {
        parts.push(ep);
    }
    if !entry.item.title.is_empty()
        && entry
            .title
            .as_ref()
            .is_some_and(|t| t.name != entry.item.title)
    {
        parts.push(entry.item.title.clone());
    }
    if let Some(st) = &entry.item.state {
        let left = format_remaining(st.position, entry.item.duration.max(st.duration));
        if !left.is_empty() {
            parts.push(left);
        }
    } else {
        let dur = format_long_duration(entry.item.duration);
        if !dur.is_empty() {
            parts.push(dur);
        }
    }
    parts.join(" \u{00b7} ")
}

#[component]
fn HomePosterCard(title: VideoTitle, on_open: Callback<String>) -> impl IntoView {
    let id = title.id.clone();
    let name = title.name.clone();
    let res = format_resolution(title.height);
    let badge = if title.shared {
        "Shared".to_owned()
    } else {
        res
    };
    let sub = {
        let mut parts = Vec::new();
        if title.year > 0 {
            parts.push(title.year.to_string());
        }
        if title.kind == "series" {
            if title.seasons > 0 {
                parts.push(if title.seasons == 1 {
                    "1 season".into()
                } else {
                    format!("{} seasons", title.seasons)
                });
            }
        } else {
            let dur = format_long_duration(title.duration);
            if !dur.is_empty() {
                parts.push(dur);
            }
        }
        parts.join(" \u{00b7} ")
    };
    let progress = title.progress_pct();
    let icon = if title.kind == "series" { "tv" } else { "film" };
    let year_s = if title.year > 0 {
        title.year.to_string()
    } else {
        String::new()
    };

    view! {
        <div class="vid-poster-card">
            <button
                type="button"
                class="vid-poster-open"
                aria-label=format!("Open {name}")
                on:click=move |_| on_open.run(id.clone())
            >
                <span class="vid-poster-frame">
                    <VideoPoster art=title.art title=name.clone() subtitle=year_s icon=icon />
                    {(!badge.is_empty()).then(|| view! {
                        <span class="vid-badge-tl">{badge}</span>
                    })}
                    {title.watched.then(|| view! {
                        <span class="vid-badge-watched" aria-label="Watched">
                            <Icon name="check"/>
                        </span>
                    })}
                    {(progress > 0.0 && progress < 100.0).then(|| view! {
                        <progress class="vid-card-progress" max="100" value=format!("{progress:.1}")></progress>
                    })}
                </span>
                <span class="vid-poster-title">{name.clone()}</span>
                {(!sub.is_empty()).then(|| view! {
                    <span class="vid-poster-sub num">{sub}</span>
                })}
            </button>
        </div>
    }
}

#[component]
pub fn VideosHome(
    overview: RwSignal<Option<VideoOverview>>,
    overview_error: RwSignal<String>,
    on_retry_overview: Callback<()>,
    on_navigate: Callback<VideosLocation>,
    on_play: Callback<PlayRequest>,
    on_open_settings: Callback<()>,
) -> impl IntoView {
    let go = move |view: VideosView| {
        on_navigate.run(VideosLocation {
            view,
            library: String::new(),
        });
    };

    let open_title = Callback::new(move |id: String| {
        go(VideosView::Title(id));
    });

    view! {
        <div class="vid-sheet-scroll">
            {move || {
                let err = overview_error.get();
                if !err.is_empty() && overview.with(Option::is_none) {
                    return view! {
                        <div class="vid-state-box is-error" role="alert">
                            <span class="vid-state-icon is-error"><Icon name="alert"/></span>
                            <h2>"Could not load your video library"</h2>
                            <p>{err}</p>
                            <button
                                type="button"
                                class="primary-button"
                                on:click=move |_| { on_retry_overview.try_run(()); }
                            >"Try again"</button>
                        </div>
                    }.into_any();
                }

                let Some(ov) = overview.get() else {
                    return view! {
                        <div class="vid-state-box" role="status">
                            <span class="vid-spinner is-large" aria-hidden="true"></span>
                            <p>"Loading your video library\u{2026}"</p>
                        </div>
                    }.into_any();
                };

                if ov.files == 0 && !ov.indexing && ov.libraries.is_empty() {
                    let movies_dir = section_folder_path(&ov, "movies", DEFAULT_MOVIES_FOLDER).to_owned();
                    let series_dir = section_folder_path(&ov, "series", DEFAULT_SERIES_FOLDER).to_owned();
                    let home_dir = section_folder_path(&ov, "home", DEFAULT_HOME_FOLDER).to_owned();
                    return view! {
                        <div class="vid-state-box">
                            <span class="vid-state-icon"><Icon name="film"/></span>
                            <h2>"No videos in your library yet"</h2>
                            <p>
                                "Put movies in "
                                <code class="mono">{movies_dir}</code>
                                ", series in "
                                <code class="mono">{series_dir}</code>
                                ", or home videos in "
                                <code class="mono">{home_dir}</code>
                                " in Files to start watching."
                            </p>
                            <div class="vid-state-actions">
                                <a href="/" class="primary-button">"Open Files"</a>
                                <button
                                    type="button"
                                    class="secondary-button"
                                    on:click=move |_| { on_open_settings.try_run(()); }
                                >"Choose folders"</button>
                            </div>
                        </div>
                    }.into_any();
                }

                let hero = ov.continue_list.first().cloned();
                let mut rail_entries: Vec<ResumeEntry> = ov.next.iter().take(3).cloned().collect();
                if rail_entries.len() < 3 {
                    for extra in ov.continue_list.iter().skip(1) {
                        if rail_entries.len() >= 3 {
                            break;
                        }
                        rail_entries.push(extra.clone());
                    }
                }
                let continue_items = ov.continue_list.clone();
                let next_items = ov.next.clone();
                let recent = ov.recent.clone();
                let movies_total = ov.titles.get("movie").copied().unwrap_or(0);
                let series_total = ov.titles.get("series").copied().unwrap_or(0);

                view! {
                    {ov.indexing.then(|| view! {
                        <div class="vid-banner" role="status">
                            <span class="vid-spinner" aria-hidden="true"></span>
                            <div class="vid-banner-text">
                                <strong>"Indexing your video folders"</strong>
                                <span>"Reading video streams, posters, and sidecar files in Files."</span>
                            </div>
                            <button
                                type="button"
                                class="secondary-button vid-sm-btn"
                                on:click=move |_| { on_retry_overview.try_run(()); }
                            >"Refresh"</button>
                        </div>
                    })}

                    {hero.map(|entry| {
                        let title_text = entry_title(&entry);
                        let bg = entry_backdrop(&entry);
                        let item_id = entry.item.id.clone();
                        let title_id = entry
                            .title
                            .as_ref()
                            .map(|t| t.id.clone())
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| entry.item.title_id.clone());
                        let ep = episode_code(entry.item.season, entry.item.number, entry.item.number_end);
                        let pos = entry.item.state.as_ref().map(|s| s.position).unwrap_or(0.0);
                        let left = format_remaining(pos, entry.item.duration);
                        let kicker = if left.is_empty() {
                            "Continue watching".to_owned()
                        } else {
                            format!("Continue watching \u{00b7} {left}")
                        };
                        let mut facts = Vec::new();
                        let year = entry.title.as_ref().map(|t| t.year).unwrap_or(entry.item.year);
                        if year > 0 {
                            facts.push(year.to_string());
                        }
                        if !ep.is_empty() {
                            facts.push(ep.clone());
                        }
                        let dur = format_long_duration(entry.item.duration);
                        if !dur.is_empty() {
                            facts.push(dur);
                        }
                        let res = format_resolution(entry.item.height);
                        if !res.is_empty() {
                            facts.push(res);
                        }
                        let ep_heading = if !ep.is_empty() && !entry.item.title.is_empty() && entry.item.title != title_text {
                            Some(entry.item.title.clone())
                        } else {
                            None
                        };
                        let pct = entry.item.progress_pct();
                        let has_rail = !rail_entries.is_empty();
                        let stage_cls = if has_rail {
                            "vid-hero-stage has-rail"
                        } else {
                            "vid-hero-stage"
                        };

                        view! {
                            <section class=stage_cls aria-label="Continue watching highlight">
                                <div class="vid-hero-bg">
                                    <VideoStill art=bg alt="" seed=title_text.clone() size="large" />
                                </div>
                                <div class="vid-hero-scrim" aria-hidden="true"></div>
                                <div class="vid-hero-content">
                                    <span class="vid-hero-kicker">{kicker}</span>
                                    <h1 class="vid-hero-title">{title_text.clone()}</h1>
                                    {ep_heading.map(|eh| view! {
                                        <p class="vid-hero-ep">{eh}</p>
                                    })}
                                    {(!facts.is_empty()).then(|| view! {
                                        <div class="vid-hero-facts num">
                                            {facts.into_iter().map(|f| view! { <span>{f}</span> }).collect_view()}
                                        </div>
                                    })}
                                    {(pct > 0.0).then(|| view! {
                                        <progress class="vid-hero-progress" max="100" value=format!("{pct:.1}")></progress>
                                    })}
                                    <div class="vid-hero-actions">
                                        <button
                                            type="button"
                                            class="primary-button vid-hero-play"
                                            disabled=entry.item.unreadable()
                                            on:click=move |_| {
                                                on_play.run(PlayRequest {
                                                    item_id: item_id.clone(),
                                                    start_over: false,
                                                });
                                            }
                                        >
                                            <Icon name="play"/>
                                            <span>{if pos > 1.0 { format!("Resume {}", format_duration(pos)) } else { "Play".into() }}</span>
                                        </button>
                                        {(!title_id.is_empty()).then(|| view! {
                                            <button
                                                type="button"
                                                class="secondary-button vid-on-dark"
                                                on:click=move |_| go(VideosView::Title(title_id.clone()))
                                            >"Details"</button>
                                        })}
                                    </div>
                                </div>
                                {has_rail.then(|| view! {
                                    <div class="vid-hero-rail" aria-label="Next up">
                                        <div class="vid-hero-rail-title">"Next up"</div>
                                        {rail_entries.clone().into_iter().map(|re| {
                                            let r_title = entry_title(&re);
                                            let r_sub = entry_subtitle(&re);
                                            let r_art = entry_backdrop(&re);
                                            let r_item = re.item.id.clone();
                                            let r_unreadable = re.item.unreadable();
                                            let r_tid = re.title.as_ref().map(|t| t.id.clone()).unwrap_or_else(|| re.item.title_id.clone());
                                            view! {
                                                <button
                                                    type="button"
                                                    class="vid-hq-item"
                                                    on:click=move |_| {
                                                        if !r_unreadable {
                                                            on_play.run(PlayRequest { item_id: r_item.clone(), start_over: false });
                                                        } else if !r_tid.is_empty() {
                                                            go(VideosView::Title(r_tid.clone()));
                                                        }
                                                    }
                                                >
                                                    <span class="vid-hq-thumb">
                                                        <VideoStill art=r_art alt="" seed=r_title.clone() size="small" />
                                                    </span>
                                                    <span class="vid-hq-meta">
                                                        <strong>{r_title}</strong>
                                                        <small>{r_sub}</small>
                                                    </span>
                                                </button>
                                            }
                                        }).collect_view()}
                                    </div>
                                })}
                            </section>
                        }
                    })}

                    {(!continue_items.is_empty()).then(|| view! {
                        <section class="vid-sec" aria-label="Continue watching">
                            <div class="vid-sec-head">
                                <h2>"Continue watching"</h2>
                            </div>
                            <div class="vid-shelf-row">
                                {continue_items.into_iter().map(|entry| {
                                    let heading = entry_title(&entry);
                                    let sub = entry_subtitle(&entry);
                                    let art = entry_backdrop(&entry);
                                    let pos = entry.item.state.as_ref().map(|s| s.position).unwrap_or(0.0);
                                    let badge = if pos > 1.0 {
                                        format_duration(pos)
                                    } else {
                                        episode_code(entry.item.season, entry.item.number, entry.item.number_end)
                                    };
                                    let pct = entry.item.progress_pct();
                                    let fid = entry.item.id.clone();
                                    let unreadable = entry.item.unreadable();
                                    view! {
                                        <button
                                            type="button"
                                            class="vid-cw-card"
                                            disabled=unreadable
                                            on:click=move |_| {
                                                on_play.run(PlayRequest {
                                                    item_id: fid.clone(),
                                                    start_over: false,
                                                });
                                            }
                                        >
                                            <span class="vid-cw-frame">
                                                <VideoStill art=art alt=heading.clone() size="small" />
                                                <span class="vid-cw-play-badge">
                                                    <Icon name="play"/>
                                                    <span class="num">{if badge.is_empty() { "Resume".into() } else { badge }}</span>
                                                </span>
                                                {(pct > 0.0).then(|| view! {
                                                    <progress class="vid-card-progress" max="100" value=format!("{pct:.1}")></progress>
                                                })}
                                            </span>
                                            <span class="vid-cw-meta">
                                                <span class="vid-cw-title">{heading}</span>
                                                <span class="vid-cw-sub num">{sub}</span>
                                            </span>
                                        </button>
                                    }
                                }).collect_view()}
                            </div>
                        </section>
                    })}

                    {(!next_items.is_empty()).then(|| view! {
                        <section class="vid-sec" aria-label="Next up">
                            <div class="vid-sec-head">
                                <h2>"Next up"</h2>
                                {(series_total > 0).then(|| view! {
                                    <button
                                        type="button"
                                        class="vid-sec-link"
                                        on:click=move |_| go(VideosView::Series)
                                    >{format!("All {series_total} series")}</button>
                                })}
                            </div>
                            <div class="vid-shelf-row">
                                {next_items.into_iter().map(|entry| {
                                    let heading = entry_title(&entry);
                                    let sub = entry_subtitle(&entry);
                                    let art = entry_backdrop(&entry);
                                    let ep = episode_code(entry.item.season, entry.item.number, entry.item.number_end);
                                    let fid = entry.item.id.clone();
                                    let unreadable = entry.item.unreadable();
                                    view! {
                                        <button
                                            type="button"
                                            class="vid-cw-card"
                                            disabled=unreadable
                                            on:click=move |_| {
                                                on_play.run(PlayRequest {
                                                    item_id: fid.clone(),
                                                    start_over: false,
                                                });
                                            }
                                        >
                                            <span class="vid-cw-frame">
                                                <VideoStill art=art alt=heading.clone() size="small" />
                                                <span class="vid-cw-play-badge">
                                                    <Icon name="play"/>
                                                    <span class="num">{if ep.is_empty() { "Play".into() } else { ep }}</span>
                                                </span>
                                            </span>
                                            <span class="vid-cw-meta">
                                                <span class="vid-cw-title">{heading}</span>
                                                <span class="vid-cw-sub num">{sub}</span>
                                            </span>
                                        </button>
                                    }
                                }).collect_view()}
                            </div>
                        </section>
                    })}

                    {(!recent.is_empty()).then(|| view! {
                        <section class="vid-sec" aria-label="Recently added">
                            <div class="vid-sec-head">
                                <h2>"Recently added"</h2>
                                {(movies_total > 0).then(|| view! {
                                    <button
                                        type="button"
                                        class="vid-sec-link"
                                        on:click=move |_| go(VideosView::Movies)
                                    >{format!("All {movies_total} movies")}</button>
                                })}
                            </div>
                            <div class="vid-shelf-row">
                                {recent.into_iter().map(|t| view! {
                                    <HomePosterCard title=t on_open=open_title />
                                }).collect_view()}
                            </div>
                        </section>
                    })}
                }.into_any()
            }}
        </div>
    }
}
