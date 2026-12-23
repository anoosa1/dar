//! Videos.

use leptos::prelude::*;

use crate::api::BrowserSession;
use crate::shell::WorkspaceHeader;

#[component]
pub fn VideosWorkspace(session: BrowserSession, on_signed_out: Callback<()>) -> impl IntoView {
    view! {
        <WorkspaceHeader app="videos" session=session on_signed_out=on_signed_out/>
        <main class="videos-workspace"><h1>"videos"</h1></main>
    }
}
