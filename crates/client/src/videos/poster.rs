//! Poster, still/backdrop, and cast avatar components with graceful fallbacks when art gives 404.

use leptos::prelude::*;

use super::model::{art_with_size, initials, tone_class};
use crate::icons::Icon;

/// A 2:3 poster image with a typographic Twilight placeholder on missing/404 artwork.
#[component]
pub fn VideoPoster(
    #[prop(into)] art: String,
    #[prop(into)] title: String,
    #[prop(optional, into)] subtitle: String,
    #[prop(optional, into)] size: String,
    #[prop(optional)] icon: Option<&'static str>,
) -> impl IntoView {
    let url = art_with_size(&art, &size);
    let failed = RwSignal::new(url.is_empty());
    let tone = tone_class(&format!("{title}{subtitle}"));
    let icon_name = icon.unwrap_or("film");
    let url_sv = StoredValue::new(url);
    let title_sv = StoredValue::new(title);
    let sub_sv = StoredValue::new(subtitle);

    view! {
        <span class=format!("vid-poster-art {tone}")>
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
                    <span class="vid-poster-fallback" aria-hidden="true">
                        <span class="vid-poster-ring">
                            <Icon name=icon_name/>
                        </span>
                        <span class="vid-poster-fallback-title">{t}</span>
                        {(!s.is_empty()).then(|| view! {
                            <span class="vid-poster-fallback-sub">{s}</span>
                        })}
                    </span>
                }.into_any()
            }}
        </span>
    }
}

/// A 16:9 still or backdrop image with a calm dark fallback when artwork is absent or 404.
#[component]
pub fn VideoStill(
    #[prop(into)] art: String,
    #[prop(into)] alt: String,
    #[prop(optional, into)] seed: String,
    #[prop(optional, into)] size: String,
    #[prop(optional)] icon: Option<&'static str>,
) -> impl IntoView {
    let url = art_with_size(&art, &size);
    let failed = RwSignal::new(url.is_empty());
    let tone = tone_class(if seed.is_empty() { &alt } else { &seed });
    let icon_name = icon.unwrap_or("video");
    let url_sv = StoredValue::new(url);
    let alt_sv = StoredValue::new(alt);

    view! {
        <span class=format!("vid-still-art {tone}")>
            {move || if !failed.get() {
                view! {
                    <img
                        src=url_sv.get_value()
                        alt=alt_sv.get_value()
                        loading="lazy"
                        on:error=move |_| failed.set(true)
                    />
                }.into_any()
            } else {
                view! {
                    <span class="vid-still-fallback" aria-hidden="true">
                        <Icon name=icon_name/>
                    </span>
                }.into_any()
            }}
        </span>
    }
}

/// Deterministic initials avatar for cast members.
#[component]
pub fn CastAvatar(#[prop(into)] name: String) -> impl IntoView {
    let tone = tone_class(&name);
    let abbr = initials(&name);
    view! {
        <span class=format!("vid-cast-av {tone}") aria-hidden="true">{abbr}</span>
    }
}
