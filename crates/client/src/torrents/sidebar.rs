//! Dar Torrents left sidebar: "+ Add torrent" CTA, smart views with live counts,
//! Dar Files destination folders, live SVG bandwidth sparkline, Turtle alt-speed toggle,
//! quota meter, and Torrents settings entry.

use std::collections::BTreeMap;

use leptos::prelude::*;

use crate::icons::Icon;
use crate::settings::AppSettingsButton;
use crate::torrents::model::{
    GlobalStats, QuotaInfo, SpeedHistoryPoint, TorrentSummary, format_bytes, format_speed,
};

/// Active sidebar navigation filter.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum TorrentFilter {
    #[default]
    All,
    Downloading,
    Seeding,
    InFiles,
    Paused,
    Errors,
    Folder(String),
}

impl TorrentFilter {
    pub fn matches(&self, t: &TorrentSummary) -> bool {
        match self {
            Self::All => true,
            Self::Downloading => matches!(
                t.state.as_str(),
                "downloading" | "metadata" | "checking" | "committing" | "queued"
            ),
            Self::Seeding => t.state == "seeding",
            Self::InFiles => {
                t.committed_count > 0 || matches!(t.state.as_str(), "completed" | "seeding")
            }
            Self::Paused => t.state == "paused",
            Self::Errors => t.state == "error" || !t.error.is_empty(),
            Self::Folder(folder_id) => &t.destination_folder_id == folder_id,
        }
    }

    pub fn title(&self, torrents: &[TorrentSummary]) -> String {
        match self {
            Self::All => "All transfers".to_owned(),
            Self::Downloading => "Downloading".to_owned(),
            Self::Seeding => "Seeding".to_owned(),
            Self::InFiles => "In Files".to_owned(),
            Self::Paused => "Paused".to_owned(),
            Self::Errors => "Errors".to_owned(),
            Self::Folder(fid) => torrents
                .iter()
                .find(|t| &t.destination_folder_id == fid && !t.destination_path.is_empty())
                .map(|t| t.destination_path.clone())
                .unwrap_or_else(|| "All files".to_owned()),
        }
    }
}

fn sparkline_points(values: &[u64], max_val: u64) -> String {
    if values.is_empty() {
        return String::new();
    }
    let width = 200.0f64;
    let height = 28.0f64;
    let pad_y = 2.0f64;
    let usable_h = height - pad_y * 2.0;
    let denom = max_val.max(1) as f64;
    if values.len() == 1 {
        let y = height - pad_y - (values[0] as f64 / denom) * usable_h;
        return format!("0,{y:.1} {width:.1},{y:.1}");
    }
    let step = width / (values.len() - 1) as f64;
    values
        .iter()
        .enumerate()
        .map(|(i, &v)| {
            let x = i as f64 * step;
            let y = height - pad_y - ((v as f64 / denom).clamp(0.0, 1.0) * usable_h);
            format!("{x:.1},{y:.1}")
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[component]
pub fn TorrentsSidebar(
    torrents: RwSignal<Vec<TorrentSummary>>,
    global: RwSignal<GlobalStats>,
    quota: RwSignal<QuotaInfo>,
    history: RwSignal<Vec<SpeedHistoryPoint>>,
    filter: RwSignal<TorrentFilter>,
    alt_speed_busy: RwSignal<bool>,
    on_add: Callback<()>,
    on_toggle_alt_speed: Callback<()>,
    on_settings: Callback<()>,
) -> impl IntoView {
    let counts = Memo::new(move |_| {
        torrents.with(|list| {
            let all = list.len();
            let downloading = list
                .iter()
                .filter(|t| TorrentFilter::Downloading.matches(t))
                .count();
            let seeding = list
                .iter()
                .filter(|t| TorrentFilter::Seeding.matches(t))
                .count();
            let in_files = list
                .iter()
                .filter(|t| TorrentFilter::InFiles.matches(t))
                .count();
            let paused = list
                .iter()
                .filter(|t| TorrentFilter::Paused.matches(t))
                .count();
            let errors = list
                .iter()
                .filter(|t| TorrentFilter::Errors.matches(t))
                .count();
            (all, downloading, seeding, in_files, paused, errors)
        })
    });

    let folders = Memo::new(move |_| {
        torrents.with(|list| {
            let mut map: BTreeMap<String, (String, usize)> = BTreeMap::new();
            for t in list {
                let label = if t.destination_path.trim().is_empty() {
                    "All files".to_owned()
                } else {
                    t.destination_path.clone()
                };
                let entry = map
                    .entry(t.destination_folder_id.clone())
                    .or_insert_with(|| (label, 0));
                entry.1 += 1;
            }
            let mut out: Vec<(String, String, usize)> = map
                .into_iter()
                .map(|(id, (path, count))| (id, path, count))
                .collect();
            out.sort_by(|a, b| a.1.to_lowercase().cmp(&b.1.to_lowercase()));
            out
        })
    });

    let views: [(&'static str, &'static str, TorrentFilter); 6] = [
        ("All transfers", "download", TorrentFilter::All),
        ("Downloading", "arrowDown", TorrentFilter::Downloading),
        ("Seeding", "upload", TorrentFilter::Seeding),
        ("In Files", "folder", TorrentFilter::InFiles),
        ("Paused", "pause", TorrentFilter::Paused),
        ("Errors", "alert", TorrentFilter::Errors),
    ];

    view! {
        <aside class="sidebar torrents-sidebar" aria-label="Torrents navigation">
            <button
                type="button"
                class="new-button ui-new"
                on:click=move |_| { on_add.try_run(()); }
            >
                <Icon name="plus"/>
                <span>"Add torrent"</span>
            </button>

            <div class="torrents-side-scroll">
                <nav aria-label="Transfer views">
                    {views.into_iter().map(|(label, icon, target)| {
                        let target_cmp = target.clone();
                        let target_click = target.clone();
                        let target_cnt = target.clone();
                        let is_active = Signal::derive(move || filter.get() == target_cmp);
                        view! {
                            <button
                                type="button"
                                class=move || if is_active.get() { "nav-item active" } else { "nav-item" }
                                aria-current=move || is_active.get().then_some("page")
                                on:click=move |_| filter.set(target_click.clone())
                            >
                                <Icon name=icon/>
                                <span class="torrents-nav-label">{label}</span>
                                <span class="torrents-nav-count torrents-num">{move || {
                                    let (all, dl, seed, inf, p, err) = counts.get();
                                    match target_cnt {
                                        TorrentFilter::All => all,
                                        TorrentFilter::Downloading => dl,
                                        TorrentFilter::Seeding => seed,
                                        TorrentFilter::InFiles => inf,
                                        TorrentFilter::Paused => p,
                                        TorrentFilter::Errors => err,
                                        TorrentFilter::Folder(_) => 0,
                                    }
                                }}</span>
                            </button>
                        }
                    }).collect_view()}
                </nav>

                {move || {
                    let list = folders.get();
                    (!list.is_empty()).then(|| view! {
                        <div class="nav-divider" aria-hidden="true"></div>
                        <div class="pim-sidebar-heading"><span>"Destinations"</span></div>
                        <nav aria-label="Dar Files destinations">
                            {list.into_iter().map(|(fid, path, count)| {
                                let target = TorrentFilter::Folder(fid.clone());
                                let target_cmp = target.clone();
                                let is_active = Signal::derive(move || filter.get() == target_cmp);
                                let display = path
                                    .rsplit('/')
                                    .find(|s| !s.is_empty())
                                    .unwrap_or(&path)
                                    .to_owned();
                                view! {
                                    <button
                                        type="button"
                                        class=move || if is_active.get() { "nav-item active" } else { "nav-item" }
                                        aria-current=move || is_active.get().then_some("page")
                                        title=path.clone()
                                        on:click=move |_| filter.set(target.clone())
                                    >
                                        <Icon name="folder"/>
                                        <span class="torrents-nav-label">{display}</span>
                                        <span class="torrents-nav-count torrents-num">{count}</span>
                                    </button>
                                }
                            }).collect_view()}
                        </nav>
                    })
                }}
            </div>

            <div class="torrents-side-foot">
                <section class="torrents-speed-card" aria-label="Bandwidth">
                    <div class="torrents-card-row">
                        <span class="torrents-speed-down torrents-num">
                            {move || format!("\u{2193} {}", format_speed(global.with(|g| g.down_bps)))}
                        </span>
                        <span class="torrents-speed-up torrents-num">
                            {move || format!("\u{2191} {}", format_speed(global.with(|g| g.up_bps)))}
                        </span>
                    </div>

                    {move || {
                        let pts = history.get();
                        let downs: Vec<u64> = pts.iter().map(SpeedHistoryPoint::down_bps).collect();
                        let ups: Vec<u64> = pts.iter().map(SpeedHistoryPoint::up_bps).collect();
                        let max_bps = downs
                            .iter()
                            .chain(ups.iter())
                            .copied()
                            .max()
                            .unwrap_or(1)
                            .max(1024);
                        let down_poly = sparkline_points(&downs, max_bps);
                        let up_poly = sparkline_points(&ups, max_bps);
                        view! {
                            <svg
                                viewBox="0 0 200 28"
                                width="100%"
                                height="28"
                                fill="none"
                                aria-hidden="true"
                            >
                                <g class="torrents-speed-down">
                                    {(!down_poly.is_empty()).then(|| view! {
                                        <polyline
                                            points=down_poly
                                            stroke="currentColor"
                                            stroke-width="1.6"
                                            stroke-linecap="round"
                                            stroke-linejoin="round"
                                        />
                                    })}
                                </g>
                                <g class="torrents-speed-up">
                                    {(!up_poly.is_empty()).then(|| view! {
                                        <polyline
                                            points=up_poly
                                            stroke="currentColor"
                                            stroke-width="1.4"
                                            stroke-linecap="round"
                                            stroke-linejoin="round"
                                            stroke-dasharray="3 2"
                                        />
                                    })}
                                </g>
                            </svg>
                        }
                    }}

                    <div class="torrents-card-row">
                        <span class="torrents-speed-meta torrents-num">
                            {move || {
                                let g = global.get();
                                let dht = if g.dht_enabled { "DHT on" } else { "DHT off" };
                                if g.listen_port > 0 {
                                    format!("Port {} \u{00b7} {dht}", g.listen_port)
                                } else {
                                    dht.to_owned()
                                }
                            }}
                        </span>
                        <button
                            type="button"
                            data-keep-drawer=""
                            class=move || if global.with(|g| g.alt_speed) { "torrents-alt-toggle is-active" } else { "torrents-alt-toggle" }
                            aria-pressed=move || global.with(|g| g.alt_speed).to_string()
                            disabled=move || alt_speed_busy.get()
                            title="Toggle alternate speed limits (A)"
                            on:click=move |_| { on_toggle_alt_speed.try_run(()); }
                        >
                            {move || if global.with(|g| g.alt_speed) { "Turtle ON" } else { "Turtle" }}
                        </button>
                    </div>
                </section>

                {move || {
                    let q = quota.get();
                    (q.quota > 0.0).then(|| {
                        let used = (q.used + q.reserved).max(0.0);
                        let pct = ((used / q.quota) * 100.0).clamp(0.0, 100.0).round() as u8;
                        let prog_cls = if pct >= 95 {
                            "torrents-progress is-thin is-error"
                        } else if pct >= 80 {
                            "torrents-progress is-thin is-paused"
                        } else {
                            "torrents-progress is-thin"
                        };
                        view! {
                            <section class="torrents-quota-card" aria-label="Dar Files storage quota">
                                <div class="torrents-card-row">
                                    <span class="torrents-speed-meta">"Dar Files quota"</span>
                                    <span class="torrents-speed-meta torrents-num">{format!("{pct}%")}</span>
                                </div>
                                <progress class=prog_cls max="100" value=pct.to_string()/>
                                <span class="torrents-speed-meta torrents-num">
                                    {format!("{} / {}", format_bytes(used), format_bytes(q.quota))}
                                </span>
                            </section>
                        }
                    })
                }}

                <AppSettingsButton app="torrents" on_click=on_settings/>
            </div>
        </aside>
    }
}
