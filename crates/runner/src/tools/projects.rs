//! Projects on this PC, and Git worktrees of them.

use std::path::{Path, PathBuf};

use dar_agent_protocol::{ApprovalKind, Ask, Place, Request, Spot, Wanted, Workspace};
use serde_json::{Value, json};
use tokio::sync::oneshot;

use super::{Call, Done};
use crate::dialect::list;
use crate::files;
use crate::state::{Result, fail, uuid};
use crate::thread::{Move, Order};

/// Where projects go that nobody chose a folder for.
const FOLDER: &str = "dar-projects";

pub(super) async fn run(call: &Call) -> Done {
    let args = &call.args;
    let answer = match call.name.as_str() {
        "project_list" => {
            let all = call.ask(Ask::Projects {}).await?;
            json!({ "projects": all["items"], "currentProjectId": all["currentProjectId"] })
        }
        "project_read" => {
            let mut project = project(call, Some(&args.needed("projectId")?)).await?;
            let folder = project["folder"].as_str().unwrap_or_default();
            let policy = call.host.policy()?;
            project["git"] = match files::allowed(&call.host.paths, &policy, folder) {
                Ok(folder) => call.host.git.status(&folder).await,
                Err(e) => json!({ "error": e.message }),
            };
            project
        }
        "project_create" => create(call).await?,
        "project_update" => {
            call.changes().await?;
            let id = args.needed("projectId")?;
            call.ask(Ask::PutProject {
                id: project(call, Some(&id)).await?["projectId"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                name: args.needed("title")?,
                folder: None,
            })
            .await?
        }
        "project_delete" => delete(call).await?,
        "project_clone" => clone(call).await?,
        "worktree_status" => {
            let about = call.about().await?;
            json!({
                "attached": about.workspace.worktree, "path": about.work,
                "branch": about.workspace.branch, "baseRef": about.workspace.base,
                "projectRoot": about.folder, "startFromOrigin": false,
            })
        }
        "worktree_list" => branches(call).await?,
        "worktree_handoff" => hand_off(call).await?,
        _ => return call.unknown(),
    };
    Ok(call.seen(answer).into())
}

/// A project as Dar knows it; without an ID the one of this thread.
async fn project(call: &Call, id: Option<&str>) -> Result<Value> {
    let all = call.ask(Ask::Projects {}).await?;
    let id = id.or(all["currentProjectId"].as_str()).unwrap_or_default();
    let found = list(&all["items"]).find(|p| p["projectId"] == *id);
    match found {
        Some(project) => Ok(project.clone()),
        None => fail("notFound", "There is no such project on this PC."),
    }
}

/// The folder of a project, if agents may work there.
pub(super) async fn folder(call: &Call, id: Option<&str>) -> Result<PathBuf> {
    let project = project(call, id).await?;
    let folder = project["folder"].as_str().unwrap_or_default();
    files::allowed(&call.host.paths, &call.host.policy()?, folder)
}

/// Fetches, and answers a branch as it is at the origin.
pub(super) async fn from_origin(
    call: &Call,
    folder: &Path,
    base: Option<String>,
) -> Result<String> {
    let git = &call.host.git;
    git.run(folder, &["fetch", "-q", "origin"]).await?;
    let base = match base {
        Some(base) => base.trim_start_matches("origin/").to_owned(),
        None => {
            let args = ["symbolic-ref", "--short", "refs/remotes/origin/HEAD"];
            let head = git.run(folder, &args).await;
            let head = head.unwrap_or_else(|_| "origin/main".into());
            head.trim_start_matches("origin/").to_owned()
        }
    };
    let whole = format!("origin/{base}");
    let name = format!("refs/remotes/{whole}^{{commit}}");
    match git
        .run(folder, &["rev-parse", "-q", "--verify", &name])
        .await
    {
        Ok(_) => Ok(whole),
        Err(_) => fail("notFound", format!("The origin has no branch {base}.")),
    }
}

/// Worktrees of a repository with their branches.
async fn worktrees(call: &Call, folder: &Path) -> Vec<(PathBuf, Option<String>)> {
    let listed = call
        .host
        .git
        .run(folder, &["worktree", "list", "--porcelain"]);
    let listed = listed.await.unwrap_or_default();
    let mut found: Vec<(PathBuf, Option<String>)> = Vec::new();
    for line in listed.lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            found.push((path.into(), None));
        } else if let Some(branch) = line.strip_prefix("branch refs/heads/")
            && let Some(last) = found.last_mut()
        {
            last.1 = Some(branch.to_owned());
        }
    }
    found
}

/// A worktree of the project that a thread may work in: one of those the runner made.
pub(super) async fn existing(call: &Call, folder: &Path, path: &str) -> Result<Spot> {
    let known = worktrees(call, folder).await;
    let real = std::fs::canonicalize(path).unwrap_or_default();
    let top = known
        .iter()
        .find(|(p, _)| real.starts_with(p) && *p != *folder);
    let place = Place {
        thread_id: call.thread_id.clone(),
        folder: folder.to_string_lossy().into_owned(),
        workspace: Workspace {
            worktree: true,
            path: Some(path.to_owned()),
            ..Workspace::default()
        },
    };
    let usable = files::workspace(&call.host.paths, &call.host.policy()?, &place);
    match (top, usable) {
        (Some((_, branch)), Ok(path)) => Ok(Spot::Existing {
            path: path.to_string_lossy().into_owned(),
            branch: branch.clone(),
        }),
        _ => fail(
            "notFound",
            "This is not a worktree that Dar made for this project. See worktree_list.",
        ),
    }
}

async fn branches(call: &Call) -> Result<Value> {
    let args = &call.args;
    let work = match args.text("threadId") {
        None => call.about().await?.work,
        Some(_) => {
            let thread_id = call.thread("threadId")?;
            let how = call.ask(Ask::Status { thread_id }).await?;
            let place = Place {
                thread_id: how["threadId"].as_str().unwrap_or_default().to_owned(),
                folder: how["folder"].as_str().unwrap_or_default().to_owned(),
                workspace: Workspace {
                    worktree: how["worktreePath"].is_string(),
                    path: how["worktreePath"].as_str().map(str::to_owned),
                    ..Workspace::default()
                },
            };
            files::workspace(&call.host.paths, &call.host.policy()?, &place)?
        }
    };
    let git = &call.host.git;
    if git.top(&work).await.is_none() {
        return fail("notGit", "This folder is not a Git repository.");
    }
    let checkouts = worktrees(call, &work).await;
    let format =
        "--format=%(refname)%09%(HEAD)%09%(objectname:short)%09%(committerdate:iso-strict)";
    let kinds = match args.text("refKind").as_deref() {
        Some("local") => vec!["refs/heads"],
        Some("remote") => vec!["refs/remotes"],
        _ => vec!["refs/heads", "refs/remotes"],
    };
    let mut asked = vec!["for-each-ref", "--sort=-committerdate", format];
    asked.extend(kinds);
    let listed = git.run(&work, &asked).await?;
    let query = args.text("query").unwrap_or_default().to_lowercase();
    let refs: Vec<Value> = listed
        .lines()
        .filter_map(|line| {
            let mut fields = line.split('\t');
            let name = fields.next()?;
            let remote = name.starts_with("refs/remotes/");
            let short = name.splitn(3, '/').nth(2)?;
            if short.ends_with("/HEAD") || !short.to_lowercase().contains(&query) {
                return None;
            }
            let checkout = checkouts
                .iter()
                .find(|(_, b)| !remote && b.as_deref() == Some(short));
            Some(json!({
                "name": short, "isRemote": remote, "current": fields.next() == Some("*"),
                "commit": fields.next(), "committedAt": fields.next(),
                "worktreePath": checkout.map(|(p, _)| p),
            }))
        })
        .collect();
    let from = args.count("cursor").unwrap_or(0) as usize;
    let limit = args.count("limit").unwrap_or(50).clamp(1, 200) as usize;
    let page: Vec<&Value> = refs.iter().skip(from).take(limit).collect();
    let next = from + page.len();
    Ok(json!({
        "refs": page, "nextCursor": (next < refs.len()).then_some(next), "total": refs.len(),
    }))
}

async fn hand_off(call: &Call) -> Result<Value> {
    let about = call.changes().await?;
    let args = &call.args;
    if about.workspace.worktree {
        return fail("conflict", "This thread already works in a worktree.");
    }
    let host = &call.host;
    let project = files::allowed(&host.paths, &host.policy()?, &about.folder)?;
    let branch = args.needed("branch")?;
    let origin = args.is("startFromOrigin");
    let base = match (origin, args.text("baseRef")) {
        (true, base) => from_origin(call, &project, base).await?,
        // A repository in Dar is not brought up to date here: the agent said where it stands.
        (false, base) => base.unwrap_or_else(|| "HEAD".into()),
    };
    let wanted = Workspace {
        worktree: true,
        base: Some(base),
        branch: Some(branch),
        path: None,
    };
    let root = host.paths.worktrees();
    let made = host
        .git
        .add_worktree(&project, &root, &call.thread_id, &wanted);
    let made = made.await?;
    let answer = json!({
        "worktreePath": made.path, "branch": made.branch, "baseRef": made.base,
        "startedFromOrigin": origin,
        "next": "End your turn now. Uncommitted edits stay in the old folder.",
    });
    let (moved, _) = oneshot::channel();
    call.order(Order::Move(Box::new(Move {
        workspace: made,
        then: args.text("continuationPrompt"),
        answer: moved,
    })));
    Ok(answer)
}

/// Asks before something outside of the agent's own folder is made.
async fn make(call: &Call, title: String, target: &Path) -> Result<()> {
    let detail = target.display().to_string();
    let same = format!(
        "new folders in {}",
        target.parent().unwrap_or(target).display()
    );
    call.leave(ApprovalKind::Edit, title, detail, same).await
}

async fn create(call: &Call) -> Result<Value> {
    call.changes().await?;
    let args = &call.args;
    let host = &call.host;
    let title = args.needed("title")?;
    let policy = host.policy()?;
    let mut commit_error = Value::Null;
    let folder = match args.text("workspaceRoot") {
        Some(path) => {
            let path = host.paths.expand(&path);
            if !path.is_dir() {
                if !args.is("createWorkspaceRootIfMissing") {
                    let what = path.display();
                    return fail("notFound", format!("There is no folder {what} on this PC."));
                }
                let title = format!("Make a folder for the project {title}");
                make(call, title, &path).await?;
                let (_, target) = crate::clone::new_folder(&host.paths, &policy, path.clone())?;
                write(std::fs::create_dir_all(target))?;
            }
            files::allowed(&host.paths, &policy, &path.to_string_lossy())?
        }
        None => {
            let root = crate::clone::root(&host.paths, &policy)?.join(FOLDER);
            let target = root.join(crate::clone::file_name(&title));
            if target.exists() {
                let what = target.display();
                return fail(
                    "exists",
                    format!("{what} is there already. Give workspaceRoot."),
                );
            }
            make(call, format!("Make the project {title}"), &target).await?;
            let (_, target) = crate::clone::new_folder(&host.paths, &policy, target)?;
            write(std::fs::create_dir(&target))?;
            write(std::fs::write(
                target.join("README.md"),
                format!("# {title}\n"),
            ))?;
            let git = &host.git;
            for args in [
                ["init", "-q", "--initial-branch=main"].as_slice(),
                &["add", "README.md"],
                &["commit", "-q", "-m", "Start"],
            ] {
                if let Err(e) = git.run(&target, args).await {
                    commit_error = json!(e.message);
                    break;
                }
            }
            target
        }
    };
    let id = uuid();
    let mut made = call
        .ask(Ask::PutProject {
            id: id.clone(),
            name: title,
            folder: Some(folder.to_string_lossy().into_owned()),
        })
        .await?;
    if made["projectId"] != *id {
        let name = made["name"].as_str().unwrap_or_default();
        let id = made["projectId"].as_str().unwrap_or_default();
        return fail(
            "exists",
            format!("This folder is the project {name} ({id})."),
        );
    }
    made["commitError"] = commit_error;
    Ok(made)
}

fn write(done: std::io::Result<()>) -> Result<()> {
    done.or_else(|e| fail("notWritable", e.to_string()))
}

async fn delete(call: &Call) -> Result<Value> {
    call.changes().await?;
    let args = &call.args;
    let id = args.needed("projectId")?;
    let project = project(call, Some(&id)).await?;
    let force = args.is("force");
    let mut places = Vec::new();
    if force && project["threads"] != 0 {
        let title = format!(
            "Delete the project {} with its {} threads",
            project["name"].as_str().unwrap_or_default(),
            project["threads"]
        );
        let detail = "The folder stays. Worktrees of its threads go.".to_owned();
        let same = format!("deleting the project {id}");
        call.leave(ApprovalKind::Tool, title, detail, same).await?;
        places = worktrees_of(call, &id, project["folder"].as_str().unwrap_or_default()).await?;
    }
    let gone = call.ask(Ask::RemoveProject { id, force }).await?;
    for place in places {
        let _ = crate::link::answer(&call.host, Request::Forget { place }).await;
    }
    Ok(gone)
}

/// Where the threads of a project work, when that is not the project itself.
async fn worktrees_of(call: &Call, id: &str, folder: &str) -> Result<Vec<Place>> {
    let mut places = Vec::new();
    let mut cursor = Some(0);
    while let Some(from) = cursor {
        let part = call
            .ask(Ask::Threads(Wanted {
                project_id: Some(id.to_owned()),
                include_subagents: true,
                cursor: from,
                limit: 100,
                ..Wanted::default()
            }))
            .await?;
        for thread in list(&part["threads"]) {
            let text = |name: &str| thread[name].as_str().map(str::to_owned);
            places.push(Place {
                thread_id: text("threadId").unwrap_or_default(),
                folder: folder.to_owned(),
                workspace: Workspace {
                    worktree: text("worktreePath").is_some(),
                    path: text("worktreePath"),
                    branch: text("branch"),
                    base: None,
                },
            });
        }
        cursor = part["nextCursor"].as_u64().map(|n| n as u32);
    }
    Ok(places)
}

async fn clone(call: &Call) -> Result<Value> {
    call.changes().await?;
    let args = &call.args;
    let host = &call.host;
    let url = match (args.text("remoteUrl"), args.text("repository")) {
        (Some(url), _) => url,
        (None, Some(name)) => {
            let plain = |c: char| c.is_ascii_alphanumeric() || "._-/".contains(c);
            if name.matches('/').count() != 1 || !name.chars().all(plain) {
                return fail("invalidInput", "repository is owner/name.");
            }
            match args.text("protocol").as_deref() {
                Some("ssh") => format!("git@github.com:{name}.git"),
                _ => format!("https://github.com/{name}.git"),
            }
        }
        (None, None) => return fail("invalidInput", "Give remoteUrl or repository."),
    };
    // Other forms can start programs on this PC.
    let known = ["https://", "ssh://", "git@"]
        .iter()
        .any(|p| url.starts_with(p));
    if !known || url.contains(|c: char| c.is_whitespace() || c.is_control()) {
        return fail(
            "invalidInput",
            "remoteUrl starts with https://, ssh:// or git@.",
        );
    }
    let target = host.paths.expand(&args.needed("destinationPath")?);
    if std::fs::read_dir(&target).is_ok_and(|mut d| d.next().is_some()) {
        return fail("exists", format!("{} has files already.", target.display()));
    }
    make(call, format!("Clone {url}"), &target).await?;
    let (parent, target) = crate::clone::new_folder(&host.paths, &host.policy()?, target)?;
    let into = target.to_string_lossy();
    host.git
        .download(&parent, &["clone", "-q", "--", &url, &into])
        .await?;
    Ok(json!({
        "path": target, "remoteUrl": url,
        "next": "Register it with project_create, with this path as workspaceRoot.",
    }))
}
