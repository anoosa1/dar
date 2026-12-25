//! Choosing a repository in Dar for a new project, and the PC that works on it.

use dar_agent_protocol::Runner;
use leptos::prelude::*;
use leptos::task::spawn_local;
use serde::Deserialize;

use super::store::Pcs;
use crate::icons::Icon;
use crate::ui::Select;

#[derive(Clone, Debug, PartialEq, Deserialize)]
struct Repository {
    id: String,
    name: String,
    #[serde(default)]
    path: String,
}

/// What a project of a repository needs; the folder is empty when the PC chooses it.
#[derive(Clone, Debug, PartialEq)]
pub struct PcRepository {
    pub id: String,
    pub name: String,
    pub runner: String,
    pub folder: String,
}

#[component]
pub fn RepositoryPicker(
    pcs: Pcs,
    #[prop(into)] disabled: Signal<bool>,
    chosen: RwSignal<Option<PcRepository>>,
) -> impl IntoView {
    let online = Memo::new(move |_| {
        pcs.runners.with(|list| {
            let online = list.iter().flatten().filter(|r| r.online);
            online.cloned().collect::<Vec<Runner>>()
        })
    });
    // PCs with an older runner cannot do it.
    let able = Memo::new(move |_| {
        online.with(|l| {
            l.iter()
                .filter(|r| r.info.repositories)
                .map(|r| (r.id.clone(), r.name.clone()))
                .collect::<Vec<_>>()
        })
    });
    let first = move |l: &Vec<(String, String)>| l.first().map(|r| r.0.clone()).unwrap_or_default();
    let runner = RwSignal::new(able.with_untracked(first));
    let folder = RwSignal::new(String::new());
    let query = RwSignal::new(String::new());
    let selected: RwSignal<Option<Repository>> = RwSignal::new(None);
    let found: RwSignal<Option<Result<Vec<Repository>, String>>> = RwSignal::new(None);

    let load = move || {
        found.set(None);
        spawn_local(async move {
            let list = pcs.repositories::<Vec<Repository>>().await;
            found.try_set(Some(list.map_err(|e| e.message)));
        });
    };
    load();
    Effect::new(move |_| {
        able.with(|l| {
            if !l.iter().any(|r| r.0 == runner.get_untracked()) {
                runner.set(first(l));
            }
        })
    });
    Effect::new(move |_| {
        let (runner, folder) = (runner.get(), folder.get());
        chosen.set(
            selected
                .get()
                .filter(|_| !runner.is_empty())
                .map(|r| PcRepository {
                    id: r.id,
                    name: r.name,
                    runner,
                    folder: folder.trim().to_owned(),
                }),
        );
    });

    view! {
        <section class="dar-file-picker" aria-label="Repositories in Dar">
            <div class="dar-picker-search">
                <Icon name="search"/>
                <input type="search" aria-label="Find a repository" placeholder="Find a repository\u{2026}" prop:value=query
                    on:input=move |e| query.set(event_target_value(&e))
                    on:keydown=move |e| if e.key() == "Enter" { e.prevent_default(); }/>
            </div>
            {move || match found.get() {
                None => view! { <p class="dar-picker-state muted" role="status">"Loading repositories\u{2026}"</p> }.into_any(),
                Some(Err(e)) => view! {
                    <div class="dar-picker-state" role="alert"><p class="error">{e}</p>
                        <button type="button" class="secondary-button" on:click=move |_| load()>"Try again"</button></div>
                }.into_any(),
                Some(Ok(all)) if all.is_empty() => view! {
                    <p class="dar-picker-state muted">"You have no repositories in Dar yet. Make one in "<a href="/git">"Git"</a>"."</p>
                }.into_any(),
                Some(Ok(all)) => {
                    let needle = query.get().trim().to_lowercase();
                    let items: Vec<Repository> = all.into_iter().filter(|r| r.name.to_lowercase().contains(&needle)).collect();
                    if items.is_empty() {
                        return view! { <p class="dar-picker-state muted">"No repository with this name."</p> }.into_any();
                    }
                    view! {
                        <ul class="dar-picker-list" aria-label="Repositories">
                            {items.into_iter().map(|r| {
                                let id = r.id.clone();
                                let pressed = Memo::new(move |_| selected.with(|s| s.as_ref().is_some_and(|s| s.id == id)));
                                let place = (r.path != r.name).then(|| r.path.clone());
                                let name = r.name.clone();
                                view! {
                                    <li class:is-selected=pressed>
                                        <button type="button" class="dar-picker-row" disabled=disabled aria-pressed=move || pressed.get().to_string()
                                            on:click=move |_| selected.set(Some(r.clone()))>
                                            <Icon name="repo"/>
                                            <span>{name}</span>
                                            {place.map(|p| view! { <small class="muted">{p}</small> })}
                                            {move || pressed.get().then(|| view! { <Icon name="check"/> })}
                                        </button>
                                    </li>
                                }
                            }).collect_view()}
                        </ul>
                    }.into_any()
                }
            }}
        </section>
        {move || if online.with(Vec::is_empty) {
            view! { <p class="muted small">"None of your PCs is online."</p> }.into_any()
        } else if able.with(Vec::is_empty) {
            view! { <p class="muted small">"Update dar-runner on your PC to work on repositories in Dar."</p> }.into_any()
        } else {
            view! {
                {(able.with(Vec::len) > 1).then(|| view! {
                    <label>"PC"<Select options=able.get() value=runner aria_label="PC"/></label>
                })}
                <label>
                    "Folder on the PC (optional)"
                    <input type="text" autocapitalize="none" autocomplete="off" spellcheck="false" maxlength="2000" disabled=disabled
                        placeholder=move || format!("~/dar-repos/{}", selected.with(|s| s.as_ref().map_or_else(|| "name".to_owned(), |s| s.name.replace(' ', "-"))))
                        prop:value=folder on:input=move |e| folder.set(event_target_value(&e))/>
                </label>
                <p class="muted small">"The PC clones the repository there. Agents commit in the clone and push to Dar."</p>
            }.into_any()
        }}
    }
}
