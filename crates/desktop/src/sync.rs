//! A pin has one last-common manifest. Never infer a server deletion from
//! absence in a scan. Only an explicit, revision-bound trash can remove it.
use crate::{
    api::{Api, Entry, Identity, Tree},
    load, private, random_id, save,
};
use anyhow::{Context, Result, bail, ensure};
use nix::{
    fcntl::{RenameFlags, renameat2},
    sys::inotify::{AddWatchFlags as Watch, InitFlags, Inotify},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[derive(Clone, Serialize, Deserialize)]
struct Manifest {
    identity: Identity,
    // Anchor the selection to the server ID and the actual local directory.
    folder: String,
    root: (u64, u64),
    tree: Tree,
    local: Scan,
}

#[derive(Clone, Serialize, Deserialize, PartialEq)]
struct Local {
    inode: u64,
    digest: String,
    // Old manifests have no stamp. Populate it on the next verified scan.
    #[serde(default)]
    stamp: Option<Stamp>,
}

#[derive(Clone, Copy, PartialEq, Serialize, Deserialize)]
struct Stamp {
    size: u64,
    mtime: (i64, i64),
    ctime: (i64, i64),
}

impl From<&fs::Metadata> for Stamp {
    fn from(m: &fs::Metadata) -> Self {
        Self {
            size: m.len(),
            mtime: (m.mtime(), m.mtime_nsec()),
            ctime: (m.ctime(), m.ctime_nsec()),
        }
    }
}
type Scan = BTreeMap<String, Local>;
type Listing = BTreeMap<String, Entry>;

fn relative(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty()
            && name.split('/').all(|s| !matches!(s, "" | "." | "..")
                && !s.eq_ignore_ascii_case(".git")
                && !s.contains(['\\', '\0'])
                && s.trim() == s),
        "invalid path"
    );
    Ok(())
}

fn file(path: &Path) -> Result<File> {
    ensure!(path.canonicalize()? == path, "link in managed path");
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    ensure!(
        f.metadata()?.is_file() && f.metadata()?.nlink() == 1,
        "expected an ordinary file"
    );
    Ok(f)
}

pub fn hash(mut f: File) -> Result<String> {
    let mut h = Sha256::new();
    io::copy(&mut f, &mut h)?;
    Ok(format!("{:x}", h.finalize()))
}

fn root_id(path: &Path) -> Result<(u64, u64)> {
    let meta = path.symlink_metadata().context("sync root unavailable")?;
    ensure!(
        meta.is_dir() && path.canonicalize()? == path,
        "unsafe sync root"
    );
    Ok((meta.dev(), meta.ino()))
}

fn checked(scan: &Scan, root: &Path, name: &str) -> Result<()> {
    check_local(scan.get(name).context("not scanned")?, &root.join(name))
}

fn check_local(old: &Local, path: &Path) -> Result<()> {
    ensure!(
        path.symlink_metadata()?.ino() == old.inode
            && (old.digest.is_empty() || hash(file(path)?)? == old.digest),
        "local edit during sync"
    );
    Ok(())
}

fn same_contents(a: &Scan, b: &Scan) -> bool {
    a.len() == b.len()
        && a.iter().all(|(path, item)| {
            b.get(path)
                .is_some_and(|old| old.inode == item.inode && old.digest == item.digest)
        })
}

fn scan(root: &Path, watch: &Inotify, previous: &Scan) -> Result<Scan> {
    let mut pending = vec![root.to_owned()];
    let mut result = Scan::new();
    let mut names = BTreeSet::new();
    let dev = root_id(root)?.0;
    while let Some(dir) = pending.pop() {
        ensure!(dir.canonicalize()? == dir, "link in managed path");
        ensure!(
            !dir.join(".git").try_exists()?,
            "Git checkout in synced directory"
        );
        watch.add_watch(
            dir.as_path(),
            Watch::IN_CLOSE_WRITE
                | Watch::IN_MOVE
                | Watch::IN_CREATE
                | Watch::IN_DELETE
                | Watch::IN_DELETE_SELF
                | Watch::IN_MOVE_SELF
                | Watch::IN_DONT_FOLLOW
                | Watch::IN_ONLYDIR,
        )?;
        for child in fs::read_dir(dir)? {
            let path = child?.path();
            let name = path
                .strip_prefix(root)?
                .to_str()
                .context("invalid filename")?
                .to_string();
            relative(&name)?;
            ensure!(names.insert(name.to_lowercase()), "case collision: {name}");
            let meta = path.symlink_metadata()?;
            ensure!(
                meta.dev() == dev && (meta.is_file() || meta.is_dir()),
                "unsafe local file: {name}"
            );
            let stamp = meta.is_file().then(|| Stamp::from(&meta));
            let digest = if meta.is_dir() {
                if path.join(".git").try_exists()? {
                    continue;
                }
                pending.push(path);
                String::new()
            } else if let Some(old) = previous
                .get(&name)
                .filter(|old| meta.nlink() == 1 && old.inode == meta.ino() && old.stamp == stamp)
            {
                old.digest.clone()
            } else {
                let digest = hash(file(&path)?)?;
                let after = path.symlink_metadata()?;
                ensure!(
                    after.ino() == meta.ino() && Some(Stamp::from(&after)) == stamp,
                    "local edit during scan"
                );
                digest
            };
            result.insert(
                name,
                Local {
                    inode: meta.ino(),
                    digest,
                    stamp,
                },
            );
        }
    }
    Ok(result)
}

fn listing(tree: &Tree, id: &str) -> Result<Listing> {
    let prefix = if id.is_empty() {
        String::new()
    } else {
        format!(
            "{}/",
            tree.path(id).context("pinned folder no longer available")?
        )
    };
    let mut result = Listing::new();
    for e in tree.entries.values() {
        if let Some(path) = tree.path(&e.id)?.strip_prefix(&prefix) {
            relative(path)?;
            ensure!(
                result.insert(path.into(), e.clone()).is_none(),
                "duplicate path"
            );
        }
    }
    Ok(result)
}

fn rename(from: &Path, to: &Path, exchange: bool) -> Result<()> {
    let a = from.parent().unwrap();
    let b = to.parent().unwrap();
    ensure!(
        a.canonicalize()? == a && b.canonicalize()? == b,
        "unsafe directory"
    );
    let (src, dst) = (File::open(a)?, File::open(b)?);
    renameat2(
        &src,
        from.file_name().unwrap(),
        &dst,
        to.file_name().unwrap(),
        if exchange {
            RenameFlags::RENAME_EXCHANGE
        } else {
            RenameFlags::RENAME_NOREPLACE
        },
    )?;
    src.sync_all()?;
    dst.sync_all()?;
    Ok(())
}

pub fn stage(state: &Path) -> Result<(PathBuf, File)> {
    let path = state.join(format!("stage-{}", random_id()));
    let f = OpenOptions::new()
        .create_new(true)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(&path)?;
    Ok((path, f))
}

pub fn download(api: &Api, e: &Entry, mut out: &File) -> Result<()> {
    if let Some(mut fd) = api.local(e)? {
        io::copy(&mut fd, &mut out)?;
    } else {
        api.body(e, None)?.copy_to(&mut out)?;
    }
    out.sync_all()?;
    Ok(())
}

fn install(api: &Api, state: &Path, e: &Entry, target: &Path, old: Option<&Local>) -> Result<()> {
    let (tmp, out) = stage(state)?;
    download(api, e, &out)?;
    ensure!(hash(file(&tmp)?)? == e.blob_id, "corrupt download");
    api.check(e)?;
    rename(&tmp, target, old.is_some())?;
    if let Some(old) = old {
        // RENAME_EXCHANGE keeps a racing editor's bytes recoverable.
        if hash(file(&tmp)?)? != old.digest {
            rename(&tmp, target, true)?;
            bail!("local edit during replacement");
        }
        fs::remove_file(tmp)?;
    }
    Ok(())
}

fn parent(path: &str, folder: &str, files: &Listing) -> Result<String> {
    match path.rsplit_once('/') {
        None => Ok(folder.into()),
        Some((dir, _)) => Ok(files
            .get(dir)
            .filter(|e| e.folder())
            .context("missing destination folder")?
            .id
            .clone()),
    }
}

fn mkdir(api: &Api, tree: &Tree, parent_id: &str, name: &str) -> Result<Entry> {
    let id = random_id();
    api.write(
        json!({
            "action":"mkdir","id":id,"name":name,"parentId":parent_id,
            "revision":0,"epoch":tree.epoch()?,"retryId":random_id()
        }),
        None,
    )?;
    Ok(Entry {
        id,
        parent_id: parent_id.into(),
        name: name.into(),
        kind: "folder".into(),
        revision: 1,
        ..Default::default()
    })
}

fn notes_path(api: &Api) -> Result<String> {
    let profile = api.call("profile", json!({}))?;
    let path = profile["notesFolder"]
        .as_str()
        .context("Notes folder unavailable")?;
    relative(path)?;
    Ok(path.to_owned())
}

fn ensure_notes(api: &Api, tree: &mut Tree, path: &str) -> Result<()> {
    relative(path)?;
    if tree.find(path).is_some_and(Entry::folder) {
        return Ok(());
    }
    let mut parent = String::new();
    for name in path.split('/') {
        if let Some(e) = tree
            .entries
            .values()
            .find(|e| e.parent_id == parent && e.name == name)
        {
            ensure!(e.folder(), "expected a folder");
            parent = e.id.clone();
        } else {
            parent = mkdir(api, tree, &parent, name)?.id;
        }
    }
    *tree = tree.refresh(api)?;
    Ok(())
}

pub fn media(name: &str) -> &'static str {
    match name
        .rsplit('.')
        .next()
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "md" | "markdown" => "text/markdown",
        "txt" => "text/plain",
        "pdf" => "application/pdf",
        "epub" => "application/epub+zip",
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "mp4" => "video/mp4",
        _ => "application/octet-stream",
    }
}

pub fn put(
    api: &Api,
    tree: &Tree,
    e: &Entry,
    path: &Path,
    digest: &str,
    retry: &str,
) -> Result<Value> {
    let f = file(path)?;
    api.write(json!({"action":"put","epoch":tree.epoch()?,"retryId":retry,"id":e.id,"revision":e.revision,
        "name":e.name,"parentId":e.parent_id,"mediaType":e.media_type,"size":f.metadata()?.len(),"blobId":digest}),Some(f))
}

fn conflict(root: &Path, path: &str) -> Result<()> {
    let old = root.join(path);
    let new = old.with_file_name(format!(
        "conflict-{}-{}",
        &random_id()[..8],
        old.file_name().unwrap().to_string_lossy()
    ));
    rename(&old, &new, false)
}

struct Pass<'a> {
    api: &'a Api,
    state: &'a Path,
    root: &'a Path,
    old: &'a Manifest,
    watch: &'a Inotify,
}

impl Pass<'_> {
    fn run(&self, confirm: Option<&str>, review: bool) -> Result<Manifest> {
        let Self {
            api,
            state,
            root,
            old,
            watch,
        } = *self;
        ensure!(
            root_id(root)? == old.root && old.identity == api.profile.identity,
            "sync root or account changed"
        );
        let mut local = scan(root, watch, &old.local)?;
        let mut tree = old.tree.refresh(api)?;
        if confirm.is_none() && tree.cursor == old.tree.cursor && local == old.local {
            return Ok(old.clone());
        }
        let mut remote = listing(&tree, &old.folder)?;
        let base = if old.tree.cursor.is_empty() {
            Listing::new()
        } else {
            listing(&old.tree, &old.folder)?
        };
        let by_id = |list: &Listing| {
            list.iter()
                .map(|(p, e)| (e.id.clone(), p.clone()))
                .collect::<BTreeMap<_, _>>()
        };
        let paths = by_id(&remote);
        let mut folded = BTreeMap::new();
        for name in remote.keys().chain(local.keys()) {
            if let Some(other) = folded.insert(name.to_lowercase(), name) {
                ensure!(name == other, "case collision: {name}");
            }
        }
        let mut missing = vec![];
        let mut moves = BTreeMap::new();
        for (path, e) in &base {
            if !paths.contains_key(&e.id) {
                ensure!(
                    tree.deleted.contains(&e.id) || review,
                    "visibility or storage changed for {path}. Review the pin, then reconcile to preserve missing items outside sync"
                );
                continue;
            }
            if local.contains_key(path) {
                continue;
            }
            let current = &paths[&e.id];
            if current != path && local.contains_key(current) {
                continue;
            }
            let candidates: Vec<_> = local
                .iter()
                .filter(|(name, l)| {
                    !base.contains_key(*name)
                        && (old.local.get(path).is_some_and(|before| {
                            before.inode == l.inode
                                && before.digest.is_empty() == l.digest.is_empty()
                        }) || (!e.folder() && l.digest == e.blob_id))
                })
                .map(|(p, _)| p.clone())
                .collect();
            ensure!(candidates.len() <= 1, "ambiguous rename of {path}");
            if let Some(next) = candidates.first() {
                ensure!(
                    current == path
                        && !remote.contains_key(next)
                        && !moves.values().any(|v| v == next),
                    "ambiguous move of {path}"
                );
                moves.insert(path.clone(), next.clone());
            } else {
                missing.push(path.clone());
            }
        }
        // Missing files need a separate, named decision. Never turn an
        // unavailable directory, a partial walk or an editor temp gap into trash.
        if let Some(name) = confirm {
            ensure!(missing.iter().any(|p| p == name), "no matching deletion");
            let e = &base[name];
            ensure!(
                paths[&e.id] == name
                    && remote[name].revision == e.revision
                    && !root.join(name).try_exists()?,
                "remote edit raced deletion"
            );
            api.write(json!({"action":"trash","id":e.id,"revision":e.revision,"epoch":tree.epoch()?,"retryId":random_id()}),None)?;
            // A named deletion never consents to publishing other edits.
            // Leave the cursor in place for the next complete pass.
            let mut confirmed = old.clone();
            confirmed.local.remove(name);
            confirmed.tree.entries.remove(&e.id);
            return Ok(confirmed);
        }
        if let Some(name) = missing.first() {
            bail!("confirm deletion of {name} or restore it");
        }
        let mut moved = Vec::<String>::new();
        for (path, next) in &moves {
            if let Some(p) = moved.iter().find(|p| path.starts_with(&format!("{p}/"))) {
                ensure!(
                    *next == format!("{}{}", moves[p], &path[p.len()..]),
                    "ambiguous nested move of {path}"
                );
                continue;
            }
            // A move into a brand new directory must keep the document ID.
            for dir in Path::new(next)
                .ancestors()
                .skip(1)
                .filter_map(Path::to_str)
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
            {
                if !remote.contains_key(dir) {
                    ensure!(
                        local.get(dir).is_some_and(|l| l.digest.is_empty())
                            && !moves.values().any(|n| n == dir),
                        "ambiguous destination"
                    );
                    checked(&local, root, dir)?;
                    let entry = mkdir(
                        api,
                        &tree,
                        &parent(dir, &old.folder, &remote)?,
                        dir.rsplit('/').next().unwrap(),
                    )?;
                    remote.insert(dir.into(), entry);
                }
            }
            let e = &base[path];
            let parent = parent(next, &old.folder, &remote)?;
            api.write(json!({"action":"move","id":e.id,"revision":e.revision,"name":next.rsplit('/').next(),"parentId":parent,"epoch":tree.epoch()?,"retryId":random_id()}),None)?;
            moved.push(path.clone());
        }
        if !moves.is_empty() {
            tree = tree.refresh(api)?;
            remote = listing(&tree, &old.folder)?;
        }
        let paths = by_id(&remote);
        // A parent rename carries descendants to new physical paths, including
        // children independently moved or trashed in the same journal batch.
        let mut carried = BTreeMap::<String, String>::new();
        let mut removed = Vec::new();
        let mut relocated = false;
        for (path, e) in &base {
            let here = carried
                .get(&e.parent_id)
                .map_or_else(|| path.clone(), |dir| format!("{dir}/{}", e.name));
            let Some(next) = paths.get(&e.id) else {
                if e.folder() {
                    carried.insert(e.id.clone(), here.clone());
                }
                removed.push((here, e));
                continue;
            };
            if next != &here && local.contains_key(path) {
                ensure!(!root.join(next).try_exists()?, "move target in use");
                check_local(&local[path], &root.join(&here))?;
                let dir = root.join(next);
                let dir = dir.parent().unwrap();
                if !dir.try_exists()? {
                    private(dir)?;
                }
                rename(&root.join(&here), &root.join(next), false)?;
                relocated = true;
            }
            if e.folder() {
                carried.insert(e.id.clone(), next.clone());
            }
        }
        if relocated {
            local = scan(root, watch, &local)?;
        }
        // A reset can lose tombstones. Only explicit reconciliation can
        // retire those IDs. Preserve entire subtrees, including local edits.
        let recovery = state.join(format!("recovered-{}", random_id()));
        for (path, e) in &removed {
            if tree.deleted.contains(&e.id) || !root.join(path).try_exists()? {
                continue;
            }
            ensure!(review, "unconfirmed remote deletion of {path}");
            checked(&local, root, path)?;
            let saved = recovery.join(path);
            private(saved.parent().unwrap())?;
            rename(&root.join(path), &saved, false)?;
        }
        if recovery.try_exists()? {
            local = scan(root, watch, &local)?;
        }
        // Only journal tombstones remove clean local copies. Keep the old bytes
        // outside sync and retain edits racing a remote trash as conflict files.
        for (path, e) in removed.into_iter().rev() {
            if !tree.deleted.contains(&e.id) {
                continue;
            }
            let Some(here) = local.get(&path) else {
                continue;
            };
            checked(&local, root, &path)?;
            if e.folder() {
                ensure!(
                    fs::read_dir(root.join(&path))?.next().is_none(),
                    "edited directory trashed remotely"
                );
            }
            if e.blob_id != here.digest {
                conflict(root, &path)?;
            } else {
                rename(
                    &root.join(&path),
                    &state.join(format!("trash-{}", random_id())),
                    false,
                )?;
            }
            local.remove(&path);
        }

        let before = by_id(&base);
        for (path, e) in &remote {
            let target = root.join(path);
            let here = local.get(path);
            if e.folder() {
                if let Some(h) = here {
                    ensure!(h.digest.is_empty(), "folder conflicts with a file");
                } else {
                    fs::DirBuilder::new().mode(0o700).create(&target)?;
                }
                continue;
            }
            let was = before.get(&e.id).and_then(|p| base.get(p));
            if let Some(h) = here {
                ensure!(!h.digest.is_empty(), "file conflicts with a folder");
                if h.digest == e.blob_id {
                    continue;
                }
                checked(&local, root, path)?;
                if was.is_some_and(|w| w.blob_id == e.blob_id) {
                    put(api, &tree, e, &target, &h.digest, &random_id())?;
                    continue;
                }
                if was.is_none_or(|w| w.blob_id != h.digest) {
                    conflict(root, path)?;
                    install(api, state, e, &target, None)?;
                    continue;
                }
            }
            install(api, state, e, &target, here)?;
        }
        local = scan(root, watch, &local)?;
        for (path, h) in &local {
            if remote.contains_key(path) {
                continue;
            }
            let name = path.rsplit('/').next().unwrap();
            let parent_id = parent(path, &old.folder, &remote)?;
            if h.digest.is_empty() {
                remote.insert(path.clone(), mkdir(api, &tree, &parent_id, name)?);
                continue;
            }
            let e = Entry {
                id: random_id(),
                name: name.into(),
                parent_id,
                media_type: media(name).into(),
                kind: "file".into(),
                ..Default::default()
            };
            put(api, &tree, &e, &root.join(path), &h.digest, &random_id())?;
            remote.insert(path.clone(), e);
        }
        let mut final_tree = tree.refresh(api)?;
        let final_files = listing(&final_tree, &old.folder)?;
        let verified = scan(root, watch, &local)?;
        ensure!(
            root_id(root)? == old.root
                && verified.len() == final_files.len()
                && final_files
                    .iter()
                    .all(|(name, e)| verified.get(name).is_some_and(|l| e.blob_id == l.digest)),
            "concurrent changes, reconcile again"
        );
        final_tree.deleted.clear();
        Ok(Manifest {
            identity: old.identity.clone(),
            folder: old.folder.clone(),
            root: old.root,
            tree: final_tree,
            local: verified,
        })
    }
}

pub struct Pins {
    state: PathBuf,
    root: PathBuf,
    watch: Inotify,
    next: Instant,
    pub paused: Option<String>,
    names: BTreeSet<String>,
}

impl Pins {
    pub fn open(state: &Path, dar: &Path) -> Result<Self> {
        let index = state.join("pins.json");
        let names: BTreeSet<String> = if index.try_exists()? {
            load(&index)?
        } else {
            BTreeSet::new()
        };
        for name in &names {
            relative(name)?;
        }
        Ok(Self {
            state: state.into(),
            root: dar.join("Synced"),
            watch: Inotify::init(InitFlags::IN_CLOEXEC | InitFlags::IN_NONBLOCK)?,
            next: Instant::now(),
            paused: (!names.is_empty()).then(|| "service restarted".into()),
            names,
        })
    }
    pub fn disconnect(&mut self) {
        if !self.names.is_empty() {
            self.paused = Some("reconnected, review external changes".into());
        }
    }
    pub fn resume(&mut self, api: &Api) -> Result<()> {
        for name in &self.names {
            let old: Manifest =
                load(&self.manifest(name)).context("missing or damaged manifest")?;
            let root = self.directory(name);
            ensure!(
                old.identity == api.profile.identity && root_id(&root)? == old.root,
                "sync root or account changed"
            );
            ensure!(
                same_contents(&scan(&root, &self.watch, &old.local)?, &old.local),
                "review external edits before reconciliation"
            );
        }
        self.paused = None;
        self.next = Instant::now();
        Ok(())
    }
    pub fn due(&mut self) -> bool {
        if self.names.is_empty() || self.paused.is_some() {
            return false;
        }
        if self.watch.read_events().is_ok() {
            self.next = Instant::now() + Duration::from_millis(700);
        }
        Instant::now() >= self.next
    }

    fn manifest(&self, name: &str) -> PathBuf {
        self.state
            .join(format!("pin-{:x}.json", Sha256::digest(name)))
    }
    fn directory(&self, name: &str) -> PathBuf {
        if name == "--all" {
            self.root.clone()
        } else {
            self.root.join(name)
        }
    }
    fn add(&mut self, api: &Api, name: &str) -> Result<()> {
        relative(name)?;
        ensure!(
            !self.names.iter().any(|n| name == "--all"
                || n == "--all"
                || Path::new(n).starts_with(name)
                || Path::new(name).starts_with(n)),
            "already synced or overlapping pin"
        );
        let mut tree = Tree::default().refresh(api)?;
        let folder = if name == "--all" {
            String::new()
        } else {
            if tree.find(name).is_none() && name == notes_path(api)? {
                ensure_notes(api, &mut tree, name)?;
            }
            tree.find(name)
                .filter(|e| e.folder())
                .context("no eligible folder")?
                .id
                .clone()
        };
        private(self.root.parent().unwrap())?;
        private(&self.root)?;
        let root = self.directory(name);
        private(&root)?;
        let manifest = self.manifest(name);
        if manifest.try_exists()? {
            let old: Manifest = load(&manifest)?;
            ensure!(
                old.folder == folder
                    && old.root == root_id(&root)?
                    && old.identity == api.profile.identity,
                "different pin, preserve existing directory"
            );
        } else {
            ensure!(
                fs::read_dir(&root)?.next().is_none(),
                "no manifest for existing local files"
            );
            save(
                &manifest,
                &Manifest {
                    identity: api.profile.identity.clone(),
                    folder,
                    root: root_id(&root)?,
                    tree: Tree::default(),
                    local: Scan::new(),
                },
            )?;
        }
        self.names.insert(name.into());
        save(&self.state.join("pins.json"), &self.names)
    }

    pub fn run(&mut self, api: &Api, cmd: &str, args: &[String]) -> Result<Value> {
        let name = || {
            args.first()
                .map(String::as_str)
                .context("expected folder or --all")
        };
        match cmd {
            "pin" => self.add(api, name()?)?,
            "unpin" => {
                ensure!(self.names.remove(name()?), "not pinned");
                save(&self.state.join("pins.json"), &self.names)?;
                if self.names.is_empty() {
                    self.paused = None;
                }
                return Ok(json!({"preserved":self.directory(name()?)}));
            }
            "reconcile" => self.paused = None,
            "trash" => {
                ensure!(
                    self.names.contains(name()?) && args.len() == 2,
                    "trash needs a pin and a relative file"
                );
            }
            "sync" => {}
            _ => bail!("unknown sync command"),
        }
        if let Some(reason) = &self.paused
            && cmd != "trash"
        {
            bail!("sync paused, reconcile after review: {reason}");
        }
        let result = self.reconcile(api, (cmd == "trash").then_some(args), cmd == "reconcile");
        if let Err(e) = &result {
            self.paused = Some(format!("{e:#}"));
        } else if cmd == "trash" {
            if let Err(e) = self.resume(api) {
                self.paused = Some(format!("{e:#}"));
            }
        } else {
            self.paused = None;
        }
        result
    }

    fn reconcile(&mut self, api: &Api, trash: Option<&[String]>, review: bool) -> Result<Value> {
        let watch = Inotify::init(InitFlags::IN_CLOEXEC | InitFlags::IN_NONBLOCK)?;
        let mut count = 0;
        for name in &self.names {
            if trash.is_some_and(|args| args[0] != *name) {
                continue;
            }
            let path = self.manifest(name);
            let old: Manifest = load(&path).context("missing or damaged manifest")?;
            let root = self.directory(name);
            let next = Pass {
                api,
                state: &self.state,
                root: &root,
                old: &old,
                watch: &watch,
            }
            .run(trash.map(|args| args[1].as_str()), review)?;
            count += next.local.len();
            if next.tree.cursor != old.tree.cursor || next.local != old.local {
                save(&path, &next)?;
            }
        }
        self.watch = watch;
        self.next = Instant::now() + Duration::from_secs(15);
        Ok(json!({"pins":self.names,"entries":count}))
    }

    pub fn notes(&mut self, api: &Api, args: &[String], input: &str) -> Result<Value> {
        let arg = |n: usize| {
            args.get(n)
                .map(String::as_str)
                .context("expected note and base revision")
        };
        let op = arg(0)?;
        let library = notes_path(api)?;
        if !self
            .names
            .iter()
            .any(|p| p == "--all" || Path::new(&library).starts_with(p))
        {
            self.run(api, "pin", std::slice::from_ref(&library))?;
        }
        let mut tree = Tree::default().refresh(api)?;
        ensure_notes(api, &mut tree, &library)?;
        self.run(api, "sync", &[])?;
        tree = tree.refresh(api)?;
        let folder = &tree.find(&library).context("Notes unavailable")?.id;
        let is_note = |path: &str| {
            let name = path.rsplit('/').next().unwrap().to_lowercase();
            !name.starts_with('.') && (name.ends_with(".md") || name.ends_with(".markdown"))
        };
        let notes = listing(&tree, folder)?
            .into_iter()
            .filter(|(p, e)| !e.folder() && is_note(p))
            .collect::<Listing>();
        if op == "list" {
            return Ok(json!(notes));
        }
        let name = arg(1)?;
        relative(name)?;
        ensure!(is_note(name), "expected Markdown");
        let path = self.root.join(&library).join(name);
        if op == "save" {
            let rev = arg(2)?.parse::<u32>()?;
            let mut entry = notes.get(name).cloned().unwrap_or_default();
            ensure!(entry.revision == rev, "stale note");
            if rev == 0 {
                entry.id = random_id();
                entry.name = name.rsplit('/').next().unwrap().into();
                entry.parent_id = parent(name, folder, &listing(&tree, folder)?)?;
                entry.media_type = "text/markdown".into();
            }
            let (tmp, mut f) = stage(&self.state)?;
            f.write_all(input.as_bytes())?;
            f.sync_all()?;
            let digest = format!("{:x}", Sha256::digest(input));
            let saved = put(api, &tree, &entry, &tmp, &digest, &random_id())
                .with_context(|| format!("unsaved draft at {}", tmp.display()))?;
            fs::remove_file(tmp)?;
            self.run(api, "sync", &[])?;
            return Ok(saved);
        }
        ensure!(op == "read", "expected notes list, read or save");
        let e = notes.get(name).context("no such note")?;
        api.check(e)?;
        let body = io::read_to_string(file(&path)?)?;
        ensure!(
            format!("{:x}", Sha256::digest(&body)) == e.blob_id,
            "local edit in progress"
        );
        let facts = dar_notes::facts(&body);
        let vault = dar_notes::Vault::new(notes.keys().cloned());
        let links = facts
            .links
            .iter()
            .filter_map(|l| vault.resolve(name, l).map(|i| &vault.paths()[i]))
            .collect::<Vec<_>>();
        Ok(json!({"id":e.id,"revision":e.revision,"text":body,"tags":facts.tags,"links":links}))
    }
}
