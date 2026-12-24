//! Choosing a folder on a PC for a new project.

use dar_agent_protocol::{Request, Runner};
use leptos::prelude::*;
use leptos::task::spawn_local;
use serde::Deserialize;

use super::store::Pcs;
use crate::icons::Icon;
use crate::ui::Select;

#[derive(Clone, Deserialize)]
struct Folder {
    name: String,
    path: String,
    git: bool,
}

#[derive(Clone, Deserialize)]
struct Listing {
    path: String,
    parent: Option<String>,
    items: Vec<Folder>,
}

/// The PC and the folder that was chosen on it.
#[derive(Clone, Debug, PartialEq)]
pub struct PcFolder {
    pub runner: String,
    pub path: String,
}

impl PcFolder {
    /// The folder's own name, which names the project.
    pub fn name(&self) -> String {
        let name = self.path.trim_end_matches('/').rsplit('/').next();
        name.filter(|n| !n.is_empty()).unwrap_or("PC").to_owned()
    }
}

/// `sourceRef` of a project on a PC: "<PC>:<folder>".
pub fn source(reference: &str) -> Option<(&str, &str)> {
    reference.split_once(':')
}

#[component]
pub fn PcFolderPicker(
    pcs: Pcs,
    #[prop(into)] disabled: Signal<bool>,
    chosen: RwSignal<Option<PcFolder>>,
) -> impl IntoView {
    let online = Memo::new(move |_| {
        pcs.runners.with(|list| {
            let online = list.iter().flatten().filter(|r| r.online);
            online.cloned().collect::<Vec<Runner>>()
        })
    });
    let ids = Memo::new(move |_| {
        online.with(|l| {
            l.iter()
                .map(|r| (r.id.clone(), r.name.clone()))
                .collect::<Vec<_>>()
        })
    });
    let runner =
        RwSignal::new(ids.with_untracked(|l| l.first().map(|r| r.0.clone()).unwrap_or_default()));
    let listing: RwSignal<Option<Listing>> = RwSignal::new(None);
    let error = RwSignal::new(String::new());
    let query = RwSignal::new(String::new());
    let serial = StoredValue::new(0u32);

    let browse = move |path: String| {
        let id = runner.get_untracked();
        if id.is_empty() {
            return;
        }
        serial.update_value(|n| *n += 1);
        let this = serial.get_value();
        error.set(String::new());
        spawn_local(async move {
            let answer = pcs
                .ask_runner::<Listing>(&id, Request::Folders { path })
                .await;
            if serial.try_get_value() != Some(this) {
                return;
            }
            match answer {
                Ok(found) => {
                    // The folder one is in is the choice; the list of allowed ones is none.
                    chosen.set((!found.path.is_empty()).then(|| PcFolder {
                        runner: id,
                        path: found.path.clone(),
                    }));
                    query.set(String::new());
                    listing.set(Some(found));
                }
                Err(e) => error.set(e.message),
            }
        });
    };
    // Open a PC's only folder at once.
    Effect::new(move |_| {
        let id = runner.get();
        chosen.set(None);
        listing.set(None);
        let only = online.with_untracked(|l| {
            let folders = l
                .iter()
                .find(|r| r.id == id)
                .map(|r| r.info.folders.clone());
            folders.filter(|f| f.len() == 1).map(|f| f[0].clone())
        });
        browse(only.unwrap_or_default());
    });
    Effect::new(move |_| {
        ids.with(|l| {
            if !l.iter().any(|r| r.0 == runner.get_untracked()) {
                runner.set(l.first().map(|r| r.0.clone()).unwrap_or_default());
            }
        })
    });

    view! {
        {move || (ids.with(Vec::len) > 1).then(|| view! {
            <label>"PC"<Select options=ids.get() value=runner aria_label="PC"/></label>
        })}
        {move || if ids.with(Vec::is_empty) {
            view! { <p class="muted small">"None of your PCs is online."</p> }.into_any()
        } else {
            view! {
                <section class="dar-file-picker" aria-label="Folder on the PC">
                    <div class="dar-picker-head">
                        <button type="button" class="icon-button" aria-label="Up one folder" title="Up one folder"
                            disabled=move || disabled.get() || listing.with(|l| l.as_ref().is_none_or(|l| l.path.is_empty()))
                            on:click=move |_| browse(listing.with_untracked(|l| l.as_ref().and_then(|l| l.parent.clone())).unwrap_or_default())><Icon name="back"/></button>
                        <code class="pc-path">{move || listing.with(|l| match l {
                            Some(l) if l.path.is_empty() => "Folders on this PC".to_owned(),
                            Some(l) => l.path.clone(),
                            None => "\u{2026}".into(),
                        })}</code>
                    </div>
                    <div class="dar-picker-search">
                        <input type="search" aria-label="Find a folder" placeholder="Find a folder\u{2026}" prop:value=query on:input=move |e| query.set(event_target_value(&e))/>
                    </div>
                    {move || {
                        let e = error.get();
                        if !e.is_empty() {
                            return view! {
                                <div class="dar-picker-state" role="alert"><p class="error">{e}</p>
                                    <button type="button" class="secondary-button" on:click=move |_| browse(String::new())>"Try again"</button></div>
                            }.into_any();
                        }
                        let Some(found) = listing.get() else {
                            return view! { <p class="dar-picker-state muted" role="status">"Loading folders\u{2026}"</p> }.into_any();
                        };
                        let needle = query.get().to_lowercase();
                        let items: Vec<Folder> = found.items.into_iter().filter(|f| f.name.to_lowercase().contains(&needle)).collect();
                        if items.is_empty() {
                            return view! { <p class="dar-picker-state muted">"No folders here."</p> }.into_any();
                        }
                        view! {
                            <ul class="dar-picker-list" aria-label="Folders">
                                {items.into_iter().map(|f| view! {
                                    <li>
                                        <button type="button" class="dar-picker-row" disabled=disabled on:click=move |_| browse(f.path.clone())>
                                            <Icon name=if f.git { "repo" } else { "folder" }/>
                                            <span>{f.name}</span>
                                            {f.git.then(|| view! { <small class="muted">"Git"</small> })}
                                        </button>
                                    </li>
                                }).collect_view()}
                            </ul>
                        }.into_any()
                    }}
                    <p class="dar-picker-selection" role="status">{move || match chosen.get() {
                        Some(folder) => format!("Selected: {}", folder.name()),
                        None => "Open the folder the agent should work in.".into(),
                    }}</p>
                </section>
            }.into_any()
        }}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_names_its_project() {
        let folder = |path: &str| PcFolder {
            runner: "r".into(),
            path: path.into(),
        };
        assert_eq!(folder("/home/me/code/dar").name(), "dar");
        assert_eq!(folder("/").name(), "PC");
        assert_eq!(source("id:/a:b"), Some(("id", "/a:b")));
    }
}
