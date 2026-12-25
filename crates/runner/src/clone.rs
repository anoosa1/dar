//! Repositories that live in Dar, cloned to this PC so agents can work on them.
//!
//! A clone is an ordinary one: agents and the user commit, fetch and push with `git`. What is
//! special is the password. Dar makes one for each repository and PC, it is kept in the runner's
//! own folder, and only this clone's configuration names it.

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use dar_agent_protocol::{CloneRepository, is_id};
use serde_json::{Value, json};

use crate::host::Host;
use crate::state::{Paths, Policy, Result, fail, failure, uuid, write_private};

/// The setting of a clone that names its repository in Dar.
pub const MARK: &str = "dar.repository";
/// Where clones go when nobody chose a folder.
const FOLDER: &str = "dar-repos";

pub async fn clone(host: &Arc<Host>, policy: &Policy, wanted: CloneRepository) -> Result<Value> {
    let id = &wanted.folder_id;
    let plain = |s: &str| !s.is_empty() && !s.chars().any(char::is_control);
    if !is_id(id) || !plain(&wanted.username) || !plain(&wanted.password) {
        return fail("invalidInput", "This is not a repository.");
    }
    let server = &host.account.server;
    let url = format!("{server}/dav/git/{id}.git");
    let git = &host.git;
    let (parent, target) = place(&host.paths, policy, &wanted)?;
    let password = host.paths.repository(id);
    let settings = settings(server, id, &password)?;

    let there = std::fs::read_dir(&target).is_ok_and(|mut d| d.next().is_some());
    if there || target.is_file() {
        let origin = git.run(&target, &["remote", "get-url", "origin"]).await;
        let own = git.top(&target).await.as_deref() == Some(&*target);
        if !own || origin.ok().as_ref() != Some(&url) {
            let what = target.display();
            return fail(
                "exists",
                format!("{what} already has other files. Choose another folder."),
            );
        }
        save(&password, &wanted)?;
        for (name, value) in &settings {
            let _ = git
                .run(&target, &["config", "--local", "--unset-all", name])
                .await;
            for value in value {
                let args = ["config", "--local", "--add", name, value];
                git.run(&target, &args).await?;
            }
        }
        return Ok(json!({ "path": target }));
    }

    save(&password, &wanted)?;
    // Nothing half-finished is left where the project will be.
    let part = parent.join(format!(".dar-clone-{}", uuid()));
    let part_name = part.to_string_lossy().into_owned();
    let mut args = vec!["clone".to_owned(), "-q".to_owned()];
    for (name, values) in &settings {
        for value in values {
            args.extend(["-c".to_owned(), format!("{name}={value}")]);
        }
    }
    args.extend(["--".to_owned(), url, part_name]);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let cloned = git.download(&parent, &args).await.and_then(|()| {
        // An empty folder may be there.
        let _ = std::fs::remove_dir(&target);
        std::fs::rename(&part, &target).map_err(|e| failure("notWritable", e.to_string()))
    });
    if let Err(e) = cloned {
        let _ = std::fs::remove_dir_all(&part);
        return Err(e);
    }
    Ok(json!({ "path": target }))
}

/// The folder a clone goes into, which is made, and the clone's own.
fn place(paths: &Paths, policy: &Policy, wanted: &CloneRepository) -> Result<(PathBuf, PathBuf)> {
    let target = match wanted.path.as_deref().map(str::trim) {
        Some(path) if !path.is_empty() => paths.expand(path),
        _ => root(paths, policy)?
            .join(FOLDER)
            .join(file_name(&wanted.name)),
    };
    new_folder(paths, policy, target)
}

/// The home folder, or the first one that agents may work in.
pub fn root(paths: &Paths, policy: &Policy) -> Result<PathBuf> {
    let home = paths.home.to_string_lossy();
    let root = policy.folders.iter().find(|f| **f == home);
    match root.or(policy.folders.first()) {
        Some(root) => Ok(PathBuf::from(root)),
        None => fail("denied", "The policy on this PC allows no folder."),
    }
}

/// Checks a folder that is still to be made. Answers the one it goes into, which is made, and
/// its own path.
pub fn new_folder(paths: &Paths, policy: &Policy, target: PathBuf) -> Result<(PathBuf, PathBuf)> {
    let steps = |p: &Path| {
        p.components()
            .all(|c| matches!(c, Component::RootDir | Component::Normal(_)))
    };
    let (Some(parent), Some(name)) = (target.parent(), target.file_name()) else {
        return fail("invalidInput", "Choose a folder with a name.");
    };
    if !target.is_absolute() || !steps(&target) {
        return fail("invalidInput", "Choose a folder by its whole path.");
    }
    // Checked before a folder is made: what exists of the path must be allowed.
    let existing = parent.ancestors().find(|p| p.exists());
    let existing = existing.unwrap_or(Path::new("/"));
    crate::files::allowed(paths, policy, &existing.to_string_lossy())?;
    std::fs::create_dir_all(parent)
        .map_err(|e| failure("notWritable", format!("{}: {e}", parent.display())))?;
    let parent = crate::files::allowed(paths, policy, &parent.to_string_lossy())?;
    let target = parent.join(name);
    if target.exists() {
        crate::files::allowed(paths, policy, &target.to_string_lossy())?;
    }
    Ok((parent, target))
}

/// A repository's name as a folder that needs no quotes in a shell.
pub fn file_name(name: &str) -> String {
    let plain = |c: char| {
        if c.is_alphanumeric() || "._-".contains(c) {
            c
        } else {
            '-'
        }
    };
    let name: String = name.trim().chars().map(plain).take(80).collect();
    let name = name.trim_start_matches(['.', '-']);
    if name.is_empty() {
        "repository".into()
    } else {
        name.into()
    }
}

/// Git's settings for the clone: it asks for the password by reading a file, and no other
/// program of the user is asked or told about it.
fn settings(server: &str, id: &str, password: &Path) -> Result<Vec<(String, Vec<String>)>> {
    let file = password.to_string_lossy();
    if file.contains(['\'', '\n']) {
        return fail(
            "invalidInput",
            "The name of your home folder cannot be used.",
        );
    }
    let read = format!("!f() {{ test \"$1\" = get && cat '{file}'; }}; f");
    Ok(vec![
        (MARK.into(), vec![id.into()]),
        (
            format!("credential.{server}.helper"),
            vec![String::new(), read],
        ),
    ])
}

fn save(path: &Path, wanted: &CloneRepository) -> Result<()> {
    let text = format!(
        "username={}\npassword={}\n",
        wanted.username, wanted.password
    );
    write_private(path, text.as_bytes()).map_err(|e| failure("notWritable", e.to_string()))
}
