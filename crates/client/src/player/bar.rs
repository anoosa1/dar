//! The playback bar below every app, shown while the queue holds something.

use leptos::prelude::*;

use super::use_player;
use crate::icons::Icon;

#[component]
pub fn PlaybackBar() -> impl IntoView {
    let player = use_player();
    move || {
        player.current.get().map(|track| {
            view! {
                <section class="playback-bar" aria-label="Playback">
                    <strong>{track.title}</strong>
                    <button aria-label=move || if player.playing.get() { "Pause" } else { "Play" } on:click=move |_| player.toggle()>
                        <Icon name="play"/>
                    </button>
                </section>
            }
        })
    }
}
