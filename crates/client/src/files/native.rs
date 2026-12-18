//! The Files table for a Git-owned folder. Descending keeps the current commit
//! until the user explicitly refreshes or reopens the repository.
use super::*;
use crate::git::model::{GitTree, encode_uri};

#[component]
pub(super) fn NativeFiles(folder_id: String) -> impl IntoView {
    let api = StoredValue::new(format!("/api/v1/files/history/{folder_id}"));
    let path = RwSignal::new(String::new());
    let pin = RwSignal::new(String::new());
    let refresh = RwSignal::new(0u32);
    let sequence = RwSignal::new(0u32);
    let error = RwSignal::new(String::new());
    let listing = RwSignal::new(None::<GitTree>);
    Effect::new(move |_| {
        refresh.track();
        let target = path.get();
        let current = sequence.get_untracked() + 1;
        sequence.set(current);
        listing.set(None);
        error.set(String::new());
        let commit = pin.get_untracked();
        let mut url = format!("{}/tree?path={}", api.get_value(), encode_uri(&target));
        if !commit.is_empty() {
            url.push_str(&format!("&commit={commit}"));
        }
        spawn_local(async move {
            let result = api::get::<GitTree>(&url).await;
            if sequence.try_get_untracked() != Some(current) {
                return;
            }
            match result {
                Ok(tree) => {
                    pin.try_set(tree.sha.clone());
                    listing.try_set(Some(tree));
                }
                Err(e) => {
                    error.try_set(e.message);
                }
            }
        });
    });
    view! {
        <div class="file-toolbar">
            <Icon name="branch"/>
            <strong>{move ||format!("main / {}",path.get())}</strong>
            <span class="muted">"Read-only"</span>
            <span class="file-toolbar-spacer"></span>
            {move ||(!path.get().is_empty()).then(||view!{
                <button class="text-button" on:click=move |_|path.update(|p| *p=p.rsplit_once('/').map(|(parent,_)|parent.to_owned()).unwrap_or_default())>"Up"</button>
            })}
            <button class="text-button" on:click=move |_|{pin.set(String::new());path.set(String::new());refresh.update(|n|*n+=1);}>"Refresh"</button>
            <a class="secondary-button" href=format!("/git?repo={folder_id}")>"Open in Git"</a>
        </div>
        {move || {
            if !error.get().is_empty(){return view!{<p class="error" role="alert">{error.get()}</p>}.into_any();}
            let Some(tree)=listing.get() else {return view!{<p class="muted" role="status">"Loading files…"</p>}.into_any();};
            if tree.entries.is_empty(){return view!{<p class="muted">"No files on main yet."</p>}.into_any();}
            view!{
                <div class="table-scroll"><table class="file-table" aria-label="Files on main">
                    <thead><tr><th>"Name"</th><th class="size-cell">"Size"</th></tr></thead>
                    <tbody>{tree.entries.into_iter().map(|entry|{
                        let size=format_bytes(entry.size);
                        let target=entry.path;
                        let name=entry.name;
                        let item=match entry.kind.as_str(){
                            "tree"=>view!{<button class="text-button" on:click=move |_|path.set(target.clone())><Icon name="folder"/>{name}</button>}.into_any(),
                            "submodule"=>view!{<span>{name}" · Submodule"</span>}.into_any(),
                            _=>{
                                let url=format!("{}/blob?commit={}&path={}&view",api.get_value(),tree.sha,encode_uri(&target));
                                let label=if entry.kind=="link"{format!("{name} · Symbolic link")}else{name};
                                view!{<a href=url target="_blank" rel="noopener noreferrer">{label}</a>}.into_any()
                            }
                        };
                        view!{<tr><td>{item}</td><td class="size-cell">{size}</td></tr>}
                    }).collect_view()}</tbody>
                </table></div>
            }.into_any()
        }}
    }
}
