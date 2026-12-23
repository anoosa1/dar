//! Audio.

use leptos::prelude::*;

use crate::api::BrowserSession;
use crate::shell::WorkspaceHeader;

#[component]
pub fn AudioWorkspace(session: BrowserSession, on_signed_out: Callback<()>) -> impl IntoView {
    view! {
        <WorkspaceHeader app="audio" session=session on_signed_out=on_signed_out/>
        <main class="audio-workspace"><h1>"audio"</h1></main>
    }
}
