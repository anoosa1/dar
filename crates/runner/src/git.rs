//! Git for threads: worktrees, the state before and after a turn, changes, and publishing.
//!
//! A workspace can hold submodules, so everything works on a list of repositories. The user's
//! own index is never touched: states are written with an index of their own.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use dar_agent_protocol::{
    Change, ChangeScope, Changed, FileEdit, GitAction, MAX_ENTRY_BYTES, Workspace, head,
};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;

use crate::dialect::file_edit;
use crate::state::{Result, fail, failure, uuid};

const TIMEOUT: Duration = Duration::from_secs(90);
/// Larger untracked files are not saved with a turn's state.
const MAX_SAVED: u64 = 20 * 1024 * 1024;
const MAX_REPOSITORIES: usize = 60;
/// Turns of a thread whose states are kept.
const KEPT_TURNS: usize = 50;

#[derive(Clone)]
pub struct Git {
    pub environment: Arc<BTreeMap<OsString, OsString>>,
}

/// A repository in a workspace; `path` is where, relative to it, and empty for the first.
#[derive(Clone, Debug, PartialEq)]
struct Repository {
    path: String,
    folder: PathBuf,
}

impl Repository {
    fn inside(&self, path: &str) -> String {
        if self.path.is_empty() {
            path.to_owned()
        } else {
            format!("{}/{path}", self.path)
        }
    }
}

impl Git {
    async fn bytes(
        &self,
        folder: &Path,
        args: &[&str],
        index: Option<&Path>,
        input: Option<Vec<u8>>,
    ) -> Result<Vec<u8>> {
        self.within(TIMEOUT, folder, args, index, input).await
    }

    async fn within(
        &self,
        limit: Duration,
        folder: &Path,
        args: &[&str],
        index: Option<&Path>,
        input: Option<Vec<u8>>,
    ) -> Result<Vec<u8>> {
        let mut command = tokio::process::Command::new("git");
        command
            .args(["-c", "core.quotepath=off", "-c", "color.ui=never"])
            .args(args)
            .current_dir(folder)
            .env_clear()
            .envs(self.environment.iter())
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(index) = index {
            command.env("GIT_INDEX_FILE", index);
        }
        let mut child = command
            .spawn()
            .map_err(|e| failure("gitFailed", format!("Git could not start: {e}")))?;
        let stdin = child.stdin.take();
        let feed = async move {
            if let (Some(mut stdin), Some(input)) = (stdin, input) {
                let _ = stdin.write_all(&input).await;
            }
        };
        let run = async { tokio::join!(feed, child.wait_with_output()).1 };
        let output = tokio::time::timeout(limit, run)
            .await
            .map_err(|_| failure("gitFailed", "Git took too long."))?
            .map_err(|e| failure("gitFailed", e.to_string()))?;
        if output.status.success() {
            Ok(output.stdout)
        } else {
            let mut message = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            if message.is_empty() {
                message = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            }
            fail("gitFailed", head(&message, 3000))
        }
    }

    pub async fn run(&self, folder: &Path, args: &[&str]) -> Result<String> {
        let bytes = self.bytes(folder, args, None, None).await?;
        Ok(String::from_utf8_lossy(&bytes).trim_end().to_owned())
    }

    /// Runs what downloads a whole repository.
    pub async fn download(&self, folder: &Path, args: &[&str]) -> Result<()> {
        let limit = Duration::from_secs(30 * 60);
        self.within(limit, folder, args, None, None).await?;
        Ok(())
    }

    /// Brings a clone of a repository in Dar up to date before a new thread works on it.
    /// Answers the commit to start from when the checked out files are behind.
    pub async fn renew(&self, project: &Path) -> Option<String> {
        self.run(project, &["config", "--get", crate::clone::MARK])
            .await
            .ok()?;
        self.run(project, &["fetch", "-q", "origin"]).await.ok()?;
        // Commits that are only here stay where they are.
        self.run(
            project,
            &["merge-base", "--is-ancestor", "HEAD", "@{upstream}"],
        )
        .await
        .ok()?;
        let newest = self.run(project, &["rev-parse", "@{upstream}"]).await;
        newest.ok()
    }

    /// The same for a thread that works in the clone itself: only when nothing there changed.
    pub async fn renew_files(&self, project: &Path) {
        let clean = self.run(project, &["status", "--porcelain"]).await;
        if clean.is_ok_and(|s| s.is_empty())
            && let Some(newest) = self.renew(project).await
        {
            let _ = self
                .run(project, &["merge", "-q", "--ff-only", &newest])
                .await;
        }
    }

    /// The top folder of the repository a folder is in.
    pub async fn top(&self, folder: &Path) -> Option<PathBuf> {
        let top = self.run(folder, &["rev-parse", "--show-toplevel"]).await;
        top.ok().filter(|t| !t.is_empty()).map(PathBuf::from)
    }

    async fn repositories(&self, work: &Path) -> Vec<Repository> {
        let mut found: Vec<Repository> = Vec::new();
        let mut open = Vec::new();
        if self.top(work).await.is_some() {
            open.push(Repository {
                path: String::new(),
                folder: work.to_owned(),
            });
        }
        while let Some(repository) = open.pop() {
            let listed = self
                .bytes(&repository.folder, &["ls-files", "-s", "-z"], None, None)
                .await
                .unwrap_or_default();
            for line in listed.split(|b| *b == 0) {
                if let Some(rest) = line.strip_prefix(b"160000 ")
                    && let Some(at) = rest.iter().position(|b| *b == b'\t')
                {
                    let path = String::from_utf8_lossy(&rest[at + 1..]).into_owned();
                    let folder = repository.folder.join(&path);
                    if folder.join(".git").exists() && found.len() + open.len() < MAX_REPOSITORIES {
                        open.push(Repository {
                            path: repository.inside(&path),
                            folder,
                        });
                    }
                }
            }
            found.push(repository);
        }
        found.sort_by(|a, b| a.path.cmp(&b.path));
        found
    }

    /// Files Git knows or would add, in every repository.
    pub async fn files(&self, work: &Path) -> Vec<String> {
        let mut files = Vec::new();
        for repository in self.repositories(work).await {
            let args = ["ls-files", "-c", "-o", "--exclude-standard", "-z"];
            let out = self.bytes(&repository.folder, &args, None, None).await;
            for path in out.unwrap_or_default().split(|b| *b == 0) {
                if !path.is_empty() {
                    files.push(repository.inside(&String::from_utf8_lossy(path)));
                }
            }
        }
        files.sort();
        files.dedup();
        files
    }

    /// Git's own folders when they are outside the workspace, for the sandbox.
    pub async fn outside(&self, work: &Path) -> Vec<PathBuf> {
        let mut folders = Vec::new();
        for repository in self.repositories(work).await {
            let args = [
                "rev-parse",
                "--path-format=absolute",
                "--git-dir",
                "--git-common-dir",
            ];
            let printed = self.run(&repository.folder, &args).await;
            for line in printed.unwrap_or_default().lines() {
                let folder = PathBuf::from(line);
                if !folder.starts_with(work) && !folders.contains(&folder) {
                    folders.push(folder);
                }
            }
        }
        folders
    }

    /// Creates the worktree of a new thread, with its submodules.
    pub async fn add_worktree(
        &self,
        project: &Path,
        root: &Path,
        thread_id: &str,
        workspace: &Workspace,
    ) -> Result<Workspace> {
        let Some(top) = self.top(project).await else {
            return fail("notGit", "This folder is not a Git repository.");
        };
        let name = top.file_name().unwrap_or_default().to_string_lossy();
        let short = &thread_id[..8];
        let path = root.join(format!("{name}-{short}"));
        crate::state::private_folder(root)
            .map_err(|e| failure("notWritable", format!("{}: {e}", root.display())))?;
        let branch = match &workspace.branch {
            None => format!("dar/{short}"),
            Some(name) => {
                let args = ["check-ref-format", "--branch", name];
                if name.starts_with('-') || self.run(project, &args).await.is_err() {
                    return fail(
                        "invalidInput",
                        format!("{name} cannot be the name of a branch."),
                    );
                }
                name.clone()
            }
        };
        let target = path.to_string_lossy().into_owned();
        let newest = match &workspace.base {
            None => self.renew(project).await,
            Some(_) => None,
        };
        let base = workspace.base.as_deref().or(newest.as_deref());
        let base = base.unwrap_or("HEAD");
        if base.starts_with('-') {
            return fail("invalidInput", "This is not a branch.");
        }
        let args = ["worktree", "add", "-b", &branch, &target, base];
        self.run(&top, &args).await?;
        // A submodule becomes a worktree of the one here, so nothing is downloaded.
        let mut open = vec![(top.clone(), path.clone())];
        while let Some((from, to)) = open.pop() {
            let listed = self.run(&to, &["ls-files", "-s"]).await.unwrap_or_default();
            for line in listed.lines() {
                let Some((meta, sub)) = line.split_once('\t') else {
                    continue;
                };
                let mut meta = meta.split(' ');
                let (Some("160000"), Some(commit)) = (meta.next(), meta.next()) else {
                    continue;
                };
                let source = from.join(sub);
                let there = to.join(sub);
                if !source.join(".git").exists() {
                    continue;
                }
                let place = there.to_string_lossy();
                let args = ["worktree", "add", "--detach", "--force", &place, commit];
                if self.run(&source, &args).await.is_ok() {
                    open.push((source, there));
                }
            }
        }
        // The project may be a folder inside the repository.
        let inside = project.strip_prefix(&top).unwrap_or(Path::new(""));
        Ok(Workspace {
            path: Some(path.join(inside).to_string_lossy().into_owned()),
            branch: Some(branch),
            ..workspace.clone()
        })
    }

    /// Removes a thread's worktree. Its branch stays when it has commits of its own.
    pub async fn remove_worktree(&self, project: &Path, path: &Path, branch: Option<&str>) {
        let mut repositories = self.repositories(path).await;
        repositories.reverse();
        for repository in repositories {
            let folder = repository.folder.to_string_lossy().into_owned();
            let common = self
                .run(
                    &repository.folder,
                    &["rev-parse", "--path-format=absolute", "--git-common-dir"],
                )
                .await;
            if let Ok(common) = common {
                let args = ["worktree", "remove", "--force", "--force", &folder];
                let _ = self.run(Path::new(&common), &args).await;
            }
        }
        if let Some(branch) = branch {
            let _ = self.run(project, &["branch", "-d", "--", branch]).await;
        }
    }

    /// Writes the present files of a repository as a tree, without touching its index.
    async fn tree(&self, repository: &Repository) -> Result<String> {
        let folder = &repository.folder;
        let own = self
            .run(
                folder,
                &["rev-parse", "--path-format=absolute", "--git-path", "index"],
            )
            .await?;
        let index = std::env::temp_dir().join(format!("dar-index-{}", uuid()));
        // Starting from the real index saves reading every file again.
        if let Err(e) = copy_index(Path::new(&own), &index)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return fail("gitFailed", e.to_string());
        }
        let result = async {
            let untracked = self
                .bytes(
                    folder,
                    &["ls-files", "-o", "-z", "--exclude-standard"],
                    None,
                    None,
                )
                .await?;
            let mut large = Vec::new();
            for path in untracked.split(|b| *b == 0).filter(|p| !p.is_empty()) {
                use std::os::unix::ffi::OsStrExt;
                let file = folder.join(std::ffi::OsStr::from_bytes(path));
                let size = std::fs::symlink_metadata(file).map_or(0, |m| m.len());
                if size > MAX_SAVED {
                    large.extend_from_slice(b":(exclude,top,literal)");
                    large.extend_from_slice(path);
                    large.push(0);
                }
            }
            let mut paths = b":/\0".to_vec();
            paths.extend(large);
            let args = [
                "add",
                "-A",
                "--ignore-errors",
                "--pathspec-from-file=-",
                "--pathspec-file-nul",
            ];
            self.bytes(folder, &args, Some(&index), Some(paths)).await?;
            let tree = self
                .bytes(folder, &["write-tree"], Some(&index), None)
                .await?;
            Ok(String::from_utf8_lossy(&tree).trim().to_owned())
        }
        .await;
        let _ = tokio::fs::remove_file(&index).await;
        let _ = tokio::fs::remove_file(index.with_extension("lock")).await;
        result
    }

    fn mark(thread_id: &str, turn_id: &str, when: &str) -> String {
        format!("refs/dar/turns/{thread_id}/{turn_id}/{when}")
    }

    async fn save(&self, repository: &Repository, reference: &str) -> Result<()> {
        let tree = self.tree(repository).await?;
        let commit = self
            .bytes(
                &repository.folder,
                &[
                    "-c",
                    "user.name=Dar",
                    "-c",
                    "user.email=dar@localhost",
                    "-c",
                    "commit.gpgsign=false",
                    "commit-tree",
                    &tree,
                    "-m",
                    "Dar: state of a turn",
                ],
                None,
                None,
            )
            .await?;
        let commit = String::from_utf8_lossy(&commit).trim().to_owned();
        self.run(&repository.folder, &["update-ref", reference, &commit])
            .await
            .map(|_| ())
    }

    /// Remembers the workspace as it is before a turn. False when there is nothing to save in.
    pub async fn before(&self, work: &Path, thread_id: &str, turn_id: &str) -> bool {
        let repositories = self.repositories(work).await;
        for repository in &repositories {
            let reference = Self::mark(thread_id, turn_id, "before");
            if self.save(repository, &reference).await.is_err() {
                return false;
            }
            self.prune(repository, thread_id).await;
        }
        !repositories.is_empty()
    }

    async fn prune(&self, repository: &Repository, thread_id: &str) {
        let pattern = format!("refs/dar/turns/{thread_id}/");
        let args = [
            "for-each-ref",
            "--sort=-creatordate",
            "--format=%(refname)",
            &pattern,
        ];
        let listed = self.run(&repository.folder, &args).await;
        for reference in listed.unwrap_or_default().lines().skip(KEPT_TURNS * 2) {
            let _ = self
                .run(&repository.folder, &["update-ref", "-d", reference])
                .await;
        }
    }

    /// Remembers the workspace after a turn and counts what the turn changed.
    pub async fn after(&self, work: &Path, thread_id: &str, turn_id: &str) -> Changed {
        let mut changed = Changed {
            checkpoint: true,
            ..Changed::default()
        };
        for repository in self.repositories(work).await {
            let before = Self::mark(thread_id, turn_id, "before");
            let after = Self::mark(thread_id, turn_id, "after");
            if self.save(&repository, &after).await.is_err() {
                continue;
            }
            let args = [
                "diff-tree",
                "-r",
                "--numstat",
                "--ignore-submodules",
                &before,
                &after,
            ];
            let lines = self.run(&repository.folder, &args).await;
            for line in lines.unwrap_or_default().lines() {
                let mut parts = line.split('\t');
                let mut count = || parts.next().and_then(|n| n.parse().ok()).unwrap_or(0);
                changed.files += 1;
                changed.added += count();
                changed.removed += count();
            }
        }
        changed
    }

    /// Puts files back to how they were before a turn. Commits and the index stay.
    pub async fn restore(&self, work: &Path, thread_id: &str, turn_id: &str) -> Result<Value> {
        let before = Self::mark(thread_id, turn_id, "before");
        let mut count = 0;
        let mut found = false;
        for repository in self.repositories(work).await {
            let folder = &repository.folder;
            let known = self
                .run(folder, &["rev-parse", "--verify", "--quiet", &before])
                .await;
            if known.is_err() {
                continue;
            }
            found = true;
            // The present state can be reached again under this name.
            self.save(&repository, &Self::mark(thread_id, turn_id, "undo"))
                .await?;
            let now = Self::mark(thread_id, turn_id, "undo");
            let args = [
                "diff-tree",
                "-r",
                "-z",
                "--name-status",
                "--no-renames",
                "--ignore-submodules",
                &before,
                &now,
            ];
            let listed = self.bytes(folder, &args, None, None).await?;
            let mut parts = listed.split(|b| *b == 0).filter(|p| !p.is_empty());
            let mut back = Vec::new();
            while let (Some(status), Some(path)) = (parts.next(), parts.next()) {
                count += 1;
                if status == b"A" {
                    use std::os::unix::ffi::OsStrExt;
                    let file = folder.join(std::ffi::OsStr::from_bytes(path));
                    let _ = tokio::fs::remove_file(&file).await;
                    // Folders that are empty now go too.
                    let mut parent = file.parent();
                    while let Some(p) = parent.filter(|p| *p != folder) {
                        if std::fs::remove_dir(p).is_err() {
                            break;
                        }
                        parent = p.parent();
                    }
                } else {
                    back.extend_from_slice(path);
                    back.push(0);
                }
            }
            if !back.is_empty() {
                let index = std::env::temp_dir().join(format!("dar-index-{}", uuid()));
                let result = async {
                    self.bytes(folder, &["read-tree", &before], Some(&index), None)
                        .await?;
                    let args = ["checkout-index", "-f", "-z", "--stdin"];
                    self.bytes(folder, &args, Some(&index), Some(back)).await
                }
                .await;
                let _ = tokio::fs::remove_file(&index).await;
                result?;
            }
        }
        if !found {
            return fail("notFound", "The state before this turn was not saved.");
        }
        Ok(json!({ "files": count }))
    }

    /// Removes the saved states of a deleted thread.
    pub async fn forget(&self, project: &Path, thread_id: &str) {
        for repository in self.repositories(project).await {
            let pattern = format!("refs/dar/turns/{thread_id}/");
            let args = ["for-each-ref", "--format=delete %(refname)", &pattern];
            if let Ok(list) = self.run(&repository.folder, &args).await
                && !list.is_empty()
            {
                let input = Some(format!("{list}\n").into_bytes());
                let args = ["update-ref", "--stdin"];
                let _ = self.bytes(&repository.folder, &args, None, input).await;
            }
        }
    }

    async fn branches(&self, folder: &Path) -> Vec<String> {
        let args = [
            "for-each-ref",
            "--sort=-committerdate",
            "--count=200",
            "--format=%(refname:short)",
            "refs/heads",
        ];
        let listed = self.run(folder, &args).await.unwrap_or_default();
        listed.lines().map(str::to_owned).collect()
    }

    /// Branch, remote and how far they are apart, with the number of changed files.
    pub async fn status(&self, work: &Path) -> Value {
        if self.top(work).await.is_none() {
            return json!({ "git": false });
        }
        let args = ["status", "--porcelain=v2", "--branch", "-z"];
        let out = self
            .bytes(work, &args, None, None)
            .await
            .unwrap_or_default();
        let mut branch = None;
        let mut upstream = None;
        let (mut ahead, mut behind, mut files) = (0, 0, 0);
        let mut skip = false;
        for line in out.split(|b| *b == 0).filter(|l| !l.is_empty()) {
            let line = String::from_utf8_lossy(line);
            // A renamed file is followed by its old name.
            if std::mem::take(&mut skip) {
                continue;
            }
            if let Some(name) = line.strip_prefix("# branch.head ") {
                branch = (name != "(detached)").then(|| name.to_owned());
            } else if let Some(name) = line.strip_prefix("# branch.upstream ") {
                upstream = Some(name.to_owned());
            } else if let Some(ab) = line.strip_prefix("# branch.ab ") {
                let mut n = ab.split(' ').map(|n| n[1..].parse::<u32>().unwrap_or(0));
                ahead = n.next().unwrap_or(0);
                behind = n.next().unwrap_or(0);
            } else if !line.starts_with('#') {
                files += 1;
                skip = line.starts_with("2 ");
            }
        }
        let remote = self
            .run(work, &["remote", "get-url", "origin"])
            .await
            .unwrap_or_default();
        json!({
            "git": true, "branch": branch, "upstream": upstream, "ahead": ahead, "behind": behind,
            "files": files, "branches": self.branches(work).await,
            "remote": !remote.is_empty(), "github": remote.contains("github.com"),
        })
    }

    async fn base(&self, folder: &Path, workspace: &Workspace) -> String {
        let mut candidates = vec!["@{upstream}".to_owned()];
        if let Some(base) = &workspace.base {
            candidates.insert(0, base.clone());
        }
        let remote = self
            .run(
                folder,
                &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"],
            )
            .await;
        candidates.extend(remote);
        candidates.extend(["main".into(), "master".into()]);
        for candidate in candidates {
            let base = self.run(folder, &["merge-base", "HEAD", &candidate]).await;
            if let Ok(base) = base {
                return base;
            }
        }
        "HEAD".into()
    }

    /// Changed files with their diffs.
    pub async fn changes(
        &self,
        work: &Path,
        thread_id: &str,
        workspace: &Workspace,
        scope: &ChangeScope,
    ) -> Result<Value> {
        let mut files: Vec<FileEdit> = Vec::new();
        let mut left = MAX_ENTRY_BYTES * 4;
        let mut truncated = false;
        for repository in self.repositories(work).await {
            let folder = &repository.folder;
            let (from, to) = match scope {
                ChangeScope::Turn { turn_id } => {
                    if !dar_agent_protocol::is_id(turn_id) {
                        return fail("invalidInput", "This is not a turn.");
                    }
                    let after = Self::mark(thread_id, turn_id, "after");
                    let done = self
                        .run(folder, &["rev-parse", "--verify", "-q", &after])
                        .await;
                    let to = match done {
                        Ok(commit) => commit,
                        Err(_) => self.tree(&repository).await?,
                    };
                    (Self::mark(thread_id, turn_id, "before"), to)
                }
                ChangeScope::Uncommitted => ("HEAD".to_owned(), self.tree(&repository).await?),
                ChangeScope::Branch => (
                    self.base(folder, workspace).await,
                    self.tree(&repository).await?,
                ),
            };
            let args = [
                "diff",
                "--no-ext-diff",
                "--no-textconv",
                "--no-renames",
                "--ignore-submodules",
                "--unified=3",
                &from,
                &to,
            ];
            // A repository that a turn did not have yet, or one without a commit.
            let Ok(out) = self.bytes(folder, &args, None, None).await else {
                continue;
            };
            for mut file in parse_diff(&String::from_utf8_lossy(&out)) {
                file.path = repository.inside(&file.path);
                if file.diff.len() > left {
                    truncated = true;
                    file.diff.clear();
                }
                left -= file.diff.len();
                files.push(file);
            }
        }
        Ok(json!({ "files": files, "truncated": truncated }))
    }

    pub async fn act(&self, work: &Path, action: GitAction) -> Result<Value> {
        let name_ok = |name: &str| !name.is_empty() && !name.starts_with('-') && name.len() <= 250;
        match action {
            GitAction::Commit { message, paths } => {
                if message.trim().is_empty() {
                    return fail("invalidInput", "Write what the commit is about.");
                }
                let mut args = vec!["add", "-A", "--"];
                if paths.is_empty() {
                    args.push(":/");
                } else {
                    args.extend(paths.iter().map(String::as_str));
                }
                self.run(work, &args).await?;
                let mut args = vec!["commit", "-m", &message];
                if !paths.is_empty() {
                    args.push("--");
                    args.extend(paths.iter().map(String::as_str));
                }
                self.run(work, &args).await?;
                let commit = self.run(work, &["rev-parse", "--short", "HEAD"]).await?;
                Ok(json!({ "commit": commit }))
            }
            GitAction::Push => {
                self.run(work, &["push", "-u", "origin", "HEAD"]).await?;
                Ok(json!({ "ok": true }))
            }
            GitAction::Branch { name } if name_ok(&name) => {
                self.run(work, &["switch", "-c", &name]).await?;
                Ok(json!({ "branch": name }))
            }
            GitAction::Switch { name } if name_ok(&name) => {
                self.run(work, &["switch", &name]).await?;
                Ok(json!({ "branch": name }))
            }
            GitAction::Discard { paths } if !paths.is_empty() => {
                for path in &paths {
                    let known = self
                        .run(work, &["cat-file", "-e", &format!("HEAD:./{path}")])
                        .await;
                    if known.is_ok() {
                        let args = [
                            "restore",
                            "--staged",
                            "--worktree",
                            "--source=HEAD",
                            "--",
                            path,
                        ];
                        self.run(work, &args).await?;
                    } else {
                        let _ = self.run(work, &["rm", "-q", "--cached", "--", path]).await;
                        self.run(work, &["clean", "-fdq", "--", path]).await?;
                    }
                }
                Ok(json!({ "files": paths.len() }))
            }
            GitAction::PullRequest { title, body, draft } => {
                if title.trim().is_empty() {
                    return fail("invalidInput", "Give the pull request a title.");
                }
                let dirty = self.run(work, &["status", "--porcelain"]).await?;
                if !dirty.is_empty() {
                    self.run(work, &["add", "-A", "--", ":/"]).await?;
                    self.run(work, &["commit", "-m", &title]).await?;
                }
                self.run(work, &["push", "-u", "origin", "HEAD"]).await?;
                let mut command = tokio::process::Command::new("gh");
                command
                    .args(["pr", "create", "--title", &title, "--body", &body])
                    .args(draft.then_some("--draft"))
                    .current_dir(work)
                    .env_clear()
                    .envs(self.environment.iter())
                    .env("GH_PROMPT_DISABLED", "1")
                    .stdin(Stdio::null())
                    .kill_on_drop(true);
                let output = tokio::time::timeout(TIMEOUT, command.output())
                    .await
                    .map_err(|_| failure("gitFailed", "GitHub took too long to answer."))?
                    .map_err(|_| {
                        failure(
                            "gitFailed",
                            "GitHub's gh program is not installed on this PC.",
                        )
                    })?;
                let said = String::from_utf8_lossy(&output.stdout);
                let url = said.lines().rev().find(|l| l.starts_with("https://"));
                match url.filter(|_| output.status.success()) {
                    Some(url) => Ok(json!({ "url": url })),
                    None => {
                        let error = String::from_utf8_lossy(&output.stderr);
                        fail("gitFailed", head(error.trim(), 3000))
                    }
                }
            }
            _ => fail("invalidInput", "This name cannot be used."),
        }
    }
}

/// Splits `git diff` output by file, without the headers.
fn parse_diff(text: &str) -> Vec<FileEdit> {
    let mut files = Vec::new();
    for part in format!("\n{text}").split("\ndiff --git ").skip(1) {
        let mut change = Change::Modified;
        let mut path = String::new();
        let mut start = None;
        let mut at = 0;
        for line in part.split_inclusive('\n') {
            if line.starts_with("@@") {
                start = Some(at);
                break;
            }
            at += line.len();
            let line = line.trim_end_matches('\n');
            if line.starts_with("new file") {
                change = Change::Added;
            } else if line.starts_with("deleted file") {
                change = Change::Deleted;
            } else if let Some(name) = line
                .strip_prefix("+++ b/")
                .or_else(|| line.strip_prefix("--- a/"))
            {
                path = name.trim_end_matches('\t').to_owned();
            }
        }
        if path.is_empty() {
            // Binary, empty, or only another mode: `a/name b/name`.
            let first = part.lines().next().unwrap_or("");
            path = first
                .get(..first.len() / 2)
                .and_then(|p| p.strip_prefix("a/"))
                .unwrap_or(first)
                .to_owned();
        }
        let mut diff = start.map_or("", |s| &part[s..]).to_owned();
        if !diff.is_empty() && !diff.ends_with('\n') {
            diff.push('\n');
        }
        files.push(file_edit(path, change, diff));
    }
    files
}

/// Copies an index with its time. Git reads a file again when it is as new as the index, so a
/// newer copy would hide changes made in the same instant as the index.
fn copy_index(from: &Path, to: &Path) -> std::io::Result<()> {
    let written = std::fs::metadata(from)?.modified()?;
    std::fs::copy(from, to)?;
    let copy = std::fs::File::options().write(true).open(to)?;
    copy.set_modified(written)
}

#[cfg(test)]
#[path = "git_tests.rs"]
mod tests;
