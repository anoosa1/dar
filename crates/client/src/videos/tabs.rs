//! Direction B top section tabs at the top of the Videos main sheet.

use leptos::prelude::*;

use super::model::{VideoOverview, VideosLocation, VideosView};

#[component]
pub fn VideosSectionTabs(
    location: RwSignal<VideosLocation>,
    overview: RwSignal<Option<VideoOverview>>,
    on_navigate: Callback<VideosLocation>,
) -> impl IntoView {
    let shared_name = Memo::new(move |_| {
        let lib = location.with(|l| l.library.clone());
        if lib.is_empty() {
            return None;
        }
        overview.with(|ov| {
            ov.as_ref()
                .and_then(|o| o.libraries.iter().find(|l| l.id == lib))
                .map(|l| l.name.clone())
        })
    });

    let go = move |view: VideosView| {
        let lib = location.with_untracked(|l| l.library.clone());
        let next_lib = if matches!(view, VideosView::Home | VideosView::Collections) {
            String::new()
        } else {
            lib
        };
        on_navigate.run(VideosLocation {
            view,
            library: next_lib,
        });
    };

    let tabs: [(&'static str, VideosView); 5] = [
        ("Home", VideosView::Home),
        ("Movies", VideosView::Movies),
        ("Series", VideosView::Series),
        ("Home videos", VideosView::HomeVideos),
        ("Collections", VideosView::Collections),
    ];

    view! {
        <nav class="vid-section-tabs" aria-label="Videos sections">
            <div class="vid-tabs-track">
                {tabs.into_iter().map(|(label, target)| {
                    let t_active = target.clone();
                    let t_cur = target.clone();
                    let t_go = target.clone();
                    let is_active = move || {
                        let loc = location.get();
                        match (&loc.view, &t_active) {
                            (VideosView::Home, VideosView::Home) => loc.library.is_empty(),
                            (VideosView::Collections | VideosView::List(_), VideosView::Collections) => true,
                            (a, b) => a == b,
                        }
                    };
                    let is_current = move || {
                        let loc = location.get();
                        match (&loc.view, &t_cur) {
                            (VideosView::Home, VideosView::Home) => loc.library.is_empty(),
                            (VideosView::Collections | VideosView::List(_), VideosView::Collections) => true,
                            (a, b) => a == b,
                        }
                    };
                    view! {
                        <button
                            type="button"
                            class=move || if is_active() { "vid-section-tab is-active" } else { "vid-section-tab" }
                            aria-current=move || is_current().then_some("page")
                            on:click=move |_| go(t_go.clone())
                        >{label}</button>
                    }
                }).collect_view()}
            </div>
            {move || shared_name.get().map(|name| view! {
                <span class="vid-pill is-tonal vid-tabs-shared">
                    {format!("{name} \u{00b7} Read-only")}
                </span>
            })}
        </nav>
    }
}
