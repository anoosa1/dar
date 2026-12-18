//! Publication order is reservation, durable objects, authorization, refs, database.
//! The durable before/after maps let recovery make the same decision after any stop.
use super::*;
use crate::root::{create_durable_file, replace_durable_file, sync_directory};
use std::fs::{self, File, OpenOptions};
use std::os::unix::fs::OpenOptionsExt;
pub(crate) mod backup;
pub(crate) mod conversion;

pub(crate) type Refs = BTreeMap<String, String>;

#[derive(Deserialize, serde::Serialize, Clone)]
pub struct Pull {
    base: String,
    head: String,
    open: bool,
    tips: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Pending {
    id: String,
    operation_id: String,
    plan: String,
}

#[derive(Deserialize)]
struct Plan {
    before: Refs,
    after: Refs,
    generation: String,
}

fn disk(_: io::Error) -> AppError {
    recovery_required()
}

/// An operator can run in a different process. The OS releases the barrier on death.
pub async fn barrier(root: &Path, exclusive: bool) -> Result<File> {
    let path = root.join("repositories.lock");
    tokio::task::spawn_blocking(move || {
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .mode(0o600)
            .custom_flags(crate::root::libc_nofollow())
            .open(path)
            .map_err(disk)?;
        if exclusive {
            file.lock()
        } else {
            file.lock_shared()
        }
        .map_err(disk)?;
        Ok(file)
    })
    .await
    .map_err(|_| AppError::internal())?
}

pub fn mark(root: &Path) -> Result<()> {
    let file = root.join("instance.json");
    if fs::read(&file).map_err(disk)? != br#"{"format":"dar-spacetime-v2"}"# {
        replace_durable_file(&file, br#"{"format":"dar-spacetime-v2"}"#).map_err(disk)?;
    }
    Ok(())
}

/// Recovery, backup and normal access must reject the same unsafe storage.
pub(crate) fn check_layout(base: &Path, dir: &Path, generation: &str) -> Result<()> {
    for path in [
        base.to_owned(),
        dir.to_owned(),
        dir.join("objects"),
        dir.join("objects/pack"),
        dir.join("refs"),
    ] {
        if !fs::symlink_metadata(path).is_ok_and(|m| m.is_dir()) {
            return Err(recovery_required());
        }
    }
    for name in ["HEAD", "config"] {
        if !fs::symlink_metadata(dir.join(name)).is_ok_and(|m| m.is_file()) {
            return Err(recovery_required());
        }
    }
    for name in [
        "commondir",
        "objects/info/alternates",
        "objects/info/http-alternates",
    ] {
        if !matches!(fs::symlink_metadata(dir.join(name)), Err(e) if e.kind() == io::ErrorKind::NotFound)
        {
            return Err(recovery_required());
        }
    }
    if fs::read(dir.join("HEAD")).map_err(disk)? != b"ref: refs/heads/main\n" {
        return Err(recovery_required());
    }
    // A staged read-only mirror has no published generation.
    if generation.is_empty() {
        return Ok(());
    }
    let file = dir.join("dar-generation");
    if !uuid_like(generation)
        || !fs::symlink_metadata(&file).is_ok_and(|m| m.is_file())
        || fs::read_to_string(&file).map_err(disk)? != generation
    {
        return Err(recovery_required());
    }
    Ok(())
}

pub async fn init(dir: &Path, generation: &str) -> Result<()> {
    if !uuid_like(generation) || dir.try_exists().map_err(disk)? {
        return Err(recovery_required());
    }
    create_private_dir(dir).await?;
    git(dir, &["init", "--bare", "-q", "-b", "main", path_str(dir)]).await?;
    for (key, value) in [
        ("transfer.hideRefs", "refs/dar/"),
        ("uploadpack.allowFilter", "true"),
        ("uploadpack.allowReachableSHA1InWant", "true"),
        ("core.fsync", "loose-object,reference"),
        ("gc.auto", "0"),
    ] {
        git(dir, &["--git-dir", path_str(dir), "config", key, value]).await?;
    }
    create_durable_file(&dir.join("dar-generation"), generation.as_bytes()).map_err(disk)?;
    for file in [
        "config",
        "HEAD",
        "objects",
        "refs",
        "refs/heads",
        "refs/tags",
        "objects/pack",
    ] {
        File::open(dir.join(file))
            .and_then(|f| f.sync_all())
            .map_err(disk)?;
    }
    sync_directory(dir)
        .and_then(|_| sync_directory(dir.parent().unwrap()))
        .map_err(disk)?;
    Ok(())
}

pub fn can_create(r: &crate::http::Api<'_>) -> bool {
    r.runtime.config.development
        && std::env::var("DAR_TEST_NATIVE_GIT_USER").ok().as_deref() == Some(r.username())
}

pub async fn create(r: &crate::http::Api<'_>, input: Value) -> Result<Value> {
    let runtime = r.runtime;
    if !can_create(r) {
        return Err(AppError::not_found());
    }
    let id = crate::root::uuid();
    let generation = crate::root::uuid();
    let _gate = runtime.git.lock(&id).await;
    let _barrier = barrier(&runtime.root, true).await?;
    mark(&runtime.root)?;
    let dir = runtime.root.join(format!("repositories/{id}.git"));
    init(&dir, &generation).await?;
    // On an ambiguous database failure keep the directory. Never destroy a
    // repository which the database might already have published.
    let result = runtime
        .git
        .call(
            r.session_id(),
            "nativeCreate",
            json!({"folderId":id,"generation":generation,
        "name":input["name"],"parentId":input["parentId"]}),
        )
        .await;
    if let Err(e) = &result
        && e.status < 500
    {
        let _ = tokio::fs::remove_dir_all(&dir).await;
    }
    result
}

async fn service(db: &Database, operation: &str, value: Value) -> Result<Value> {
    db.call("service_native_git", json!([operation, value.to_string()]))
        .await
}

pub async fn actual_refs(dir: &Path) -> Result<Refs> {
    let out = git(
        dir,
        &[
            "--git-dir",
            path_str(dir),
            "for-each-ref",
            "--format=%(refname) %(objectname) %(objecttype)",
        ],
    )
    .await?;
    let mut refs = Refs::new();
    for line in lines(&out.stdout) {
        let f: Vec<_> = line.split(' ').collect();
        if f.len() != 3 || !matches!(f[2], "commit" | "tag") || !is_sha(f[1]) {
            return Err(recovery_required());
        }
        refs.insert(f[0].into(), f[1].into());
    }
    Ok(refs)
}

async fn finish(db: &Database, id: &str, operation: &str, commit: bool) -> Result<()> {
    service(
        db,
        if commit { "finish" } else { "cancel" },
        json!({"folderId":id,"operationId":operation}),
    )
    .await?;
    Ok(())
}

/// Called only under the exclusive barrier. Unexpected tips leave the reservation
/// in place, fencing every read and write until an operator repairs the repository.
pub async fn recover(db: &Database, root: &Path) -> Result<bool> {
    let pending: Vec<Pending> = serde_json::from_value(service(db, "pending", json!({})).await?)
        .map_err(|_| recovery_required())?;
    let mut clean = true;
    for p in pending {
        let plan: Plan = serde_json::from_str(&p.plan).map_err(|_| recovery_required())?;
        if !uuid_like(&p.id) {
            return Err(recovery_required());
        }
        let dir = root.join(format!("repositories/{}.git", p.id));
        let result = async {
            check_layout(&root.join("repositories"), &dir, &plan.generation)?;
            let actual = actual_refs(&dir).await?;
            let commit = actual == plan.after;
            if !commit && actual != plan.before {
                return Err(recovery_required());
            }
            if commit {
                sync_refs(&dir, &plan.before, &plan.after)?;
            }
            finish(db, &p.id, &p.operation_id, commit).await
        }
        .await;
        if result.is_err() {
            clean = false;
            eprintln!(
                "Native Git repository {} requires repair. Publication remains blocked.",
                p.id
            );
        }
    }
    Ok(clean)
}

pub async fn startup(db: &Database, root: &Path) -> Result<()> {
    let _lock = barrier(root, true).await?;
    recover(db, root).await?;
    Ok(())
}

pub(super) fn indexed(state: &GitState) -> Refs {
    let mut result: Refs = state
        .refs
        .iter()
        .map(|r| (r.name.clone(), r.sha.clone()))
        .collect();
    if let Some(main) = &state.main {
        result.insert(MAIN_REF.into(), main.clone());
    }
    result
}

pub(super) async fn writing_state(
    repos: &Repositories,
    session: &str,
    id: &str,
) -> Result<GitState> {
    let state: GitState = serde_json::from_value(
        repos
            .call(session, "state", json!({"folderId":id,"writing":true}))
            .await?,
    )
    .map_err(|_| recovery_required())?;
    if state.folder_id != id || state.storage != Storage::Native || !uuid_like(id) {
        return Err(AppError::new("conflict", 409));
    }
    state.check_write()?;
    Ok(state)
}

async fn ancestor(dir: &Path, env: &[(&str, &str)], a: &str, b: &str) -> Result<bool> {
    if a == b {
        return Ok(true);
    }
    match git_full(
        dir,
        &["merge-base", "--is-ancestor", a, b],
        env,
        b"",
        true,
        Duration::from_secs(300),
    )
    .await?
    .code
    {
        0 => Ok(true),
        1 => Ok(false),
        _ => Err(failed()),
    }
}

/// Sum each reachable object once by its logical size. Ordinary forward pushes
/// exclude all prior tips. Rewrites and removals reconcile the resulting graph.
pub async fn reachable(
    dir: &Path,
    env: &[(&str, &str)],
    refs: &Refs,
    exclude: Option<&Refs>,
) -> Result<u64> {
    if refs.is_empty() {
        return Ok(0);
    }
    let mut input = String::new();
    for sha in refs.values() {
        input += sha;
        input.push('\n');
    }
    if let Some(old) = exclude {
        for sha in old.values() {
            input.push('^');
            input += sha;
            input.push('\n');
        }
    }
    let ids = git_full(
        dir,
        &["rev-list", "--objects", "--no-object-names", "--stdin"],
        env,
        input.as_bytes(),
        false,
        Duration::from_secs(300),
    )
    .await?
    .stdout;
    if ids.is_empty() {
        return Ok(0);
    }
    // rev-list stops at excluded tips. A revert can name an older tree
    // outside that boundary. Check only candidates already in the main store
    // against the full old graph. New objects are still in quarantine.
    let previous = async {
        let mut charged = HashSet::new();
        if exclude.is_some_and(|old| !old.is_empty()) {
            let stored = git_in(
                dir,
                &[
                    "--git-dir",
                    path_str(dir),
                    "cat-file",
                    "--batch-check=%(objectname)",
                ],
                &ids,
            )
            .await?;
            if stored
                .stdout
                .split(|b| *b == b'\n')
                .any(|line| line.len() == 40)
            {
                let old = git(
                    dir,
                    &[
                        "--git-dir",
                        path_str(dir),
                        "rev-list",
                        "--objects",
                        "--no-object-names",
                        "--all",
                    ],
                )
                .await?;
                charged.extend(old.stdout.split(|b| *b == b'\n').map(<[u8]>::to_vec));
            }
        }
        Ok::<_, AppError>(charged)
    };
    let sizes = git_full(
        dir,
        &["cat-file", "--batch-check=%(objectsize)"],
        env,
        &ids,
        false,
        Duration::from_secs(300),
    );
    let (sizes, charged) = tokio::try_join!(sizes, previous)?;
    let sizes = lines(&sizes.stdout);
    let names = ids.split(|b| *b == b'\n').filter(|id| !id.is_empty());
    if sizes.len() != names.clone().count() {
        return Err(recovery_required());
    }
    names.zip(sizes).try_fold(0u64, |total, (id, size)| {
        if charged.contains(id) {
            return Ok(total);
        }
        total
            .checked_add(size.parse::<u64>().map_err(|_| recovery_required())?)
            .ok_or_else(recovery_required)
    })
}

fn sync_refs(dir: &Path, before: &Refs, after: &Refs) -> Result<()> {
    let mut dirs = HashSet::new();
    let mut deleted = false;
    for name in before
        .keys()
        .chain(after.keys().filter(|n| !before.contains_key(*n)))
    {
        if before.get(name) == after.get(name) {
            continue;
        }
        let path = dir.join(name);
        // update-ref fsyncs each lockfile before rename (core.fsync=reference).
        // Deletion can also replace packed-refs in the repository root.
        deleted |= !after.contains_key(name);
        for parent in path.ancestors().skip(1) {
            if parent == dir {
                break;
            }
            if dirs.insert(parent.to_path_buf()) && parent.is_dir() {
                sync_directory(parent).map_err(disk)?;
            }
        }
    }
    if deleted {
        sync_directory(dir).map_err(disk)?;
    }
    Ok(())
}

fn flush_pack(quarantine: &Path) -> Result<Vec<PathBuf>> {
    let mut paths = fs::read_dir(quarantine.join("pack"))
        .map_err(disk)?
        .map(|r| r.map(|e| e.path()))
        .collect::<io::Result<Vec<_>>>()
        .map_err(disk)?;
    paths.sort_by_key(|path| path.extension().is_some_and(|s| s == "idx"));
    for path in &paths {
        if !fs::symlink_metadata(path).is_ok_and(|m| m.is_file()) {
            return Err(recovery_required());
        }
        File::open(path).and_then(|f| f.sync_all()).map_err(disk)?;
    }
    Ok(paths)
}

fn install_objects(dir: &Path, quarantine: &Path, paths: Vec<PathBuf>) -> Result<()> {
    let dest = dir.join("objects/pack");
    for path in paths {
        fs::rename(&path, dest.join(path.file_name().unwrap())).map_err(disk)?;
    }
    sync_directory(&dest).map_err(disk)?;
    let objects = dir.join("objects");
    let mut loose = false;
    for entry in fs::read_dir(quarantine).map_err(disk)? {
        let entry = entry.map_err(disk)?;
        let prefix = entry.file_name();
        let name = prefix.to_str().ok_or_else(recovery_required)?;
        if name.len() != 2 || !name.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        if !entry.file_type().map_err(disk)?.is_dir() {
            return Err(recovery_required());
        }
        let dest = objects.join(name);
        match fs::create_dir(&dest) {
            Ok(()) => {}
            Err(e)
                if e.kind() == io::ErrorKind::AlreadyExists
                    && fs::symlink_metadata(&dest).is_ok_and(|m| m.is_dir()) => {}
            _ => return Err(recovery_required()),
        }
        for file in fs::read_dir(entry.path()).map_err(disk)? {
            let file = file.map_err(disk)?;
            if !file.file_type().map_err(disk)?.is_file()
                || !is_sha(&format!("{name}{}", file.file_name().to_string_lossy()))
            {
                return Err(recovery_required());
            }
            File::open(file.path())
                .and_then(|f| f.sync_all())
                .map_err(disk)?;
            fs::rename(file.path(), dest.join(file.file_name())).map_err(disk)?;
        }
        sync_directory(&dest).map_err(disk)?;
        loose = true;
    }
    if loose {
        sync_directory(&objects).map_err(disk)?;
    }
    Ok(())
}

/// Reopen the checked branch after a reload, using the same shape as Folder History.
pub async fn agent_branch(
    runtime: &crate::http::Runtime,
    session: &str,
    id: &str,
    thread: &str,
) -> Result<Value> {
    let _gate = runtime.git.lock(id).await;
    let state = runtime.git.resolve_locked(session, id, None).await?;
    if state.storage != Storage::Native {
        return Err(AppError::new("conflict", 409));
    }
    let (dir, state) = runtime.git.open_locked(session, state).await?;
    let refs = indexed(&state);
    agent_view(
        &dir,
        &state,
        thread,
        state.revision as u32,
        refs.get(&format!("refs/heads/agent/{thread}")),
    )
    .await
}

async fn agent_view(
    dir: &Path,
    state: &GitState,
    thread: &str,
    revision: u32,
    tip: Option<&String>,
) -> Result<Value> {
    let name = format!("agent/{thread}");
    let mut result = json!({"tracked":true,"storage":"native","folderId":state.folder_id,
        "revision":revision,"branch":null});
    if let Some(sha) = tip {
        let date = git(
            dir,
            &["--git-dir", path_str(dir), "log", "-1", "--format=%at", sha],
        )
        .await?
        .text()
        .parse::<u64>()
        .map_err(|_| recovery_required())?
            * 1000;
        let changes =
            crate::git_api::changes(dir, state.main.as_deref().unwrap_or(EMPTY_TREE), sha, false)
                .await?;
        result["branch"] = json!({"name":name,"threadId":thread,"sha":sha,
            "author":"Dar Agent","message":"Agent changes","createdAt":date,"modifiedAt":date,"changes":changes});
    }
    Ok(result)
}

/// The review card can only fast-forward main and retire its reserved branch.
/// A diverged main needs a new review through the Git app.
pub async fn finish_agent(
    runtime: &crate::http::Runtime,
    session: &str,
    id: &str,
    name: &str,
    revision: &Value,
    merge: bool,
) -> Result<Option<Value>> {
    let _gate = runtime.git.lock(id).await;
    // Only native repositories accept the write-state request with PR tips.
    if runtime.git.resolve_locked(session, id, None).await?.storage != Storage::Native {
        return Ok(None);
    }
    let state = writing_state(&runtime.git, session, id).await?;
    if revision.as_f64() != Some(state.revision) {
        return Err(AppError::new("conflict", 409));
    }
    if !name.strip_prefix("agent/").is_some_and(uuid_like) {
        return Err(AppError::invalid());
    }
    let (dir, state) = runtime.git.open_locked(session, state).await?;
    let reference = format!("refs/heads/{name}");
    let sha = indexed(&state)
        .remove(&reference)
        .ok_or_else(AppError::not_found)?;
    let scratch = Staging::new(&dir, state.storage).await?;
    let mut commands = Vec::new();
    if merge {
        if let Some(main) = &state.main
            && !ancestor(&dir, &scratch.env(), main, &sha).await?
        {
            return Err(AppError::with(
                "conflict",
                409,
                "Main has changed. Review the branch in Git.",
            ));
        }
        commands.push(RefCommand {
            name: MAIN_REF.into(),
            old: state.main.clone().unwrap_or_else(|| ZERO.into()),
            new: sha.clone(),
        });
    }
    commands.push(RefCommand {
        name: reference,
        old: sha,
        new: ZERO.into(),
    });
    let outcome = publish(
        runtime,
        session,
        &state,
        &dir,
        &scratch.env(),
        &commands,
        true,
        &scratch.path,
        true,
    )
    .await?;
    if outcome.results.values().any(Option::is_some) {
        return Err(AppError::new("conflict", 409));
    }
    Ok(Some(json!({"merged":merge})))
}

/// Build from the pinned main tree in a private index. Never trust the working
/// copy's repository, hooks, configuration or refs.
pub async fn publish_agent(
    runtime: &crate::http::Runtime,
    session: &str,
    id: &str,
    thread: &str,
    pin: &crate::agent::workspace::NativeBaseline,
    changes: &[crate::agent::workspace::BranchChange],
) -> Result<Value> {
    let _gate = runtime.git.lock(id).await;
    let state = writing_state(&runtime.git, session, id).await?;
    let (dir, state) = runtime.git.open_locked(session, state).await?;
    if state.storage != Storage::Native
        || pin.generation != state.native_generation
        || pin.commit != state.main
    {
        return Err(AppError::new("conflict", 409));
    }
    let scratch = Staging::new(&dir, state.storage).await?;
    let index = scratch.path.join("index");
    let mut env = scratch.env();
    env.extend([
        ("GIT_INDEX_FILE", path_str(&index)),
        ("GIT_AUTHOR_NAME", "Dar Agent"),
        ("GIT_AUTHOR_EMAIL", "agent@dar.invalid"),
        ("GIT_COMMITTER_NAME", "Dar Agent"),
        ("GIT_COMMITTER_EMAIL", "agent@dar.invalid"),
    ]);
    let run = async |args: &[&str], input: &[u8]| {
        git_full(&dir, args, &env, input, false, Duration::from_secs(120)).await
    };
    run(
        &["read-tree", pin.commit.as_deref().unwrap_or("--empty")],
        b"",
    )
    .await?;
    let mut records = String::new();
    for change in changes {
        let path = crate::agent::workspace::safe_path(&change.path)?;
        if let Some(data) = &change.data {
            let entry = run(
                &["--literal-pathspecs", "ls-files", "--stage", "--", path],
                b"",
            )
            .await?
            .text();
            if entry.starts_with("120000 ") || entry.starts_with("160000 ") {
                return Err(AppError::new("unsafeWorkspace", 409));
            }
            let mode = if entry.starts_with("100755 ") {
                "100755"
            } else {
                "100644"
            };
            let sha = run(&["hash-object", "-w", "--stdin"], data).await?.text();
            records += &format!("{mode} {sha}\t{path}\0");
        } else {
            records += &format!("0 {ZERO}\t{path}\0");
        }
    }
    run(&["update-index", "-z", "--index-info"], records.as_bytes()).await?;
    let tree = run(&["write-tree"], b"").await?.text();
    // Git resolves file/directory collisions by dropping other index entries.
    // A masked link or .codex subtree must never disappear as a side effect.
    let paths = run(
        &[
            "diff-tree",
            "-r",
            "--no-renames",
            "--name-only",
            "-z",
            pin.commit.as_deref().unwrap_or(EMPTY_TREE),
            &tree,
        ],
        b"",
    )
    .await?;
    let reviewed: HashSet<_> = changes.iter().map(|c| c.path.as_bytes()).collect();
    if paths
        .stdout
        .split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .collect::<HashSet<_>>()
        != reviewed
    {
        return Err(AppError::new("unsafeWorkspace", 409));
    }
    let name = format!("agent/{thread}");
    let reference = format!("refs/heads/{name}");
    let old = indexed(&state).remove(&reference);
    if let Some(old) = &old {
        let previous = run(&["rev-parse", &format!("{old}^{{tree}}")], b"")
            .await?
            .text();
        if previous == tree {
            return agent_view(&dir, &state, thread, state.revision as u32, Some(old)).await;
        }
    }
    let mut args = vec!["commit-tree", &tree];
    if let Some(parent) = old.as_ref().or(pin.commit.as_ref()) {
        args.extend(["-p", parent.as_str()]);
    }
    let sha = run(&args, b"Agent changes\n").await?.text();
    let command = RefCommand {
        name: reference.clone(),
        old: old.unwrap_or_else(|| ZERO.into()),
        new: sha.clone(),
    };
    let outcome = publish(
        runtime,
        session,
        &state,
        &dir,
        &env,
        &[command],
        true,
        &scratch.path,
        true,
    )
    .await?;
    if outcome.results.get(&reference).is_none_or(Option::is_some) {
        return Err(AppError::new("conflict", 409));
    }
    agent_view(&dir, &state, thread, state.revision as u32 + 1, Some(&sha)).await
}

fn crash(runtime: &crate::http::Runtime, boundary: &str) {
    if runtime.config.development
        && std::env::var("DAR_TEST_GIT_CRASH").ok().as_deref() == Some(boundary)
    {
        std::process::exit(86);
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn publish(
    runtime: &crate::http::Runtime,
    session: &str,
    state: &GitState,
    dir: &Path,
    env: &[(&str, &str)],
    commands: &[RefCommand],
    atomic: bool,
    quarantine: &Path,
    agent: bool,
) -> Result<Outcome> {
    let before = indexed(state);
    let mut after = before.clone();
    let mut results = HashMap::new();
    let mut accepted = Vec::new();
    let mut reconcile = false;
    let mut seen = HashSet::new();
    let tips: Vec<_> = commands
        .iter()
        .filter(|c| c.new != ZERO)
        .map(|c| c.new.clone())
        .collect();
    let inspect = async {
        if tips.is_empty() {
            Ok(Vec::new())
        } else {
            batch_check(dir, env, &tips).await
        }
    };
    let (actual, objects) = tokio::try_join!(actual_refs(dir), inspect)?;
    if actual != before {
        return Err(recovery_required());
    }
    let mut types = HashMap::new();
    for line in objects {
        let mut f = line.split(' ');
        if let (Some(sha), Some(kind)) = (f.next(), f.next()) {
            types.insert(sha.to_owned(), kind.to_owned());
        }
    }
    for c in commands {
        let name = &c.name;
        if !seen.insert(name) {
            return Err(AppError::invalid());
        }
        let valid = ["refs/heads/", "refs/tags/", "refs/notes/"]
            .iter()
            .any(|s| {
                name.strip_prefix(s)
                    .is_some_and(crate::git_api::valid_ref_name)
            });
        let kind = types.get(&c.new).map(String::as_str);
        let mut error = if !valid || name.len() > 255 {
            Some("invalid ref")
        } else if name.starts_with("refs/heads/agent/") && !agent {
            Some("agent/ branches belong to Agent")
        } else if name == MAIN_REF && c.new == ZERO {
            Some("main cannot be deleted")
        } else if before.get(name).map_or(ZERO, String::as_str) != c.old {
            Some("fetch first")
        } else if c.new != ZERO
            && kind != Some("commit")
            && (name.starts_with("refs/heads/") || kind != Some("tag"))
        {
            Some("missing commit")
        } else {
            None
        };
        if error.is_none()
            && kind == Some("tag")
            && git_full(
                dir,
                &["rev-parse", "--verify", &format!("{}^{{commit}}", c.new)],
                env,
                b"",
                true,
                Duration::from_secs(30),
            )
            .await?
            .code
                != 0
        {
            error = Some("tags must point at commits");
        }
        if error.is_none()
            && c.old != ZERO
            && (c.new == ZERO
                || !name.starts_with("refs/heads/")
                || !ancestor(dir, env, &c.old, &c.new).await?)
        {
            if name == MAIN_REF {
                error = Some("non-fast-forward");
            } else {
                reconcile = true;
            }
        }
        results.insert(name.clone(), error.map(str::to_owned));
        if error.is_none() && c.old != c.new {
            if c.new == ZERO {
                after.remove(name);
            } else {
                after.insert(name.clone(), c.new.clone());
            }
            accepted.push(c.clone());
        }
    }
    if atomic && results.values().any(Option::is_some) {
        for error in results.values_mut() {
            error.get_or_insert_with(|| "atomic push failed".into());
        }
        accepted.clear();
    }
    let outcome = Outcome {
        results,
        messages: Vec::new(),
    };
    if accepted.is_empty() {
        return Ok(outcome);
    }
    let id = &state.folder_id;
    let mut ancestors = Vec::new();
    for pull in &state.pulls {
        let head = format!("refs/heads/{}", pull.head);
        let base = format!("refs/heads/{}", pull.base);
        if reconcile {
            for sha in pull
                .tips
                .iter()
                .chain(before.get(&base))
                .chain(before.get(&head))
                .filter(|s| is_sha(s))
            {
                let name = format!("refs/dar/keep/{sha}");
                if after.insert(name.clone(), sha.clone()).is_none() {
                    accepted.push(RefCommand {
                        name,
                        old: ZERO.into(),
                        new: sha.clone(),
                    });
                }
            }
        }
        if pull.open
            && before.get(&base) != after.get(&base)
            && let Some(h) = after.get(&head).or_else(|| before.get(&head))
        {
            for b in before.get(&base).into_iter().chain(after.get(&base)) {
                if ancestor(dir, env, h, b).await? {
                    ancestors.push((h.clone(), b.clone()));
                }
            }
        }
    }
    let used = if reconcile {
        reachable(dir, env, &after, None).await?
    } else {
        state
            .used
            .checked_add(reachable(dir, env, &after, Some(&before)).await?)
            .ok_or_else(recovery_required)?
    };
    let operation = crate::root::uuid();
    let op = json!({"folderId":id,"operationId":operation});
    let plan = json!({"generation":state.native_generation,"revision":state.revision as u32,
        "before":before,"after":after,"ancestors":ancestors,"used":used,"agent":agent});
    let _barrier = barrier(&runtime.root, false).await?;
    // Flush private files while SpacetimeDB persists the reservation. They
    // remain quarantined until both succeed and the pack directory is synced.
    let staging = quarantine.to_owned();
    let (reserved, packs) = tokio::join!(
        runtime.git.call(
            session,
            "nativeBegin",
            json!({"folderId":id,"operationId":operation,"plan":plan,"pulls":state.pulls}),
        ),
        tokio::task::spawn_blocking(move || flush_pack(&staging))
    );
    reserved?;
    crash(runtime, "reserved");
    let publication = async {
        install_objects(dir, quarantine, packs.map_err(|_| recovery_required())??)?;
        crash(runtime, "objects");
        runtime.git.call(session, "nativePublish", op).await?;
        crash(runtime, "authorized");
        update_refs(dir, &accepted).await?;
        crash(runtime, "refs");
        sync_refs(dir, &before, &after)?;
        crash(runtime, "durable");
        finish(&runtime.db, id, &operation, true).await?;
        crash(runtime, "complete");
        Ok::<_, AppError>(())
    }
    .await;
    if let Err(error) = publication {
        if actual_refs(dir).await.is_ok_and(|actual| actual == before) {
            finish(&runtime.db, id, &operation, false).await?;
        }
        return Err(error);
    }
    Ok(outcome)
}
