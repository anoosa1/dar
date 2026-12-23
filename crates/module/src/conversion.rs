//! Inspect one Folder History repository in a single transaction. Inspection
//! must not create a usage row, resolve app folders by creating them, or pin Git IDs.
use crate::files::{Role, Unlock};
use crate::history::{self, HistoryFiles};
use crate::tables::*;
use crate::{Res, fail, now, row};
use serde_json::{Value, json};
use spacetimedb::{ReducerContext, Table};
use std::collections::{BTreeMap, BTreeSet, HashMap};

fn owner<'a>(ctx: &ReducerContext, root: &'a FileEntry) -> Res<HistoryFiles<'a>> {
    let files = HistoryFiles {
        user_id: &root.owner_id,
        unlock: Unlock::Nobody,
    };
    if root.kind != "folder"
        || files.role(ctx, root) != Some(Role::Owner)
        || !ctx
            .db
            .accounts()
            .id()
            .find(root.owner_id.clone())
            .is_some_and(|a| a.enabled)
    {
        return fail("forbidden");
    }
    Ok(files)
}

/// Include trash retaining a parent reference, even though it is outside the live list index.
fn descendants(ctx: &ReducerContext, root: &FileEntry) -> Res<BTreeMap<String, FileEntry>> {
    let mut by_parent: HashMap<String, Vec<FileEntry>> = HashMap::new();
    for f in ctx
        .db
        .file_entries()
        .owner_id()
        .filter(root.owner_id.as_str())
    {
        by_parent.entry(f.parent_id.clone()).or_default().push(f);
    }
    let mut queue = vec![root.id.clone()];
    let mut entries = BTreeMap::new();
    while let Some(id) = queue.pop() {
        for child in by_parent.remove(&id).unwrap_or_default() {
            if child.id == root.id {
                return fail("conflict");
            }
            if child.kind == "folder" {
                queue.push(child.id.clone());
            }
            entries.insert(child.id.clone(), child);
        }
    }
    Ok(entries)
}

fn tracker(ctx: &ReducerContext, id: &str) -> Value {
    let mut issues: Vec<_> = ctx.db.git_issues().repo_id().filter(id).collect();
    let mut labels: Vec<_> = ctx.db.git_labels().repo_id().filter(id).collect();
    let mut comments: Vec<_> = ctx.db.git_comments().repo_id().filter(id).collect();
    issues.sort_by_key(|i| i.number);
    labels.sort_by(|a, b| a.id.cmp(&b.id));
    comments.sort_by(|a, b| a.id.cmp(&b.id));
    json!({"issues":issues,"labels":labels,"comments":comments})
}

pub(crate) fn inspect(ctx: &ReducerContext, root: &FileEntry, repo: &FileRepo) -> Res<Value> {
    let files = owner(ctx, root)?;
    let id = root.id.as_str();
    if root.owner_id != repo.owner_id || ctx.db.native_repos().id().find(root.id.clone()).is_some()
    {
        return fail("conflict");
    }
    let mut blockers = BTreeSet::new();
    let entries = descendants(ctx, root)?;
    let inside = |key: &str| key == id || entries.contains_key(key);
    let mut nested = Vec::new();
    let mut dependencies = BTreeSet::new();
    let mut grants = BTreeMap::new();
    let mut grantees = BTreeSet::new();
    let mut links = Vec::new();
    let mut ancestors = BTreeSet::new();
    let mut parent = root.parent_id.clone();
    while !parent.is_empty() {
        if !ancestors.insert(parent.clone()) {
            return fail("conflict");
        }
        if ctx.db.file_repos().id().find(parent.clone()).is_some() {
            nested.push(parent.clone());
        }
        parent = ctx
            .db
            .file_entries()
            .id()
            .find(parent)
            .ok_or("conflict")?
            .parent_id;
    }
    for key in ancestors.iter().chain([&root.id]).chain(entries.keys()) {
        if entries.contains_key(key) && ctx.db.file_repos().id().find(key.clone()).is_some() {
            nested.push(key.clone());
        }
        for grant in ctx.db.grants().file_id().filter(key.as_str()) {
            if grant.user_id == root.owner_id
                || !matches!(grant.role.as_str(), "read" | "write")
                || ctx.db.accounts().id().find(grant.user_id.clone()).is_none()
                || !grantees.insert((key, grant.user_id.clone()))
            {
                blockers.insert("invalidGrant");
            }
            if entries.contains_key(key) {
                blockers.insert("childGrant");
            }
            grants.insert(grant.id.clone(), grant);
        }
        for link in ctx.db.public_shares().file_id().filter(key.as_str()) {
            if link.expires_at > now(ctx) {
                links.push(json!({"fileId":key,"expiresAt":link.expires_at}));
                blockers.insert("publicLink");
            }
        }
        if !inside(key) {
            continue;
        }
        let k = key.as_str();
        if ctx.db.photo_assets().file_id().find(key.clone()).is_some()
            || ctx
                .db
                .photo_link_items()
                .file_id()
                .filter(k)
                .next()
                .is_some()
            || ctx
                .db
                .photo_album_items()
                .file_id()
                .filter(k)
                .next()
                .is_some()
            || ctx.db.immich_remote().file_id().filter(k).next().is_some()
        {
            dependencies.insert("Photos");
        }
        if let Some(item) = ctx.db.media_items().file_id().find(key.clone()) {
            dependencies.insert(
                if crate::media::place::section_app(&item.section) == "audio" {
                    "Audio"
                } else {
                    "Videos"
                },
            );
        }
        if ctx.db.book_states().file_id().filter(k).next().is_some() {
            dependencies.insert("Books");
        }
        if ctx
            .db
            .mail_accounts()
            .folder_id()
            .filter(k)
            .next()
            .is_some()
            || ctx
                .db
                .mail_mailboxes()
                .folder_id()
                .filter(k)
                .next()
                .is_some()
            || ctx.db.mail_messages().file_id().filter(k).next().is_some()
        {
            dependencies.insert("Mail");
        }
        if ctx
            .db
            .torrent_committed_files()
            .file_entry_id()
            .filter(k)
            .next()
            .is_some()
        {
            dependencies.insert("Torrents");
        }
    }
    if !nested.is_empty() {
        blockers.insert("nestedRepository");
    }
    let path = crate::git::path_of(ctx, root);
    let prefix = format!("{}/", path.to_lowercase());
    let media = crate::media::place::SECTIONS.iter().map(|s| {
        (
            if s.app == "audio" { "Audio" } else { "Videos" },
            crate::folders::media_folder_parts(ctx, &root.owner_id, s.preference, s.folder),
        )
    });
    for (app, parts) in [
        (
            "Notes",
            crate::folders::notes_folder_parts(ctx, &root.owner_id),
        ),
        (
            "Books",
            crate::folders::books_folder_parts(ctx, &root.owner_id),
        ),
        ("Photos", crate::folders::photo_folder(ctx, &root.owner_id)),
        ("Mail", vec!["docs".into(), "mail".into()]),
    ]
    .into_iter()
    .chain(media)
    {
        let app_path = format!("{}/", parts.join("/").to_lowercase());
        if prefix.starts_with(&app_path) || app_path.starts_with(&prefix) {
            dependencies.insert(app);
        }
    }
    if ctx
        .db
        .torrents()
        .owner_id()
        .filter(root.owner_id.as_str())
        .any(|t| inside(&t.destination_folder_id) || inside(&t.root_entry_id))
    {
        dependencies.insert("Torrents");
    }
    if ctx
        .db
        .book_marks()
        .owner_id()
        .filter(root.owner_id.as_str())
        .any(|m| inside(&m.file_id))
    {
        dependencies.insert("Books");
    }
    let mut threads = BTreeMap::new();
    for project in ctx
        .db
        .agent_projects()
        .iter()
        .filter(|p| p.source_type == "files")
    {
        if entries.contains_key(&project.source_ref) || ancestors.contains(&project.source_ref) {
            dependencies.insert("Agent");
        }
        if project.source_ref == id {
            for t in ctx
                .db
                .agent_threads()
                .project_id()
                .filter(project.id.as_str())
            {
                threads.insert(t.id, t.owner_id);
            }
        }
    }
    let runs: Vec<_> = ctx
        .db
        .agent_runs()
        .iter()
        .filter(|r| threads.contains_key(&r.thread_id) && crate::agent::active_run(&r.status))
        .map(|r| r.id)
        .collect();
    let branches: Vec<_> = ctx
        .db
        .file_branches()
        .repo_id()
        .filter(id)
        .map(|b| b.name)
        .collect();
    if !branches.is_empty() || !runs.is_empty() {
        blockers.insert("pendingAgentWork");
    }
    if !dependencies.is_empty() {
        blockers.insert("appDependency");
    }
    let uploads: Vec<_> = ctx
        .db
        .uploads()
        .iter()
        .filter(|u| {
            u.state == "uploading"
                && u.expires_at > now(ctx)
                && (inside(&u.parent_id)
                    || inside(&u.file_id)
                    // Older Git and Agent reservations lacked the folder ID.
                    || (u.owner_id == root.owner_id
                        && u.parent_id.is_empty()
                        && u.file_id.is_empty()))
        })
        .map(|u| u.id)
        .collect();
    if !uploads.is_empty() {
        blockers.insert("uploadInFlight");
    }
    let dirty = match history::status(ctx, repo, root) {
        Ok(status) => status
            .changes
            .into_iter()
            .map(|c| json!({"kind":c.kind,"path":c.path,"previousPath":c.previous_path}))
            .collect::<Vec<_>>(),
        Err(_) => {
            blockers.insert("unreadableTree");
            Vec::new()
        }
    };
    if !dirty.is_empty() {
        blockers.insert("uncommittedChanges");
    }
    let mut refs = BTreeMap::new();
    for (name, sha) in crate::git::refs_of(ctx, repo) {
        if !crate::git::valid_ref(&name)
            || !crate::git::valid_sha(&sha)
            || refs.insert(name, sha).is_some()
        {
            blockers.insert("invalidRef");
        }
    }
    if let Some(pin) = ctx
        .db
        .file_git_objects()
        .changeset_id()
        .filter(repo.head_id.as_str())
        .find(|o| o.repo_id == id && !repo.head_id.is_empty())
    {
        refs.insert("refs/heads/main".into(), pin.sha);
    }
    let mut tips = BTreeSet::new();
    for pull in ctx
        .db
        .git_issues()
        .repo_id()
        .filter(id)
        .filter(|i| i.kind == "pull")
    {
        for tip in [&pull.base_sha, &pull.head_sha, &pull.merged_sha] {
            if !tip.is_empty() {
                if ctx
                    .db
                    .file_git_objects()
                    .id()
                    .find(format!("{id}/{tip}"))
                    .is_none()
                {
                    blockers.insert("missingPullTip");
                }
                tips.insert(tip.clone());
            }
        }
        if pull.head.starts_with("agent/") && pull.head_sha.is_empty() {
            // Legacy Agent reviews use a Files changeset, not a native branch.
            blockers.insert("agentReview");
        }
        if pull.state == "open"
            && [&pull.base, &pull.head].iter().any(|b| {
                !refs.contains_key(&format!("refs/heads/{b}"))
                    && !(b.as_str() == "main" && !repo.head_id.is_empty())
            })
        {
            blockers.insert("missingPullBranch");
        }
    }
    let meter = ctx.db.usage().user_id().find(root.owner_id.clone());
    let quota = meter
        .map(|u| row(&u))
        .unwrap_or_else(|| json!({"used":0,"reserved":0,"quota":0}));
    let export = crate::git::git_operation(
        ctx,
        &files,
        &root.owner_id,
        "",
        "export",
        json!({"folderId":id}).as_object().unwrap(),
    )?;
    let source = json!({"repo":repo,"root":root,"path":path,"grants":grants,"threads":threads,
        "entries":entries.values().map(|f|(&f.id,f.revision)).collect::<Vec<_>>(),
        "refs":refs,"tracker":tracker(ctx,id)});
    let archive = match Archive::capture(ctx, root, repo, entries) {
        Ok(data) => row(&data),
        Err(e) if e == "conflict" => {
            blockers.insert("sharedVersion");
            Value::Null
        }
        Err(_) => {
            blockers.insert("missingVersion");
            Value::Null
        }
    };
    Ok(
        json!({"folderId":id,"ownerId":repo.owner_id,"generation":repo.created_at,"revision":repo.revision,
        "path":path,"refs":refs,"tips":tips,"dirty":dirty,"agentBranches":branches,"agentRuns":runs,
        "threads":threads,"uploads":uploads,"nested":nested,"dependencies":dependencies,
        "grants":grants,"links":links,"quota":quota,"blockers":blockers,"source":source,"export":export,"archive":archive}),
    )
}

/// Copy only rows owned exclusively by this repository. A historical version
/// may still belong to a file moved outside the folder or another history. Do
/// not make either case depend on a private owner archive.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Archive {
    root: FileEntry,
    files: Vec<FileEntry>,
    versions: Vec<Version>,
    history: Value,
}

fn sorted<T: serde::Serialize>(rows: impl Iterator<Item = T>) -> Vec<Value> {
    let mut values: Vec<_> = rows.map(|r| row(&r)).collect();
    values.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
    values
}

impl Archive {
    fn capture(
        ctx: &ReducerContext,
        root: &FileEntry,
        repo: &FileRepo,
        entries: BTreeMap<String, FileEntry>,
    ) -> Res<Self> {
        let id = root.id.as_str();
        let sets: Vec<_> = ctx.db.file_changesets().repo_id().filter(id).collect();
        let changes: Vec<_> = sets
            .iter()
            .flat_map(|s| ctx.db.file_changes().changeset_id().filter(s.id.as_str()))
            .collect();
        let mut versions = BTreeMap::new();
        for e in entries.values() {
            for v in ctx.db.versions().file_id().filter(e.id.as_str()) {
                versions.insert(v.id.clone(), v);
            }
        }
        for change in &changes {
            for version_id in [&change.version_id, &change.previous_version_id] {
                if version_id.is_empty() || versions.contains_key(version_id) {
                    continue;
                }
                let v = ctx
                    .db
                    .versions()
                    .id()
                    .find(version_id.clone())
                    .ok_or("contentUnavailable")?;
                if ctx.db.file_entries().id().find(v.file_id.clone()).is_some() {
                    return fail("conflict");
                }
                versions.insert(v.id.clone(), v);
            }
        }
        for v in versions.values() {
            if ctx
                .db
                .file_changes()
                .version_id()
                .filter(v.id.as_str())
                .any(|change| {
                    ctx.db
                        .file_changesets()
                        .id()
                        .find(change.changeset_id)
                        .is_none_or(|set| set.repo_id != id)
                })
            {
                return fail("conflict");
            }
            if ctx
                .db
                .file_blobs()
                .id()
                .find(v.blob_id.clone())
                .is_none_or(|b| b.size != v.size || b.state != "stored")
            {
                return fail("contentUnavailable");
            }
        }
        let history = json!({"repos":[repo],"changesets":sorted(sets.into_iter()),"changes":sorted(changes.into_iter()),
            "trees":sorted(ctx.db.file_trees().repo_id().filter(id)),
            "branches":sorted(ctx.db.file_branches().repo_id().filter(id)),
            "gitObjects":sorted(ctx.db.file_git_objects().repo_id().filter(id)),
            "gitRefs":sorted(ctx.db.file_git_refs().repo_id().filter(id)),
            "gitBlobs":sorted(ctx.db.file_git_blobs().repo_id().filter(id))});
        Ok(Self {
            root: root.clone(),
            files: entries.into_values().collect(),
            versions: versions.into_values().collect(),
            history,
        })
    }
}

fn parse<T: serde::de::DeserializeOwned>(s: &str) -> Res<T> {
    serde_json::from_str(s).map_err(|_| "invalidInput".into())
}

fn published(stage: &str) -> bool {
    matches!(
        stage,
        "observing" | "confirmed" | "enabled" | "written" | "paused" | "frozen"
    )
}

fn contains(ctx: &ReducerContext, ancestor: &str, child: &str) -> bool {
    let mut current = child.to_owned();
    for _ in 0..128 {
        if current == ancestor {
            return true;
        }
        let Some(e) = ctx.db.file_entries().id().find(current) else {
            return false;
        };
        if e.parent_id.is_empty() {
            return false;
        }
        current = e.parent_id;
    }
    true
}

/// Used by Files even for nested writes and changes to the enclosing folder.
pub fn writable(ctx: &ReducerContext, id: &str) -> Res<()> {
    check_write(ctx, id, true)
}

/// Creating a sibling does not move or change the permissions of the repository.
pub fn writable_child(ctx: &ReducerContext, parent_id: &str) -> Res<()> {
    check_write(ctx, parent_id, false)
}

fn check_write(ctx: &ReducerContext, id: &str, affects_descendants: bool) -> Res<()> {
    if id.is_empty() {
        return Ok(());
    }
    for stage in ["switching", "observing", "confirmed", "paused", "frozen"] {
        for c in ctx.db.git_conversions().stage().filter(stage) {
            if contains(ctx, &c.id, id) || affects_descendants && contains(ctx, id, &c.id) {
                return fail("conflict");
            }
        }
    }
    Ok(())
}

pub fn unreserved(ctx: &ReducerContext, id: &str) -> Res<()> {
    if ctx.db.git_archived_ids().id().find(id.to_owned()).is_some() {
        return fail("conflict");
    }
    Ok(())
}

pub fn access(ctx: &ReducerContext, id: &str, write: bool) -> Res<()> {
    if let Some(c) = ctx.db.git_conversions().id().find(id.to_owned()) {
        if matches!(c.stage.as_str(), "paused" | "switching") {
            return fail("contentUnavailable");
        }
        if write && matches!(c.stage.as_str(), "observing" | "confirmed" | "frozen") {
            return fail("forbidden");
        }
    }
    Ok(())
}

pub fn written(ctx: &ReducerContext, id: &str) {
    if let Some(c) = ctx.db.git_conversions().id().find(id.to_owned())
        && c.stage == "enabled"
    {
        ctx.db.git_conversions().id().update(GitConversion {
            stage: "written".into(),
            ..c
        });
    }
}

fn summary(c: &GitConversion) -> Res<Value> {
    let source: Value = parse(&c.source)?;
    let proof: Value = parse(&c.verification)?;
    Ok(
        json!({"folderId":c.id,"stage":c.stage,"generation":c.generation,
        "sourceGeneration":source["repo"]["createdAt"],"revision":source["repo"]["revision"],
        "backupId":c.backup_id,"verification":proof}),
    )
}

pub fn choice(
    ctx: &ReducerContext,
    files: &HistoryFiles,
    operation: &str,
    p: &serde_json::Map<String, Value>,
) -> Res<Value> {
    let (root, role) = history::folder_of(ctx, files, p.get("folderId"), false)?;
    if role != Role::Owner {
        return fail("forbidden");
    }
    owner(ctx, &root)?;
    let id = &root.id;
    let repo = ctx
        .db
        .file_repos()
        .id()
        .find(id.clone())
        .ok_or("notFound")?;
    let saved = ctx.db.git_conversions().id().find(id.clone());
    if operation == "conversionArchive" {
        let archive = ctx
            .db
            .git_archives()
            .id()
            .find(id.clone())
            .ok_or("notFound")?;
        let data: Archive = parse(&archive.document)?;
        if data.root.owner_id != root.owner_id {
            return fail("forbidden");
        }
        if let Some(key) = p.get("versionId") {
            let v = data
                .versions
                .iter()
                .find(|v| key == &v.id)
                .ok_or("notFound")?;
            let name = data
                .files
                .iter()
                .find(|f| f.id == v.file_id)
                .map_or(v.id.as_str(), |f| f.name.as_str());
            return Ok(
                json!({"id":v.id,"name":name,"blobId":v.blob_id,"size":v.size,"mediaType":v.media_type,"revision":1,"locked":true}),
            );
        }
        return Ok(row(&data));
    }
    if operation == "conversion" {
        let state = saved.as_ref().map(summary).transpose()?;
        return Ok(
            json!({"folderId":id,"name":root.name,"revision":repo.revision,"sourceGeneration":repo.created_at,
            "conversion":state,"archive":ctx.db.git_archives().id().find(id.clone()).is_some()}),
        );
    }
    let action = p
        .get("action")
        .and_then(Value::as_str)
        .ok_or("invalidInput")?;
    if action == "approve" {
        if saved.is_some()
            || p.get("revision").and_then(Value::as_u64) != Some(repo.revision.into())
            || p.get("sourceGeneration").and_then(Value::as_f64) != Some(repo.created_at)
            || p.get("acceptReadOnlyFiles") != Some(&json!(true))
        {
            return fail("conflict");
        }
        let report = inspect(ctx, &root, &repo)?;
        if report["blockers"] != json!([]) {
            return fail("conflict");
        }
        let c = ctx.db.git_conversions().insert(GitConversion {
            id: id.clone(),
            owner_id: root.owner_id.clone(),
            generation: crate::unused_uuid(ctx),
            stage: "approved".into(),
            source: crate::stringify(&report["source"]),
            backup_id: String::new(),
            verification: "null".into(),
        });
        return summary(&c);
    }
    let c = saved.ok_or("notFound")?;
    if p.get("generation") != Some(&json!(c.generation)) || c.owner_id != root.owner_id {
        return fail("conflict");
    }
    match action {
        "withdraw"
            if matches!(
                c.stage.as_str(),
                "approved" | "pinned" | "prepared" | "verified"
            ) =>
        {
            // Keep the generation until the operator removes its private stage.
            save(
                ctx,
                GitConversion {
                    verification: "null".into(),
                    ..c
                },
                "withdrawn",
            )
        }
        "confirm"
            if c.stage == "observing"
                && ["cloneFetched", "historyChecked", "discussionsChecked"]
                    .iter()
                    .all(|k| p.get(*k) == Some(&json!(true))) =>
        {
            let next = ctx.db.git_conversions().id().update(GitConversion {
                stage: "confirmed".into(),
                ..c
            });
            summary(&next)
        }
        _ => fail("conflict"),
    }
}

fn refs_for(source: &Value, tips: &Value) -> Res<BTreeMap<String, String>> {
    let mut refs: BTreeMap<String, String> =
        serde_json::from_value(source["refs"].clone()).map_err(|_| "invalidInput")?;
    for tip in tips.as_array().ok_or("invalidInput")? {
        let sha = tip.as_str().ok_or("invalidInput")?;
        refs.insert(format!("refs/dar/keep/{sha}"), sha.to_owned());
    }
    Ok(refs)
}

fn bump(ctx: &ReducerContext, root: &FileEntry) {
    crate::desktop::reset(ctx, &root.owner_id);
    ctx.db.file_entries().id().update(FileEntry {
        revision: root.revision + 1,
        modified_at: now(ctx),
        ..root.clone()
    });
    crate::files::event(ctx, &root.owner_id, &root.id, "modified", None);
}

fn detach(ctx: &ReducerContext, data: &Archive) -> Res<()> {
    let id = &data.root.id;
    for f in &data.files {
        ctx.db.git_archived_ids().insert(GitArchivedId {
            id: f.id.clone(),
            repo_id: id.clone(),
        });
        ctx.db.favorites().id().delete(f.id.clone());
        for link in ctx
            .db
            .public_shares()
            .file_id()
            .filter(f.id.as_str())
            .collect::<Vec<_>>()
        {
            if link.expires_at > now(ctx) {
                return fail("conflict");
            }
            ctx.db.public_shares().id().delete(link.id);
        }
        ctx.db.file_entries().id().delete(f.id.clone());
    }
    for v in &data.versions {
        ctx.db.versions().id().update(Version {
            file_id: format!("archive:{id}"),
            ..v.clone()
        });
    }
    // Do not call drop_repo: it would release versions and destroy the tracker.
    macro_rules! take {
        ($key:literal,$table:ident) => {
            for r in data.history[$key].as_array().ok_or("invalidInput")? {
                ctx.db
                    .$table()
                    .id()
                    .delete(r["id"].as_str().ok_or("invalidInput")?.to_owned());
            }
        };
    }
    take!("changes", file_changes);
    take!("changesets", file_changesets);
    take!("trees", file_trees);
    take!("gitRefs", file_git_refs);
    take!("gitObjects", file_git_objects);
    take!("gitBlobs", file_git_blobs);
    Ok(())
}

fn publish(
    ctx: &ReducerContext,
    root: &FileEntry,
    repo: &FileRepo,
    c: &GitConversion,
    report: &Value,
) -> Res<()> {
    let proof: Value = parse(&c.verification)?;
    let refs = refs_for(&report["source"], &report["tips"])?;
    let used = proof["used"]
        .as_u64()
        .filter(|n| *n <= 9_007_199_254_740_991)
        .ok_or("invalidInput")? as f64;
    if proof["refs"] != json!(refs)
        || refs.is_empty() != (used == 0.0)
        || !repo.head_id.is_empty() && !refs.contains_key("refs/heads/main")
        || ctx.db.native_repos().id().find(root.id.clone()).is_some()
    {
        return fail("conflict");
    }
    history::charge(ctx, &owner(ctx, root)?, &root.owner_id, used)?;
    let document = crate::stringify(&report["archive"]);
    detach(ctx, &parse(&document)?)?;
    ctx.db.git_archives().insert(GitArchive {
        id: root.id.clone(),
        document,
    });
    ctx.db.file_repos().id().update(FileRepo {
        head_id: String::new(),
        sequence: 0,
        revision: repo.revision + 1,
        modified_at: now(ctx),
        ..repo.clone()
    });
    ctx.db.native_repos().insert(NativeRepo {
        id: root.id.clone(),
        generation: c.generation.clone(),
        refs: proof["refs"].to_string(),
        used,
        completed: String::new(),
    });
    bump(ctx, root);
    Ok(())
}

fn undo(ctx: &ReducerContext, root: &FileEntry, repo: &FileRepo, c: &GitConversion) -> Res<()> {
    let id = &root.id;
    let native = ctx
        .db
        .native_repos()
        .id()
        .find(id.clone())
        .ok_or("conflict")?;
    let proof: Value = parse(&c.verification)?;
    let source: Value = parse(&c.source)?;
    if !native.completed.is_empty()
        || native.generation != c.generation
        || json!(crate::native_git::refs(&native)?) != proof["refs"]
        || crate::stringify(&tracker(ctx, id)) != source["tracker"].to_string()
        || ctx.db.native_writes().id().find(id.clone()).is_some()
    {
        return fail("conflict");
    }
    let archive = ctx
        .db
        .git_archives()
        .id()
        .find(id.clone())
        .ok_or("conflict")?;
    let data: Archive = parse(&archive.document)?;
    for v in &data.versions {
        let stored = ctx
            .db
            .versions()
            .id()
            .find(v.id.clone())
            .ok_or("conflict")?;
        if stored.file_id != format!("archive:{id}")
            || stored.blob_id != v.blob_id
            || stored.size != v.size
        {
            return fail("conflict");
        }
        ctx.db.versions().id().update(v.clone());
    }
    for f in data.files {
        if ctx
            .db
            .git_archived_ids()
            .id()
            .find(f.id.clone())
            .is_none_or(|a| a.repo_id != *id)
            || ctx.db.file_entries().id().find(f.id.clone()).is_some()
            || crate::files::find_key(ctx, &f.list_key).is_some()
        {
            return fail("conflict");
        }
        ctx.db.git_archived_ids().id().delete(f.id.clone());
        if f.favorite {
            ctx.db.favorites().insert(Favorite {
                id: f.id.clone(),
                file_id: f.id.clone(),
                list_key: format!("{}/{}/{}", f.owner_id, f.name.to_lowercase(), f.id),
            });
        }
        ctx.db.file_entries().insert(f);
    }
    ctx.db.file_repos().id().delete(id.clone());
    history::restore_history(ctx, Some(&data.history))?;
    let original = ctx
        .db
        .file_repos()
        .id()
        .find(id.clone())
        .ok_or("conflict")?;
    if !history::status(ctx, &original, root)?.changes.is_empty() {
        return fail("conflict");
    }
    ctx.db.file_repos().id().update(FileRepo {
        revision: repo.revision + 1,
        modified_at: now(ctx),
        ..original
    });
    ctx.db.native_repos().id().delete(id.clone());
    ctx.db.git_archives().id().delete(id.clone());
    history::release(ctx, &root.owner_id, native.used);
    bump(ctx, root);
    Ok(())
}

fn save(ctx: &ReducerContext, mut c: GitConversion, stage: &str) -> Res<Value> {
    c.stage = stage.into();
    summary(&ctx.db.git_conversions().id().update(c))
}

fn stale(ctx: &ReducerContext, mut c: GitConversion) -> Res<Value> {
    c.verification = "null".into();
    save(ctx, c, "stale")
}

/// Only the service can advance a conversion. Each request after inspection
/// carries the attempt ID, so retries cannot act on a later owner choice.
pub fn operator(ctx: &ReducerContext, p: &Value) -> Res<Value> {
    let id = history::id(p.get("folderId"))?;
    let op = p["step"].as_str().ok_or("invalidInput")?;
    let root = ctx
        .db
        .file_entries()
        .id()
        .find(id.clone())
        .ok_or("notFound")?;
    let repo = ctx
        .db
        .file_repos()
        .id()
        .find(id.clone())
        .ok_or("notFound")?;
    let files = owner(ctx, &root)?;
    let saved = ctx.db.git_conversions().id().find(id.clone());
    if op == "inspect" {
        let mut report = inspect(ctx, &root, &repo)?;
        report["conversion"] = saved
            .as_ref()
            .map(summary)
            .transpose()?
            .unwrap_or(Value::Null);
        return Ok(report);
    }
    let mut c = saved.ok_or("forbidden")?;
    if c.owner_id != root.owner_id || c.owner_id != repo.owner_id {
        return fail("forbidden");
    }
    if op == "status" {
        return summary(&c);
    }
    if p["generation"] != c.generation || ctx.db.native_writes().id().find(id.clone()).is_some() {
        return fail("conflict");
    }
    if op == "cancel" && !published(&c.stage) {
        ctx.db.git_conversions().id().delete(id);
        return Ok(json!({"stage":"cancelled"}));
    }
    if published(&c.stage) {
        let n = ctx
            .db
            .native_repos()
            .id()
            .find(id.clone())
            .ok_or("conflict")?;
        if n.generation != c.generation {
            return fail("conflict");
        }
        return match op {
            "enable" if c.stage == "confirmed" && n.completed.is_empty() => save(ctx, c, "enabled"),
            "pause" => {
                let stage = if matches!(c.stage.as_str(), "written" | "frozen")
                    || !n.completed.is_empty()
                {
                    "frozen"
                } else {
                    "paused"
                };
                save(ctx, c, stage)
            }
            "archive" => {
                let archive = ctx.db.git_archives().id().find(id).ok_or("conflict")?;
                Ok(json!({"archive":archive.document,"native":n,"tracker":tracker(ctx,&root.id)}))
            }
            "undo" if c.stage == "paused" => {
                undo(ctx, &root, &repo, &c)?;
                save(ctx, c, "rolledBack")
            }
            _ => fail("conflict"),
        };
    }
    if matches!(c.stage.as_str(), "stale" | "rolledBack" | "withdrawn") {
        return fail("conflict");
    }
    let report = inspect(ctx, &root, &repo)?;
    if c.source != crate::stringify(&report["source"]) || report["blockers"] != json!([]) {
        return stale(ctx, c);
    }
    match op {
        "source" => Ok(report),
        "pin" if c.stage == "approved" => {
            let commits = p["commits"].as_array().ok_or("invalidInput")?;
            let blobs = p["blobs"].as_array().ok_or("invalidInput")?;
            for i in (0..commits.len().max(blobs.len())).step_by(1000) {
                let chunk = |items: &Vec<Value>| {
                    items.iter().skip(i).take(1000).cloned().collect::<Vec<_>>()
                };
                let doc = json!({"folderId":id,"commits":chunk(commits),"blobs":chunk(blobs)});
                let answer = crate::git::git_operation(
                    ctx,
                    &files,
                    &root.owner_id,
                    "",
                    "pin",
                    doc.as_object().unwrap(),
                )?;
                if answer["conflict"] == true {
                    return fail("conflict");
                }
            }
            let next = inspect(ctx, &root, &repo)?;
            if !repo.head_id.is_empty() && next["refs"]["refs/heads/main"].is_null() {
                return fail("conflict");
            }
            c.source = crate::stringify(&next["source"]);
            c.backup_id = history::id(p.get("backupId"))?;
            save(ctx, c, "pinned")
        }
        "prepared" if c.stage == "pinned" => save(ctx, c, "prepared"),
        "verify" if matches!(c.stage.as_str(), "prepared" | "verified") => {
            let proof = &p["proof"];
            if proof["refs"] != json!(refs_for(&report["source"], &report["tips"])?)
                || proof["pullTips"] != report["tips"]
                || proof["fsck"] != true
                || proof["clone"] != true
                || proof["fetch"] != true
                || !crate::blobs::is_blob_id(proof["archiveSha256"].as_str().unwrap_or_default())
            {
                return fail("conflict");
            }
            c.verification = crate::stringify(proof);
            save(ctx, c, "verified")
        }
        "lock" if matches!(c.stage.as_str(), "verified" | "switching") => {
            let proof: Value = parse(&c.verification)?;
            let used = proof["used"].as_u64().ok_or("invalidInput")?;
            if !files.fits_quota(&crate::files::meter(ctx, &repo.owner_id), used as f64) {
                return fail("quotaExceeded");
            }
            save(ctx, c, "switching")
        }
        "publish" if c.stage == "switching" && c.verification == crate::stringify(&p["proof"]) => {
            publish(ctx, &root, &repo, &c, &report)?;
            save(ctx, c, "observing")
        }
        "invalidate" => stale(ctx, c),
        _ => fail("conflict"),
    }
}

pub fn snapshot(ctx: &ReducerContext) -> Res<Vec<Value>> {
    ctx.db
        .git_archives()
        .iter()
        .map(|a| {
            let state = ctx
                .db
                .git_conversions()
                .id()
                .find(a.id.clone())
                .ok_or("contentUnavailable")?;
            if !published(&state.stage) {
                return fail("conflict");
            }
            Ok(json!({"conversion":state,"archive":a}))
        })
        .collect()
}

/// Archived versions have a private, non-addressable file ID. They still own
/// their blobs in the ordinary version index and are charged exactly once.
pub fn restore(ctx: &ReducerContext, snapshot: &Value) -> Res<()> {
    let mut expected = BTreeSet::new();
    for r in snapshot["nativeGit"].as_array().ok_or("invalidInput")? {
        if r["converted"].as_bool().ok_or("invalidInput")? {
            expected.insert(history::id(r.get("id"))?);
        }
    }
    for item in snapshot["gitArchives"].as_array().ok_or("invalidInput")? {
        let c: GitConversion =
            serde_json::from_value(item["conversion"].clone()).map_err(|_| "invalidInput")?;
        let a: GitArchive =
            serde_json::from_value(item["archive"].clone()).map_err(|_| "invalidInput")?;
        let data: Archive = parse(&a.document)?;
        let source: Value = parse(&c.source)?;
        let proof: Value = parse(&c.verification)?;
        let id = &c.id;
        let n = ctx
            .db
            .native_repos()
            .id()
            .find(id.clone())
            .ok_or("invalidInput")?;
        let repo = ctx
            .db
            .file_repos()
            .id()
            .find(id.clone())
            .ok_or("invalidInput")?;
        if !expected.remove(id)
            || !published(&c.stage)
            || c.owner_id != repo.owner_id
            || a.id != *id
            || data.root.id != *id
            || data.root.owner_id != c.owner_id
            || c.generation != n.generation
            || data.history["repos"] != json!([source["repo"]])
            || source["repo"]["id"] != *id
            || source["repo"]["ownerId"] != c.owner_id
            || crate::stringify(&row(&data.root)) != source["root"].to_string()
            || data.history["branches"] != json!([])
        {
            return fail("invalidInput");
        }
        if !matches!(c.stage.as_str(), "written" | "frozen")
            && (!n.completed.is_empty()
                || proof["refs"] != json!(crate::native_git::refs(&n)?)
                || crate::stringify(&tracker(ctx, id)) != source["tracker"].to_string())
        {
            return fail("invalidInput");
        }
        let mut folders = BTreeSet::from([id.clone()]);
        let mut files = BTreeSet::new();
        for f in &data.files {
            crate::opaque_id(&f.id)?;
            if f.owner_id != c.owner_id
                || ctx.db.file_entries().id().find(f.id.clone()).is_some()
                || !files.insert(f.id.clone())
                || crate::name_of(&f.name)? != f.name
                || !matches!(f.kind.as_str(), "folder" | "file")
                || ctx
                    .db
                    .public_shares()
                    .file_id()
                    .filter(f.id.as_str())
                    .next()
                    .is_some()
            {
                return fail("invalidInput");
            }
            ctx.db.git_archived_ids().insert(GitArchivedId {
                id: f.id.clone(),
                repo_id: id.clone(),
            });
        }
        for _ in 0..128 {
            let len = folders.len();
            for f in &data.files {
                if f.kind == "folder" && folders.contains(&f.parent_id) {
                    folders.insert(f.id.clone());
                }
            }
            if folders.len() == len {
                break;
            }
        }
        let mut used = 0.0;
        let mut versions = BTreeSet::new();
        let mut contents = BTreeSet::new();
        let kept = history::history_version_owners(Some(&data.history));
        for v in data.versions {
            if (!files.contains(&v.file_id) && kept.get(&v.id) != Some(&c.owner_id))
                || !versions.insert(v.id.clone())
                || ctx.db.versions().id().find(v.id.clone()).is_some()
                || ctx
                    .db
                    .file_blobs()
                    .id()
                    .find(v.blob_id.clone())
                    .is_none_or(|b| b.size != v.size)
            {
                return fail("invalidInput");
            }
            used += v.size;
            contents.insert((v.file_id.clone(), v.blob_id.clone()));
            ctx.db.versions().insert(Version {
                file_id: format!("archive:{id}"),
                ..v
            });
        }
        for f in data.files {
            let key = if f.trashed {
                format!("{}/trash/{}/{}", f.owner_id, f.name.to_lowercase(), f.id)
            } else {
                crate::files::key(&f.owner_id, &f.parent_id, &f.name)
            };
            if !folders.contains(&f.parent_id)
                || key != f.list_key
                || f.kind == "file" && !contents.contains(&(f.id, f.blob_id))
            {
                return fail("invalidInput");
            }
        }
        let mut sets = BTreeSet::new();
        for key in ["changesets", "trees", "gitObjects", "gitRefs", "gitBlobs"] {
            for r in data.history[key].as_array().ok_or("invalidInput")? {
                if r["repoId"] != *id {
                    return fail("invalidInput");
                }
                if key == "changesets" {
                    sets.insert(history::id(r.get("id"))?);
                }
                if key == "trees"
                    && !versions.contains(r["versionId"].as_str().ok_or("invalidInput")?)
                {
                    return fail("invalidInput");
                }
            }
        }
        for r in data.history["changes"].as_array().ok_or("invalidInput")? {
            if !sets.contains(r["changesetId"].as_str().ok_or("invalidInput")?) {
                return fail("invalidInput");
            }
            for field in ["versionId", "previousVersionId"] {
                let v = r[field].as_str().ok_or("invalidInput")?;
                if !v.is_empty() && !versions.contains(v) {
                    return fail("invalidInput");
                }
            }
        }
        let meter = crate::files::meter(ctx, &c.owner_id);
        ctx.db.usage().user_id().update(Usage {
            used: meter.used + used,
            ..meter
        });
        ctx.db.git_archives().insert(a);
        ctx.db.git_conversions().insert(c);
    }
    if !expected.is_empty() {
        return fail("invalidInput");
    }
    Ok(())
}
