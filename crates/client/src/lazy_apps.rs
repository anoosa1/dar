//! Code that loads on first use. Each `#[lazy]` function below becomes its own WebAssembly
//! chunk (split out by `wasm-split-cli` in xtask/src/client.rs), so the initial bundle holds
//! only the app frame, authentication, spotlight search, and shared state. Landing routes start
//! preloading their chunk immediately alongside session checks, and hovering or focusing nav
//! links preloads the target app before click.

use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::api::BrowserSession;
use crate::files::FileEntry;

/// Builds a loaded app workspace.
type Build = fn(BrowserSession, Callback<()>) -> AnyView;

macro_rules! lazy_apps {
    ($($app:ident => $kind:literal, $chunk:ident, $component:path;)*) => {
        $(
            // The chunk hands back the app's constructor, not the app: the app is then built in
            // one pass with its DOM, as an app in the main module is. (Building it as the chunk
            // arrives would subscribe its effects before its DOM, so they would run first.)
            #[leptos::lazy]
            fn $chunk() -> Build {
                |session, on_signed_out| view! { <$component session=session on_signed_out=on_signed_out/> }.into_any()
            }
        )*

        /// An app that loads lazily, named by its path segment.
        #[derive(Clone, Copy, PartialEq, Eq, Debug)]
        pub enum LazyApp { $($app,)* }

        impl LazyApp {
            /// The app's path segment.
            pub fn kind(self) -> &'static str {
                match self {
                    $(Self::$app => $kind,)*
                }
            }

            pub fn from_kind(kind: &str) -> Option<Self> {
                match kind {
                    $($kind => Some(Self::$app),)*
                    _ => None,
                }
            }

            async fn load(self) -> Build {
                match self {
                    $(Self::$app => $chunk().await,)*
                }
            }

            /// Preloads this app's wasm chunk at most once per page load.
            pub fn preload(self) {
                let bit = 1u32 << (self as u32);
                let already = PRELOADED_APPS.with(|mask| {
                    let seen = mask.get();
                    if seen & bit != 0 {
                        true
                    } else {
                        mask.set(seen | bit);
                        false
                    }
                });
                if !already {
                    match self {
                        $(Self::$app => { let _ = leptos::lazy_preload!($chunk); })*
                    }
                }
            }
        }
    };
}

lazy_apps! {
    Files => "files", files_app, crate::files::Files;
    News => "news", news_app, crate::news::NewsWorkspace;
    Mail => "mail", mail_app, crate::mail::MailWorkspace;
    Chat => "chat", chat_app, crate::chat::ChatWorkspace;
    Photos => "photos", photos_app, crate::photos::PhotosWorkspace;
    Videos => "videos", videos_app, crate::videos::VideosWorkspace;
    Audio => "audio", audio_app, crate::audio::AudioWorkspace;
    Books => "books", books_app, crate::books::BooksWorkspace;
    Git => "git", git_app, crate::git::GitWorkspace;
    Agent => "agent", agent_app, crate::agent::AgentWorkspace;
    Notes => "notes", notes_app, crate::workspace::Notes;
    Tasks => "tasks", tasks_app, crate::workspace::TasksWorkspace;
    Prayers => "prayers", prayers_app, crate::prayers::PrayersWorkspace;
    Torrents => "torrents", torrents_app, crate::torrents::TorrentsWorkspace;
    Contacts => "contacts", contacts_app, crate::pim::contacts::Contacts;
    Calendar => "calendar", calendar_app, crate::pim::calendar::Calendar;
    Settings => "identity", settings_app, crate::identity::IdentitySettings;
}

thread_local! {
    static PRELOADED_APPS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    static PRELOADED_EXTRA: std::cell::Cell<u8> = const { std::cell::Cell::new(0) };
}

fn preload_extra(slot: u8, start: impl FnOnce()) {
    let bit = 1u8 << slot;
    let already = PRELOADED_EXTRA.with(|mask| {
        let seen = mask.get();
        if seen & bit != 0 {
            true
        } else {
            mask.set(seen | bit);
            false
        }
    });
    if !already {
        start();
    }
}

fn render_lazy<F, Fut>(
    load: impl FnOnce() -> Fut,
    render: impl Fn(F) -> AnyView + Send + Sync + 'static,
    fallback: impl Fn() -> AnyView + Send + Sync + 'static,
) -> AnyView
where
    F: Copy + Send + Sync + 'static,
    Fut: std::future::Future<Output = F> + 'static,
{
    use futures::FutureExt;
    let mut fut = Box::pin(load());
    // Code that has loaded already renders at once, without a fallback flash.
    if let Some(build) = fut.as_mut().now_or_never() {
        return render(build);
    }
    let loaded = RwSignal::new(None::<F>);
    spawn_local(async move {
        loaded.try_set(Some(fut.await));
    });
    // Built under this closure so effects are disposed cleanly with the wrapper.
    (move || match loaded.get() {
        Some(build) => render(build),
        None => fallback(),
    })
    .into_any()
}

/// Renders a lazy app: "Opening app…" inside the app shell until its code arrives.
#[component]
pub fn LoadApp(app: LazyApp, session: BrowserSession, on_signed_out: Callback<()>) -> AnyView {
    let session_sv = StoredValue::new(session.clone());
    render_lazy(
        || app.load(),
        move |build| build(session_sv.get_value(), on_signed_out),
        move || {
            let kind = if app.kind() == "identity" { "settings" } else { app.kind() };
            view! {
                <div class="app-shell">
                    <crate::shell::WorkspaceHeader app=kind session=session.clone() on_signed_out=on_signed_out/>
                    <main class="startup-state" aria-busy="true"><div class="brand-mark"></div><p role="status">"Opening app\u{2026}"</p></main>
                </div>
            }
            .into_any()
        },
    )
}

type BuildPublicPhotos = fn() -> AnyView;

#[leptos::lazy]
fn public_photos_chunk() -> BuildPublicPhotos {
    || view! { <crate::photos::PublicPhotos/> }.into_any()
}

pub fn preload_public_photos() {
    preload_extra(0, || {
        let _ = leptos::lazy_preload!(public_photos_chunk);
    });
}

#[component]
pub fn LoadPublicPhotos() -> AnyView {
    render_lazy(
        public_photos_chunk,
        |build| build(),
        || view! { <main class="startup-state" aria-busy="true"><div class="brand-mark"></div><p role="status">"Opening\u{2026}"</p></main> }.into_any(),
    )
}

type BuildIdentityInteraction = fn(Signal<Option<BrowserSession>>, Callback<BrowserSession>) -> AnyView;

#[leptos::lazy]
fn identity_interaction_chunk() -> BuildIdentityInteraction {
    |session, on_login| {
        view! { <crate::identity::IdentityInteraction session=session on_login=on_login/> }
            .into_any()
    }
}

pub fn preload_identity_interaction() {
    preload_extra(1, || {
        let _ = leptos::lazy_preload!(identity_interaction_chunk);
    });
}

#[component]
pub fn LoadIdentityInteraction(
    #[prop(into)] session: Signal<Option<BrowserSession>>,
    on_login: Callback<BrowserSession>,
) -> AnyView {
    render_lazy(
        identity_interaction_chunk,
        move |build| build(session, on_login),
        || view! { <main class="startup-state" aria-busy="true"><div class="brand-mark"></div><p role="status">"Opening\u{2026}"</p></main> }.into_any(),
    )
}

type BuildInstalledAppPage = fn(String, BrowserSession, Callback<()>) -> AnyView;

#[leptos::lazy]
fn installed_app_page_chunk() -> BuildInstalledAppPage {
    |id, session, on_signed_out| {
        view! { <crate::installed_apps::InstalledAppPage id=id session=session on_signed_out=on_signed_out/> }
            .into_any()
    }
}

pub fn preload_installed_app_page() {
    preload_extra(2, || {
        let _ = leptos::lazy_preload!(installed_app_page_chunk);
    });
}

#[component]
pub fn LoadInstalledAppPage(
    id: String,
    session: BrowserSession,
    on_signed_out: Callback<()>,
) -> AnyView {
    let id_sv = StoredValue::new(id);
    let session_sv = StoredValue::new(session.clone());
    render_lazy(
        installed_app_page_chunk,
        move |build| build(id_sv.get_value(), session_sv.get_value(), on_signed_out),
        move || {
            let app = format!("app:{}", id_sv.get_value());
            view! {
                <div class="app-shell">
                    <crate::shell::WorkspaceHeader app=app session=session.clone() on_signed_out=on_signed_out/>
                    <main class="startup-state" aria-busy="true"><div class="brand-mark"></div><p role="status">"Opening app\u{2026}"</p></main>
                </div>
            }
            .into_any()
        },
    )
}

type BuildPdfView = fn(Signal<String>, Signal<String>, String, Option<Callback<String>>) -> AnyView;

#[leptos::lazy]
fn pdf_view_chunk() -> BuildPdfView {
    |url, label, class_name, on_error| match on_error {
        Some(on_error) => {
            view! { <crate::books::PdfView url=url label=label class_name=class_name on_error=on_error/> }
                .into_any()
        }
        None => {
            view! { <crate::books::PdfView url=url label=label class_name=class_name/> }.into_any()
        }
    }
}

#[component]
pub fn LoadPdfView(
    #[prop(into)] url: Signal<String>,
    #[prop(into)] label: Signal<String>,
    #[prop(optional, into)] class_name: String,
    #[prop(optional)] on_error: Option<Callback<String>>,
) -> AnyView {
    let class_sv = StoredValue::new(class_name);
    render_lazy(
        pdf_view_chunk,
        move |build| build(url, label, class_sv.get_value(), on_error),
        || view! { <p class="muted" role="status">"Loading document\u{2026}"</p> }.into_any(),
    )
}

type BuildFolderHistory =
    fn(Signal<String>, Signal<u64>, BrowserSession, Option<RwSignal<String>>) -> AnyView;

#[leptos::lazy]
fn folder_history_chunk() -> BuildFolderHistory {
    |folder_id, revision, session, notice| match notice {
        Some(notice) => view! {
            <crate::history::FolderHistory folder_id=folder_id revision=revision session=session notice=notice/>
        }
        .into_any(),
        None => view! {
            <crate::history::FolderHistory folder_id=folder_id revision=revision session=session/>
        }
        .into_any(),
    }
}

#[component]
pub fn LoadFolderHistory(
    #[prop(into)] folder_id: Signal<String>,
    #[prop(into)] revision: Signal<u64>,
    session: BrowserSession,
    #[prop(optional)] notice: Option<RwSignal<String>>,
) -> AnyView {
    let session_sv = StoredValue::new(session);
    render_lazy(
        folder_history_chunk,
        move |build| build(folder_id, revision, session_sv.get_value(), notice),
        || view! { <p class="muted" role="status">"Loading history\u{2026}"</p> }.into_any(),
    )
}

type BuildTextEditor = fn(FileEntry, BrowserSession, Callback<()>) -> AnyView;

#[leptos::lazy]
fn text_editor_chunk() -> BuildTextEditor {
    |entry, session, on_close| {
        view! { <crate::files::editor::TextEditor entry=entry session=session on_close=on_close/> }
            .into_any()
    }
}

#[component]
pub fn LoadTextEditor(
    entry: FileEntry,
    session: BrowserSession,
    on_close: Callback<()>,
) -> AnyView {
    let entry_sv = StoredValue::new(entry);
    let session_sv = StoredValue::new(session);
    render_lazy(
        text_editor_chunk,
        move |build| build(entry_sv.get_value(), session_sv.get_value(), on_close),
        || view! { <p class="muted" role="status">"Loading editor\u{2026}"</p> }.into_any(),
    )
}
