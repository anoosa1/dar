//! What changed in a thread's folder, and Git: commit, push, branches, pull requests, discard.

use std::collections::BTreeSet;

use dar_agent_protocol::{Change, ChangeScope, FileEdit, GitAction};
use leptos::prelude::*;
use leptos::task::spawn_local;
use serde::Deserialize;
use serde_json::{Value, json};

use super::store::Pcs;
use crate::agent::surfaces::{ContextChip, SplitDiffView};
use crate::git::diff::{Diff, DiffStat};
use crate::icons::Icon;
use crate::ui::{ActionMenu, MenuAction};

/// More files than this start closed.
const MANY: usize = 12;

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GitStatus {
    pub git: bool,
    pub branch: Option<String>,
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
    /// Changed files.
    pub files: u32,
    pub branches: Vec<String>,
    pub remote: bool,
    pub github: bool,
}

#[derive(Deserialize)]
struct Changes {
    files: Vec<FileEdit>,
    truncated: bool,
}

/// The state of the open thread's folder. It is read again after every turn and Git command.
#[derive(Clone, Copy)]
pub struct WorkTree {
    pub status: RwSignal<Option<GitStatus>>,
    epoch: RwSignal<u32>,
}

impl WorkTree {
    pub fn new(pcs: Pcs, online: Signal<bool>) -> Self {
        let tree = Self {
            status: RwSignal::new(None),
            epoch: RwSignal::new(0),
        };
        let active = Memo::new(move |_| pcs.state.with(|s| s.status.active()));
        Effect::new(move |before: Option<Option<String>>| {
            let thread = pcs.thread.get();
            if before.is_some_and(|b| b != thread) {
                tree.status.set(None);
            }
            tree.epoch.track();
            if active.get() || pcs.loading.get() || thread.is_none() {
                return thread;
            }
            if online.get() && pcs.confirmed.get() {
                let asked = thread.clone();
                spawn_local(async move {
                    let found = pcs.ask_thread("gitStatus", json!({})).await;
                    if pcs.thread.try_get_untracked() == Some(asked) {
                        tree.status.try_set(found.ok());
                    }
                });
            }
            thread
        });
        tree
    }

    pub fn changed(self) {
        self.epoch.update(|n| *n += 1);
    }
}

#[derive(Clone, PartialEq)]
enum Form {
    Commit,
    Branch,
    PullRequest,
    Discard(Vec<String>),
}

#[component]
pub fn PcReview(
    pcs: Pcs,
    tree: WorkTree,
    scope: RwSignal<ChangeScope>,
    #[prop(into)] visible: Signal<bool>,
    #[prop(into)] default_view: Signal<&'static str>,
    on_comment: Callback<ContextChip>,
) -> impl IntoView {
    let files: RwSignal<Option<Vec<FileEdit>>> = RwSignal::new(None);
    let truncated = RwSignal::new(false);
    let error = RwSignal::new(String::new());
    let loading = RwSignal::new(false);
    let picked: RwSignal<BTreeSet<String>> = RwSignal::new(BTreeSet::new());
    let form: RwSignal<Option<Form>> = RwSignal::new(None);
    let split = RwSignal::new(default_view.get_untracked() == "split");
    let wrap = RwSignal::new(false);
    // All files open or closed at once; each file can differ after that.
    let all_open: RwSignal<(u32, bool)> = RwSignal::new((0, true));
    let active = Memo::new(move |_| pcs.state.with(|s| s.status.active()));
    let serial = StoredValue::new(0u32);

    let load = move || {
        let Some(thread) = pcs.thread.get_untracked() else {
            return;
        };
        serial.update_value(|n| *n += 1);
        let this = serial.get_value();
        loading.set(true);
        spawn_local(async move {
            let params = json!({ "scope": scope.get_untracked() });
            let answer = pcs.ask_thread::<Changes>("changes", params).await;
            if serial.try_get_value() != Some(this) || pcs.thread.get_untracked() != Some(thread) {
                return;
            }
            loading.set(false);
            match answer {
                Ok(found) => {
                    error.set(String::new());
                    let paths: BTreeSet<String> =
                        found.files.iter().map(|f| f.path.clone()).collect();
                    picked.update(|p| p.retain(|path| paths.contains(path)));
                    if found.files.len() > MANY && files.with_untracked(Option::is_none) {
                        all_open.update(|a| *a = (a.0 + 1, false));
                    }
                    truncated.set(found.truncated);
                    files.set(Some(found.files));
                }
                Err(e) if e.code == "cancelled" => {}
                Err(e) => error.set(e.message),
            }
        });
    };
    Effect::new(move |_| {
        pcs.thread.track();
        scope.track();
        files.set(None);
        picked.set(BTreeSet::new());
        form.set(None);
        error.set(String::new());
    });
    Effect::new(move |_| {
        let ready = visible.get() && pcs.confirmed.get() && !pcs.loading.get();
        (
            pcs.thread.track(),
            scope.track(),
            tree.epoch.track(),
            active.track(),
        );
        if ready {
            load();
        }
    });
    let uncommitted = Memo::new(move |_| scope.with(|s| *s == ChangeScope::Uncommitted));
    let total = Memo::new(move |_| {
        files.with(|f| {
            f.iter().flatten().fold((0usize, 0u32, 0u32), |t, f| {
                (t.0 + 1, t.1 + f.added, t.2 + f.removed)
            })
        })
    });
    let scope_name = move || match scope.get() {
        ChangeScope::Uncommitted => "Uncommitted",
        ChangeScope::Branch => "Whole branch",
        ChangeScope::Turn { .. } => "One turn",
    };
    let git = Memo::new(move |_| tree.status.get().filter(|g| g.git));
    // The bar stays while the status changes, with what it says and what is typed in it.
    let has_git = Memo::new(move |_| git.with(Option::is_some));

    view! {
        <div class="agent-review-toolbar">
            <span class="agent-review-scope">
                <ActionMenu label=Signal::derive(move || format!("Changes to show: {}", scope_name())) align_start=true actions=Callback::new(move |()| {
                    let mut list = vec![
                        MenuAction::new("Uncommitted", "diff").hint("Everything not in a commit yet")
                            .current(uncommitted.get()).run(move || scope.set(ChangeScope::Uncommitted)),
                        MenuAction::new("Whole branch", "branch").hint("Everything since the branch began")
                            .current(scope.get() == ChangeScope::Branch).run(move || scope.set(ChangeScope::Branch)),
                    ];
                    if matches!(scope.get(), ChangeScope::Turn { .. }) {
                        list.push(MenuAction::new("One turn", "clock").hint("What this turn changed").current(true));
                    }
                    list
                })>
                    <strong>{scope_name}</strong><Icon name="chevron"/>
                </ActionMenu>
                {move || files.with(Option::is_some).then(|| {
                    let (count, added, removed) = total.get();
                    view! { <span>{format!("{count} {}", if count == 1 { "file" } else { "files" })}</span><DiffStat added=added as usize removed=removed as usize/> }
                })}
            </span>
            <div class="agent-diff-mode-toggle" role="radiogroup" aria-label="Diff view">
                <button type="button" role="radio" aria-checked=move || (!split.get()).to_string() on:click=move |_| split.set(false)>"Unified"</button>
                <button type="button" role="radio" aria-checked=move || split.get().to_string() on:click=move |_| split.set(true)>"Split"</button>
            </div>
            <button type="button" class="icon-button" aria-label="Wrap lines" title="Wrap lines" aria-pressed=move || wrap.get().to_string() on:click=move |_| wrap.update(|w| *w = !*w)><Icon name="menu"/></button>
            <button type="button" class="icon-button" aria-label=move || if all_open.get().1 { "Close all files" } else { "Open all files" } title=move || if all_open.get().1 { "Close all" } else { "Open all" }
                on:click=move |_| all_open.update(|a| *a = (a.0 + 1, !a.1))><Icon name="list"/></button>
            <button type="button" class="icon-button" aria-label="Refresh" title="Refresh" disabled=loading on:click=move |_| { load(); tree.changed(); }><Icon name="refresh"/></button>
        </div>
        {move || has_git.get().then(|| view! {
            <GitBar pcs=pcs tree=tree git=git form=form picked=picked active=active/>
        })}
        {move || { let e = error.get(); (!e.is_empty()).then(|| view! { <p role="alert" class="error pc-review-note">{e}</p> }) }}
        {move || match files.with(|f| f.as_ref().map(Vec::len)) {
            None if !pcs.confirmed.get() => view! {
                <div class="agent-review-empty">
                    <Icon name="lock"/>
                    <p>"Your password is needed once to look into this PC."</p>
                    <button type="button" class="secondary-button" on:click=move |_| load()>"Show changes"</button>
                </div>
            }.into_any(),
            None if loading.get() => view! { <p class="muted pc-review-note" role="status">"Loading changes\u{2026}"</p> }.into_any(),
            None => ().into_any(),
            Some(0) => view! {
                <div class="agent-review-empty">
                    <Icon name="check"/>
                    <h3>"No changes"</h3>
                    <p>{move || match scope.get() {
                        ChangeScope::Uncommitted => "Everything here is committed.",
                        ChangeScope::Branch => "This branch is the same as the one it started from.",
                        ChangeScope::Turn { .. } => "This turn changed no files.",
                    }}</p>
                </div>
            }.into_any(),
            Some(_) => ().into_any(),
        }}
        <For each=move || files.get().unwrap_or_default() key=|f| (f.path.clone(), f.diff.clone()) let:file>
            <File file=file split=split wrap=wrap all_open=all_open picked=picked
                can_pick=uncommitted form=form on_comment=on_comment/>
        </For>
        {move || truncated.get().then(|| view! { <p class="muted pc-review-note">"There are more changes than are shown here."</p> })}
    }
}

#[component]
fn File(
    file: FileEdit,
    split: RwSignal<bool>,
    wrap: RwSignal<bool>,
    all_open: RwSignal<(u32, bool)>,
    picked: RwSignal<BTreeSet<String>>,
    can_pick: Memo<bool>,
    form: RwSignal<Option<Form>>,
    on_comment: Callback<ContextChip>,
) -> impl IntoView {
    let open = RwSignal::new(all_open.get_untracked().1);
    Effect::new(move |before: Option<(u32, bool)>| {
        let all = all_open.get();
        if before.is_some_and(|b| b != all) {
            open.set(all.1);
        }
        all
    });
    let path = StoredValue::new(file.path.clone());
    let diff = StoredValue::new(file.diff);
    let (kind, words) = match file.change {
        Change::Added => ("added", "New"),
        Change::Deleted => ("deleted", "Deleted"),
        Change::Modified => ("modified", "Modified"),
    };
    view! {
        <section class="agent-review-file" aria-label=file.path.clone()>
            <header>
                {move || can_pick.get().then(|| view! {
                    <input type="checkbox" class="pc-pick" aria-label=format!("Select {}", path.get_value())
                        prop:checked=move || picked.with(|p| path.with_value(|path| p.contains(path)))
                        on:change=move |e| {
                            let on = event_target_checked(&e);
                            picked.update(|p| if on { p.insert(path.get_value()); } else { path.with_value(|path| p.remove(path)); });
                        }/>
                })}
                <button type="button" class="agent-review-file-toggle" aria-expanded=move || open.get().to_string() on:click=move |_| open.update(|o| *o = !*o)>
                    <Icon name="chevron"/>
                    <span class="agent-review-path" title=file.path.clone()>{file.path.clone()}</span>
                </button>
                <span class=format!("agent-change-kind is-{kind}")>{words}</span>
                <DiffStat added=file.added as usize removed=file.removed as usize/>
                {move || can_pick.get().then(|| view! {
                    <button type="button" class="icon-button" aria-label=format!("Discard changes to {}", path.get_value()) title="Discard changes"
                        on:click=move |_| form.set(Some(Form::Discard(vec![path.get_value()])))><Icon name="undo"/></button>
                })}
            </header>
            {move || open.get().then(|| if diff.with_value(String::is_empty) {
                view! { <p class="muted pc-review-note">"There is no text to show."</p> }.into_any()
            } else if split.get() {
                view! { <SplitDiffView path=path.get_value() patch=diff.get_value() wrap=wrap on_comment=on_comment/> }.into_any()
            } else {
                view! { <Diff source=diff.get_value() wrap=wrap/> }.into_any()
            })}
        </section>
    }
}

#[component]
fn GitBar(
    pcs: Pcs,
    tree: WorkTree,
    git: Memo<Option<GitStatus>>,
    form: RwSignal<Option<Form>>,
    picked: RwSignal<BTreeSet<String>>,
    active: Memo<bool>,
) -> impl IntoView {
    let busy = RwSignal::new(false);
    let error = RwSignal::new(String::new());
    let notice = RwSignal::new(String::new());
    let link = RwSignal::new(String::new());
    let title = RwSignal::new(String::new());
    let body = RwSignal::new(String::new());
    let draft = RwSignal::new(false);
    let push_too = RwSignal::new(false);
    let with = move |pick: fn(&GitStatus) -> u32| git.with(|g| g.as_ref().map_or(0, pick));
    let remote = move || git.with(|g| g.as_ref().is_some_and(|g| g.remote));

    // Runs the actions one after the other and says `done` at the end.
    let run = move |actions: Vec<GitAction>, done: &'static str| {
        if busy.get_untracked() {
            return;
        }
        busy.set(true);
        error.set(String::new());
        notice.set(String::new());
        link.set(String::new());
        spawn_local(async move {
            let mut failed = None;
            for action in actions {
                let params = json!({ "action": action });
                match pcs.ask_thread::<Value>("gitAction", params).await {
                    Ok(answer) => {
                        if let Some(url) = answer["url"].as_str() {
                            link.try_set(url.to_owned());
                        }
                    }
                    Err(e) => {
                        failed = Some(e);
                        break;
                    }
                }
            }
            busy.try_set(false);
            match failed {
                None => {
                    notice.try_set(done.into());
                    title.try_set(String::new());
                    body.try_set(String::new());
                    form.try_set(None);
                }
                Some(e) if e.code == "cancelled" => {}
                Some(e) => {
                    error.try_set(e.message);
                }
            }
            tree.changed();
        });
    };
    let open = move |next: Form| {
        error.set(String::new());
        notice.set(String::new());
        form.set(Some(next));
    };
    let submit = move |event: web_sys::SubmitEvent| {
        event.prevent_default();
        let words = title.get_untracked().trim().to_owned();
        match form.get_untracked() {
            Some(Form::Commit) => {
                let paths = picked.get_untracked().into_iter().collect();
                let mut actions = vec![GitAction::Commit {
                    message: words,
                    paths,
                }];
                if push_too.get_untracked() {
                    actions.push(GitAction::Push);
                }
                run(
                    actions,
                    if push_too.get_untracked() {
                        "Committed and pushed."
                    } else {
                        "Committed."
                    },
                );
            }
            Some(Form::Branch) => run(vec![GitAction::Branch { name: words }], "Branch created."),
            Some(Form::PullRequest) => run(
                vec![GitAction::PullRequest {
                    title: words,
                    body: body.get_untracked(),
                    draft: draft.get_untracked(),
                }],
                "Pull request created.",
            ),
            Some(Form::Discard(paths)) => {
                run(vec![GitAction::Discard { paths }], "Changes discarded.")
            }
            None => {}
        }
    };
    let count = move |n: usize| format!("{n} {}", if n == 1 { "file" } else { "files" });

    view! {
        <div class="pc-git">
            <ActionMenu label="Branch" align_start=true actions=Callback::new(move |()| {
                let git = git.get().unwrap_or_default();
                let mut list = vec![MenuAction::new("New branch\u{2026}", "plus").run(move || open(Form::Branch))];
                for (i, name) in git.branches.into_iter().enumerate() {
                    let current = git.branch.as_ref() == Some(&name);
                    let next = name.clone();
                    let mut action = MenuAction::new(name, "branch").current(current).disabled(active.get())
                        .run(move || run(vec![GitAction::Switch { name: next.clone() }], "Switched branch."));
                    if i == 0 { action = action.section("Switch to"); }
                    list.push(action);
                }
                list
            })>
                <Icon name="branch"/>
                <span class="agent-git-branch">{move || git.with(|g| g.as_ref().and_then(|g| g.branch.clone())).unwrap_or_else(|| "No branch".into())}</span>
                <Icon name="chevron"/>
            </ActionMenu>
            {move || (with(|g| g.behind) > 0).then(|| view! { <small class="muted">{format!("{} behind", with(|g| g.behind))}</small> })}
            <span class="pc-space"/>
            <button type="button" class="secondary-button" disabled=move || busy.get() || with(|g| g.files) == 0 on:click=move |_| open(Form::Commit)>"Commit"</button>
            {move || remote().then(|| {
                let ahead = with(|g| g.ahead);
                let unpushed = ahead > 0 || git.with(|g| g.as_ref().is_some_and(|g| g.upstream.is_none()));
                view! {
                    <button type="button" class="secondary-button" disabled=move || busy.get() || !unpushed on:click=move |_| run(vec![GitAction::Push], "Pushed.")>
                        {if ahead > 0 { format!("Push {ahead}") } else { "Push".to_owned() }}
                    </button>
                }
            })}
            {move || git.with(|g| g.as_ref().is_some_and(|g| g.github)).then(|| view! {
                <button type="button" class="secondary-button" disabled=busy on:click=move |_| open(Form::PullRequest)>"Pull request"</button>
            })}
        </div>
        {move || form.get().map(|kind| {
            let label = match &kind {
                Form::Commit => "Commit",
                Form::Branch => "New branch",
                Form::PullRequest => "New pull request",
                Form::Discard(_) => "Discard changes",
            };
            let fields = match &kind {
                Form::Commit => view! {
                    <label>"What changed"<textarea autofocus rows="3" maxlength="5000" prop:value=title on:input=move |e| title.set(event_target_value(&e))/></label>
                    {move || remote().then(|| view! {
                        <label class="pc-check"><input type="checkbox" prop:checked=push_too on:change=move |e| push_too.set(event_target_checked(&e))/>"Push it too"</label>
                    })}
                    <p class="muted small">{move || match picked.with(BTreeSet::len) {
                        0 => format!("Commits all {}.", count(with(|g| g.files) as usize)),
                        n => format!("Commits the {} you selected.", count(n)),
                    }}</p>
                }.into_any(),
                Form::Branch => view! {
                    <label>"Name"<input autofocus maxlength="250" spellcheck="false" placeholder="feature/name" prop:value=title on:input=move |e| title.set(event_target_value(&e))/></label>
                }.into_any(),
                Form::PullRequest => view! {
                    <label>"Title"<input autofocus maxlength="250" prop:value=title on:input=move |e| title.set(event_target_value(&e))/></label>
                    <label>"Description"<textarea rows="4" prop:value=body on:input=move |e| body.set(event_target_value(&e))/></label>
                    <label class="pc-check"><input type="checkbox" prop:checked=draft on:change=move |e| draft.set(event_target_checked(&e))/>"Draft"</label>
                    <p class="muted small">"Changes that are not committed go into a commit with this title. The branch is pushed to GitHub."</p>
                }.into_any(),
                Form::Discard(paths) => view! {
                    <p>{format!("Discard the changes to {}? They cannot be brought back.", match paths.as_slice() { [one] => one.clone(), many => count(many.len()) })}</p>
                }.into_any(),
            };
            let danger = matches!(kind, Form::Discard(_));
            view! {
                <form class="agent-git-form pc-git-form" aria-label=label on:submit=submit>
                    {fields}
                    <div class="dialog-actions">
                        <button type="button" class="secondary-button" disabled=busy on:click=move |_| form.set(None)>"Cancel"</button>
                        <button class=if danger { "danger-button" } else { "primary-button" } disabled=move || busy.get() || (!danger && title.with(|t| t.trim().is_empty()))>
                            {move || if busy.get() { "Working\u{2026}" } else if danger { "Discard" } else { label }}
                        </button>
                    </div>
                </form>
            }
        })}
        {move || { let e = error.get(); (!e.is_empty()).then(|| view! { <p role="alert" class="error pc-review-note">{e}</p> }) }}
        {move || { let n = notice.get(); (!n.is_empty()).then(|| view! {
            <p role="status" class="muted pc-review-note">
                {n}" "
                {move || { let url = link.get(); (!url.is_empty()).then(|| view! { <a href=url target="_blank" rel="noreferrer">"Open it"</a> }) }}
            </p>
        }) }}
    }
}
