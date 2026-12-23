//! Artwork components with graceful generated fallbacks when an audio file has no cover.

use leptos::prelude::*;

use super::model::{art_with_size, initials, tone_class};
use crate::icons::Icon;

#[component]
pub fn AudioCover(
    #[prop(into)] art: String,
    #[prop(into)] title: String,
    #[prop(optional, into)] subtitle: String,
    #[prop(optional, into)] size: String,
    #[prop(optional)] icon: Option<&'static str>,
) -> impl IntoView {
    let url = art_with_size(&art, &size);
    let failed = RwSignal::new(url.is_empty());
    let tone = tone_class(&format!("{title}{subtitle}"));
    let icon_name = icon.unwrap_or("disc");
    let url_sv = StoredValue::new(url);
    let title_sv = StoredValue::new(title);
    let sub_sv = StoredValue::new(subtitle);

    view! {
        <span class=format!("audio-cover-art {tone}")>
            {move || if !failed.get() {
                view! {
                    <img
                        src=url_sv.get_value()
                        alt=title_sv.get_value()
                        loading="lazy"
                        on:error=move |_| failed.set(true)
                    />
                }.into_any()
            } else {
                let t = title_sv.get_value();
                let s = sub_sv.get_value();
                view! {
                    <span class="audio-cover-fallback" aria-hidden="true">
                        <span class="audio-cover-ring">
                            <Icon name=icon_name/>
                        </span>
                        <span class="audio-cover-label">{t}</span>
                        {(!s.is_empty()).then(|| view! {
                            <span class="audio-cover-sub">{s}</span>
                        })}
                    </span>
                }.into_any()
            }}
        </span>
    }
}

#[component]
pub fn ArtistOrb(
    #[prop(into)] art: String,
    #[prop(into)] name: String,
    #[prop(optional)] large: bool,
) -> impl IntoView {
    let url = art_with_size(&art, "small");
    let failed = RwSignal::new(url.is_empty());
    let tone = tone_class(&name);
    let abbr = initials(&name);
    let url_sv = StoredValue::new(url);
    let name_sv = StoredValue::new(name);
    let cls = if large {
        format!("audio-artist-orb is-large {tone}")
    } else {
        format!("audio-artist-orb {tone}")
    };

    view! {
        <span class=cls>
            {move || if !failed.get() {
                view! {
                    <img
                        src=url_sv.get_value()
                        alt=name_sv.get_value()
                        loading="lazy"
                        on:error=move |_| failed.set(true)
                    />
                }.into_any()
            } else {
                view! { <span aria-hidden="true">{abbr.clone()}</span> }.into_any()
            }}
        </span>
    }
}

#[component]
pub fn MixCollage(#[prop(into)] art: Vec<String>, #[prop(into)] title: String) -> impl IntoView {
    let slots: Vec<String> = (0..4)
        .map(|i| art.get(i).cloned().unwrap_or_default())
        .collect();
    view! {
        <span class="audio-mix-collage" aria-hidden="true">
            {slots.into_iter().enumerate().map(|(i, src)| {
                let seed = format!("{title}-{i}");
                view! {
                    <span class="audio-mix-tile">
                        <AudioCover art=src title="" subtitle=seed size="small" />
                    </span>
                }
            }).collect_view()}
        </span>
    }
}
