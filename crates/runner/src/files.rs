//! Folders and files a page may look at.

use std::collections::VecDeque;
use std::path::{Component, Path, PathBuf};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use dar_agent_protocol::Place;
use serde_json::{Value, json};

use crate::git::Git;
use crate::state::{Paths, Policy, Result, fail, failure};

const MAX_LISTED: usize = 60_000;
const MAX_TEXT: u64 = 512 * 1024;
/// Pictures and videos. In base64 they must fit the largest message Dar takes from a PC.
const MAX_MEDIA: u64 = 5 * 1024 * 1024;

/// Checks a folder against the owner's limits and answers its real path.
pub fn allowed(paths: &Paths, policy: &Policy, folder: &str) -> Result<PathBuf> {
    let real = std::fs::canonicalize(folder)
        .ok()
        .filter(|p| p.is_dir())
        .ok_or_else(|| {
            failure(
                "notFound",
                format!("There is no folder {folder} on this PC."),
            )
        })?;
    if !policy.folders.iter().any(|f| real.starts_with(f)) || real.starts_with(&paths.state) {
        return fail(
            "denied",
            format!("The policy on this PC does not allow {folder}."),
        );
    }
    Ok(real)
}

/// Where a thread works: its worktree, which must be one of ours, or the project's folder.
pub fn workspace(paths: &Paths, policy: &Policy, place: &Place) -> Result<PathBuf> {
    let project = allowed(paths, policy, &place.folder)?;
    match &place.workspace.path {
        Some(path) if place.workspace.worktree => {
            let root = std::fs::canonicalize(paths.worktrees()).unwrap_or_default();
            std::fs::canonicalize(path)
                .ok()
                .filter(|p| p.starts_with(&root) && *p != root && !root.as_os_str().is_empty())
                .ok_or_else(|| {
                    failure(
                        "notFound",
                        "This thread's worktree is not on this PC any more.",
                    )
                })
        }
        _ => Ok(project),
    }
}

pub fn folders(paths: &Paths, policy: &Policy, path: &str) -> Result<Value> {
    let entry = |path: &Path, name: String| json!({ "name": name, "path": path, "git": path.join(".git").exists() });
    if path.is_empty() {
        let items: Vec<Value> = policy
            .folders
            .iter()
            .map(|f| entry(Path::new(f), f.clone()))
            .collect();
        return Ok(json!({ "path": "", "parent": null, "items": items }));
    }
    let real = allowed(paths, policy, path)?;
    let mut names: Vec<(String, PathBuf)> = std::fs::read_dir(&real)
        .map_err(|e| failure("denied", e.to_string()))?
        .flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
        .filter(|(name, _)| !name.starts_with('.'))
        .take(5000)
        .collect();
    names.sort_by_key(|(name, _)| name.to_lowercase());
    let items: Vec<Value> = names
        .into_iter()
        .take(1000)
        .map(|(name, path)| entry(&path, name))
        .collect();
    let parent = real
        .parent()
        .filter(|p| policy.folders.iter().any(|f| p.starts_with(f)));
    Ok(json!({ "path": real, "parent": parent, "items": items }))
}

pub async fn inspect(paths: &Paths, policy: &Policy, git: &Git, path: &str) -> Result<Value> {
    let real = allowed(paths, policy, path)?;
    let mut value = git.status(&real).await;
    value["path"] = json!(real);
    value["name"] = json!(real.file_name().map(|n| n.to_string_lossy()));
    Ok(value)
}

/// Files of a workspace, without what Git ignores. Submodules are included.
async fn list(git: &Git, work: &Path) -> Vec<String> {
    let listed = git.files(work).await;
    if !listed.is_empty() {
        return listed;
    }
    let mut found = Vec::new();
    let mut open = VecDeque::from([work.to_owned()]);
    while let Some(folder) = open.pop_front() {
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            if found.len() >= MAX_LISTED / 4 {
                return found;
            }
            let name = entry.file_name();
            let hidden = name.to_string_lossy().starts_with('.');
            match entry.file_type() {
                Ok(t) if t.is_dir() && !hidden && name != "node_modules" => {
                    open.push_back(entry.path());
                }
                Ok(t) if t.is_file() => {
                    if let Ok(path) = entry.path().strip_prefix(work) {
                        found.push(path.to_string_lossy().into_owned());
                    }
                }
                _ => {}
            }
        }
    }
    found
}

pub async fn search(git: &Git, work: &Path, query: &str) -> Value {
    let mut paths = list(git, work).await;
    paths.truncate(MAX_LISTED);
    let query = query.to_lowercase();
    let mut scored: Vec<(u8, String)> = paths
        .into_iter()
        .filter_map(|p| Some((score(&p.to_lowercase(), &query)?, p)))
        .collect();
    scored.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.len().cmp(&b.1.len()))
            .then_with(|| a.1.cmp(&b.1))
    });
    let items: Vec<String> = scored.into_iter().take(50).map(|(_, p)| p).collect();
    json!({ "source": "workspace", "items": items })
}

/// How well a path fits; both in lower case.
fn score(path: &str, query: &str) -> Option<u8> {
    let name = path.rsplit('/').next().unwrap_or(path);
    if query.is_empty() {
        return Some(1);
    }
    if name.starts_with(query) {
        return Some(4);
    }
    if name.contains(query) {
        return Some(3);
    }
    if path.contains(query) {
        return Some(2);
    }
    let mut rest = path.chars();
    query.chars().all(|c| rest.any(|p| p == c)).then_some(1)
}

/// A file of the workspace, or one of the thread's pictures and recordings in `captures`. The
/// path is relative to the workspace or complete.
pub fn read(work: &Path, captures: &Path, path: &str) -> Result<Value> {
    use std::io::Read;
    let relative = Path::new(path.strip_prefix("./").unwrap_or(path));
    let plain = relative
        .components()
        .all(|c| matches!(c, Component::Normal(_) | Component::RootDir));
    let missing = || failure("notFound", format!("{path} is not in this workspace."));
    if path.is_empty() || !plain {
        return Err(missing());
    }
    let work = std::fs::canonicalize(work).map_err(|_| missing())?;
    let real = std::fs::canonicalize(work.join(relative)).map_err(|_| missing())?;
    let meta = std::fs::metadata(&real).map_err(|_| missing())?;
    let captures = std::fs::canonicalize(captures).ok();
    let captured = captures.is_some_and(|c| real.starts_with(c));
    if !(real.starts_with(&work) || captured) || !meta.is_file() {
        return Err(missing());
    }
    let media = media_type(path);
    let shown = media.starts_with("image/") || media.starts_with("video/");
    let limit = if shown { MAX_MEDIA } else { MAX_TEXT };
    let mut bytes = Vec::new();
    std::fs::File::open(&real)
        .and_then(|f| f.take(limit).read_to_end(&mut bytes))
        .map_err(|e| failure("denied", e.to_string()))?;
    let truncated = meta.len() > limit;
    let text = match std::str::from_utf8(&bytes) {
        Ok(text) => Some(text),
        // The limit may cut a character.
        Err(e) if truncated && e.error_len().is_none() => {
            std::str::from_utf8(&bytes[..e.valid_up_to()]).ok()
        }
        Err(_) => None,
    }
    .filter(|t| !t.contains('\0'));
    let content = match text {
        Some(text) => text.to_owned(),
        None if shown && !truncated => format!("data:{media};base64,{}", B64.encode(&bytes)),
        None => String::new(),
    };
    Ok(json!({
        "path": path, "mediaType": media, "size": meta.len(), "binary": text.is_none(),
        "truncated": truncated, "content": content,
    }))
}

pub fn media_type(path: &str) -> &'static str {
    let extension = path.rsplit('.').next().unwrap_or("").to_lowercase();
    match extension.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "svg" => "image/svg+xml",
        "webm" => "video/webm",
        "mp4" => "video/mp4",
        "md" | "markdown" => "text/markdown",
        "html" | "htm" => "text/html",
        "json" => "application/json",
        "pdf" => "application/pdf",
        _ => "text/plain",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_allowed_folders_and_own_worktrees_are_opened() {
        let dir = tempfile::tempdir().unwrap();
        let home = std::fs::canonicalize(dir.path()).unwrap();
        let paths = Paths {
            home: home.clone(),
            config: home.join("config"),
            state: home.join("state"),
        };
        for folder in ["code/dar", "private", "state/worktrees/dar-1"] {
            std::fs::create_dir_all(home.join(folder)).unwrap();
        }
        std::os::unix::fs::symlink(home.join("private"), home.join("code/link")).unwrap();
        let policy = Policy {
            folders: vec![home.join("code").to_string_lossy().into_owned()],
            ..Policy::default()
        };
        let folder = |p: &str| home.join(p).to_string_lossy().into_owned();
        assert!(allowed(&paths, &policy, &folder("code/dar")).is_ok());
        for denied in ["private", "code/link", "state", "code/../private"] {
            assert_eq!(
                allowed(&paths, &policy, &folder(denied)).unwrap_err().code,
                "denied"
            );
        }
        let mut place = Place {
            thread_id: String::new(),
            folder: folder("code/dar"),
            workspace: Default::default(),
        };
        place.workspace.worktree = true;
        place.workspace.path = Some(folder("state/worktrees/dar-1"));
        assert!(workspace(&paths, &policy, &place).is_ok());
        for bad in [
            "private",
            "state",
            "state/worktrees",
            "state/worktrees/../../private",
        ] {
            place.workspace.path = Some(folder(bad));
            assert!(workspace(&paths, &policy, &place).is_err(), "{bad}");
        }
    }

    #[test]
    fn files_are_read_only_inside_the_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("work");
        std::fs::create_dir(&work).unwrap();
        std::fs::write(work.join("a.md"), "é").unwrap();
        std::fs::write(work.join("b.bin"), [0u8, 159, 146]).unwrap();
        let captures = dir.path().join("captures");
        std::fs::create_dir(&captures).unwrap();
        std::fs::write(captures.join("page.webm"), [0x1a, 0x45, 0xdf]).unwrap();
        std::fs::write(dir.path().join("secret"), "x").unwrap();
        std::os::unix::fs::symlink(dir.path().join("secret"), work.join("link")).unwrap();
        let read = |path: &str| read(&work, &captures, path);
        let complete = |path: &str| dir.path().join(path).to_string_lossy().into_owned();
        assert_eq!(read("a.md").unwrap()["content"], "é");
        assert_eq!(read(&complete("work/a.md")).unwrap()["content"], "é");
        assert_eq!(read("b.bin").unwrap()["binary"], true);
        let video = read(&complete("captures/page.webm")).unwrap();
        assert_eq!(video["content"], "data:video/webm;base64,GkXf");
        let (secret, up) = (complete("secret"), complete("work/../secret"));
        for bad in [
            "../secret",
            "link",
            "/etc/hostname",
            "",
            "missing",
            &secret,
            &up,
        ] {
            assert!(read(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn names_that_start_with_the_query_come_first() {
        assert!(score("src/main.rs", "main") > score("domain/x.rs", "main"));
        assert!(score("domain/x.rs", "main") > score("m/a/i/n", "main"));
        assert_eq!(score("a", "main"), None);
    }
}
