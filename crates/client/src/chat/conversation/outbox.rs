//! Files on their way into a message: chosen, dropped, pasted or taken from Dar's Files, and
//! uploaded right away so that sending only names them.

use leptos::prelude::*;
use leptos::task::spawn_local;
use send_wrapper::SendWrapper;
use serde::Deserialize;
use serde_json::json;

use super::super::{BASE, CHAT_LIMITS_FILES, search_params};
use crate::api::{self, format_bytes};
use crate::files::picker::{FolderPicker, Selection};
use crate::files::types::FileTile;
use crate::icons::Icon;
use crate::ui::Dialog;

#[derive(Clone, Debug, PartialEq)]
enum Progress {
    Sending(f64),
    Ready(String),
    Failed(String),
}

#[derive(Clone)]
pub(super) struct Item {
    id: u32,
    name: String,
    mime: String,
    size: f64,
    /// An object URL showing a photo; revoked when the file leaves the outbox.
    picture: Option<String>,
    progress: Progress,
    request: Option<SendWrapper<web_sys::XmlHttpRequest>>,
}

impl Item {
    fn forget(&self) {
        if let Some(request) = &self.request {
            let _ = request.abort();
        }
        if let Some(url) = &self.picture {
            let _ = web_sys::Url::revoke_object_url(url);
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Uploaded {
    upload_id: String,
    #[serde(default)]
    file_name: String,
    #[serde(default)]
    mime: String,
    #[serde(default)]
    size: f64,
}

/// Uploads one file and returns what `/send` takes for it. `wish` is "voice", "file" or "".
pub(super) async fn upload(
    csrf: &str,
    blob: &web_sys::Blob,
    name: &str,
    wish: &str,
    on_request: impl FnOnce(web_sys::XmlHttpRequest),
    on_progress: impl Fn(f64) + 'static,
) -> Result<String, String> {
    let url = format!(
        "{BASE}/uploads?{}",
        search_params(&[("name", name), ("type", &blob.type_()), ("as", wish)])
    );
    let answer =
        api::send_file_xhr("POST", &url, Some(csrf), blob, on_request, on_progress).await?;
    serde_json::from_str::<Uploaded>(&answer)
        .map(|u| u.upload_id)
        .map_err(|_| "The upload could not be completed.".to_owned())
}

#[derive(Clone, Copy)]
pub(super) struct Outbox {
    items: RwSignal<Vec<Item>>,
    next: StoredValue<u32>,
    csrf: StoredValue<String>,
    notice: Callback<String>,
}

impl Outbox {
    pub fn new(csrf: String, notice: Callback<String>) -> Self {
        let items: RwSignal<Vec<Item>> = RwSignal::new(Vec::new());
        on_cleanup(move || {
            if let Some(left) = items.try_get_untracked() {
                left.iter().for_each(Item::forget);
            }
        });
        Self {
            items,
            next: StoredValue::new(0),
            csrf: StoredValue::new(csrf),
            notice,
        }
    }

    pub fn is_empty(self) -> bool {
        self.items.with(Vec::is_empty)
    }

    /// Whether every file is uploaded.
    pub fn is_ready(self) -> bool {
        self.items
            .with(|l| l.iter().all(|i| matches!(i.progress, Progress::Ready(_))))
    }

    fn change(self, id: u32, f: impl FnOnce(&mut Item)) {
        self.items.try_update(|l| {
            if let Some(item) = l.iter_mut().find(|i| i.id == id) {
                f(item);
            }
        });
    }

    fn push(self, name: String, mime: String, size: f64, picture: Option<String>) -> Option<u32> {
        if self.items.with_untracked(Vec::len) >= CHAT_LIMITS_FILES {
            self.notice
                .try_run(format!("Send up to {CHAT_LIMITS_FILES} files at a time."));
            return None;
        }
        let id = self.next.get_value() + 1;
        self.next.set_value(id);
        self.items.update(|l| {
            l.push(Item {
                id,
                name,
                mime,
                size,
                picture,
                progress: Progress::Sending(0.0),
                request: None,
            });
        });
        Some(id)
    }

    /// Adds files and starts uploading them. `wish` is "file" to send photos and videos as they are.
    pub fn add(self, files: Vec<web_sys::File>, wish: &'static str) {
        for file in files {
            let (name, mime) = (file.name(), file.type_());
            if file.size() <= 0.0 {
                self.notice.try_run(format!("{name} is empty."));
                continue;
            }
            let picture = (mime.starts_with("image/") && mime != "image/svg+xml")
                .then(|| web_sys::Url::create_object_url_with_blob(&file).ok())
                .flatten();
            let Some(id) = self.push(name.clone(), mime, file.size(), picture) else {
                return;
            };
            let csrf = self.csrf.get_value();
            spawn_local(async move {
                let result = upload(
                    &csrf,
                    &file,
                    &name,
                    wish,
                    |request| self.change(id, |i| i.request = Some(SendWrapper::new(request))),
                    move |p| {
                        self.change(id, |i| {
                            if matches!(i.progress, Progress::Sending(_)) {
                                i.progress = Progress::Sending(p);
                            }
                        });
                    },
                )
                .await;
                self.change(id, |i| {
                    i.request = None;
                    i.progress = result.map_or_else(Progress::Failed, Progress::Ready);
                });
            });
        }
    }

    pub fn add_from_files(self, file: Selection) {
        let Some(id) = self.push(file.name, String::new(), 0.0, None) else {
            return;
        };
        let csrf = self.csrf.get_value();
        spawn_local(async move {
            let result = api::send::<Uploaded>(
                &format!("{BASE}/uploads/fromFiles"),
                "POST",
                Some(json!({ "fileId": file.id })),
                &csrf,
            )
            .await;
            self.change(id, |i| match result {
                Ok(u) => {
                    (i.name, i.mime, i.size) = (u.file_name, u.mime, u.size);
                    i.progress = Progress::Ready(u.upload_id);
                }
                Err(e) => i.progress = Progress::Failed(e.message),
            });
        });
    }

    fn remove(self, id: u32) {
        self.items.update(|l| {
            if let Some(at) = l.iter().position(|i| i.id == id) {
                l.remove(at).forget();
            }
        });
    }

    /// Empties the outbox for a message; give the files back with `put_back` or `done`.
    pub fn take(self) -> Vec<Item> {
        self.items.try_update(std::mem::take).unwrap_or_default()
    }

    pub fn put_back(self, mut taken: Vec<Item>) {
        self.items.try_update(|l| {
            taken.append(l);
            *l = taken;
        });
    }
}

pub(super) fn upload_ids(items: &[Item]) -> Vec<String> {
    items
        .iter()
        .filter_map(|i| match &i.progress {
            Progress::Ready(id) => Some(id.clone()),
            _ => None,
        })
        .collect()
}

pub(super) fn done(items: &[Item]) {
    items.iter().for_each(Item::forget);
}

/// The files waiting above the message field.
#[component]
pub(super) fn OutboxStrip(outbox: Outbox) -> impl IntoView {
    view! {
        <ul class="chat-outbox" aria-label="Files to send">
            <For each=move || outbox.items.get() key=|i| i.id let:item>
                {
                    let id = item.id;
                    let find = move |f: fn(&Item) -> String| {
                        outbox.items.with(|l| l.iter().find(|i| i.id == id).map(f).unwrap_or_default())
                    };
                    let progress = Memo::new(move |_| {
                        outbox.items.with(|l| l.iter().find(|i| i.id == id).map(|i| i.progress.clone()))
                            .unwrap_or(Progress::Sending(0.0))
                    });
                    let name = Memo::new(move |_| find(|i| i.name.clone()));
                    let mime = Memo::new(move |_| find(|i| i.mime.clone()));
                    view! {
                        <li class:is-failed=move || matches!(progress.get(), Progress::Failed(_))>
                            {match item.picture.clone() {
                                Some(url) => view! { <img src=url alt=""/> }.into_any(),
                                None => (move || view! { <FileTile kind="file" name=name.get() media_type=mime.get()/> }).into_any(),
                            }}
                            <span class="chat-file-name">
                                <b title=move || name.get()>{move || name.get()}</b>
                                {move || match progress.get() {
                                    Progress::Sending(p) => view! {
                                        <progress max="1" value=p.to_string() aria-label=format!("Uploading {}", name.get_untracked())></progress>
                                    }.into_any(),
                                    Progress::Ready(_) => view! { <small>{move || find(|i| format_bytes(i.size))}</small> }.into_any(),
                                    Progress::Failed(why) => view! { <small role="alert">{why}</small> }.into_any(),
                                }}
                            </span>
                            <button type="button" class="icon-button" aria-label=move || format!("Remove {}", name.get()) on:click=move |_| outbox.remove(id)>
                                <Icon name="close"/>
                            </button>
                        </li>
                    }
                }
            </For>
        </ul>
    }
}

/// Chooses one file from Dar's Files.
#[component]
pub(super) fn FromFilesDialog(outbox: Outbox, on_close: Callback<()>) -> impl IntoView {
    let chosen: RwSignal<Option<Selection>> = RwSignal::new(None);
    view! {
        <Dialog title="Attach from Files" on_close=on_close>
            <FolderPicker files=true initial_folder_id="" exclude_ids=Vec::new() disabled=false on_change=Callback::new(move |s| chosen.set(s))/>
            <div class="dialog-actions">
                <button type="button" class="text-button" on:click=move |_| { on_close.try_run(()); }>"Cancel"</button>
                <button
                    type="button"
                    class="primary-button"
                    disabled=move || chosen.with(Option::is_none)
                    on:click=move |_| if let Some(file) = chosen.get_untracked() {
                        outbox.add_from_files(file);
                        on_close.try_run(());
                    }
                >"Attach"</button>
            </div>
        </Dialog>
    }
}
