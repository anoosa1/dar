//! Git tracker (`git-tracker.integration.test.ts`): issues, labels, comments, references,
//! shared-reader permissions, pull requests merged from the web and by push, branch deletion,
//! "Closes #n", Agent branch pull requests, snapshot integrity, recovery and untracking cleanup.

use crate::suites::agent_git_support::{create_app_password, create_user, run_git};
use dar_acceptance::prelude::*;
use dar_acceptance::session::Upload;
use dar_acceptance::stack::free_port;
use std::path::Path;

pub const SUITE: Suite = Suite {
    name: "git-tracker",
    cases: &[
        case!(git_tracker_issues_pulls_and_agent_branches, 600),
        case!(operator_restore_and_merge),
        case!(staged_repository_reads),
    ],
};

async fn tracker_snapshot(source: &Database, origin: &str) -> Result<()> {
    async fn snapshot(db: &Database) -> Result<Value> {
        let pin = uuid();
        let saved = db.call("service_backup", json!([pin])).await?;
        db.call("service_release_backup", json!([pin])).await?;
        Ok(saved)
    }

    let saved = snapshot(source).await?;
    let tracker = &saved["tracker"];
    assert_eq!(tracker["labels"].as_array().context("labels")?.len(), 2);
    let issues = tracker["issues"].as_array().context("issues")?;
    let merged = issues
        .iter()
        .position(|i| i["number"] == 4)
        .context("merged pull")?;
    assert_eq!(issues[merged]["state"], "merged");
    let events = tracker["comments"].as_array().context("comments")?;
    let link = events
        .iter()
        .position(|c| c["kind"] == "referenced")
        .context("mention")?;
    assert!(
        events
            .iter()
            .any(|c| c["kind"] == "comment" && c["editedAt"] != 0)
    );

    let name = format!("dar-tracker-restore-{}", &uuid()[..8]);
    instance::publish_module(&name, origin)?;
    let target = Database::new(&source.url, &name, &source.token_file)?;
    // Each failed restore must leave the same database empty for the next attempt.
    for (path, replacement) in [
        ("/tracker".into(), Value::Null),
        ("/tracker/labels".into(), Value::Null),
        ("/tracker/labels/0/repoId".into(), json!(uuid())),
        ("/tracker/issues/0/number".into(), json!(0)),
        ("/tracker/issues/0/revision".into(), json!(0)),
        ("/tracker/issues/0/labels".into(), json!(uuid())),
        (format!("/tracker/issues/{merged}/headSha"), json!("bad")),
        ("/tracker/comments/0/authorId".into(), json!(uuid())),
        ("/tracker/comments/0/repoId".into(), json!(uuid())),
        (
            format!("/tracker/comments/{link}/data"),
            json!(r#"{"number":9999}"#),
        ),
    ] {
        let mut bad = saved.clone();
        *bad.pointer_mut(&path).context("tracker field")? = replacement;
        let error = target
            .call("service_restore", json!([bad.to_string()]))
            .await
            .unwrap_err();
        assert_eq!(error.code, "invalidInput", "{path}");
    }
    // The preceding tracker format has no native repository inventory.
    let mut previous = saved.clone();
    previous["format"] = json!("dar-backup-v14");
    assert_eq!(
        previous.as_object_mut().unwrap().remove("nativeGit"),
        Some(json!([]))
    );
    target
        .call("service_restore", json!([previous.to_string()]))
        .await?;
    let recovered = snapshot(&target).await?;
    for key in ["issues", "labels", "comments"] {
        let by_id = |rows: &Value| {
            let mut rows = rows.as_array().unwrap().clone();
            rows.sort_by_cached_key(|r| r["id"].as_str().unwrap().to_owned());
            rows
        };
        assert_eq!(
            by_id(&recovered["tracker"][key]),
            by_id(&tracker[key]),
            "{key}"
        );
    }
    Ok(())
}

pub(super) async fn create_tracker_repo(
    session: &Session,
    db: &Live,
    folder_id: &str,
) -> Result<session::Reservation> {
    reducer(|done| {
        db.reducers.create_folder_then(
            folder_id.to_owned(),
            String::new(),
            format!("Tracker {}", &uuid()[..6]),
            done,
        )
    })
    .await?;
    let readme = upload_with(
        session,
        "README.md",
        "# Tracker\n",
        Upload {
            parent_id: folder_id,
            ..Upload::default()
        },
    )
    .await?;
    session
        .post(
            &format!("/api/v1/files/history/{folder_id}"),
            &json!({ "action": "track" }),
        )
        .await?
        .expect(200)?;
    let state = session
        .get_json(&format!("/api/v1/files/history/{folder_id}"))
        .await?;
    session
        .post(
            &format!("/api/v1/files/history/{folder_id}/commits"),
            &json!({ "message": "Start", "token": state["status"]["token"] }),
        )
        .await?
        .expect(201)?;
    Ok(readme)
}

pub(super) async fn share_with_reader(
    session: &Session,
    db: &Live,
    folder_id: &str,
    username: &str,
) -> Result<(Session, String)> {
    create_user(session, username, "Tracker Reader", PASSWORD).await?;
    let reader = login_as(&session.base, username, PASSWORD).await?;
    reducer(|done| {
        db.reducers.browse_then(
            String::new(),
            "files".into(),
            String::new(),
            String::new(),
            done,
        )
    })
    .await?;
    let folder = db
        .db
        .my_files()
        .iter()
        .find(|row| row.id == folder_id)
        .context("folder row")?;
    reducer(|done| {
        db.reducers.grant_access_then(
            uuid(),
            folder_id.to_owned(),
            username.to_owned(),
            "read".into(),
            folder.revision,
            done,
        )
    })
    .await?;
    Ok((reader, folder.name))
}

fn git_as(home: &Path, user: &str, secret: &str) -> impl Fn(&Path, &[&str]) -> Result<String> {
    move |cwd, args| {
        // A clone can depend on the test's own async database relay.
        tokio::task::block_in_place(|| {
            Ok(run_git(
                cwd,
                home,
                "Ada Lovelace",
                "ada@example.com",
                user,
                secret,
                args,
                true,
                None,
            )?
            .out)
        })
    }
}

/// Select the staged copy in this test only. Forward the real module's response, changing
/// just the storage discriminator after authorization. No runtime switch or conversion.
async fn staged_reads(
    source: &Instance,
    id: &str,
) -> Result<(Instance, tokio::sync::oneshot::Sender<()>)> {
    use axum::{
        Router,
        body::Bytes,
        http::{HeaderMap, Uri},
        response::IntoResponse,
    };
    let upstream = source.database()?.url;
    let folder = id.to_owned();
    let app = Router::new().fallback(move |uri: Uri, headers: HeaderMap, body: Bytes| {
        let url = format!("{upstream}{uri}");
        let folder = folder.clone();
        async move {
            let response = session::client()
                .post(url)
                .header("authorization", &headers["authorization"])
                .header("content-type", "application/json")
                .body(body.clone())
                .send()
                .await
                .unwrap();
            let status = response.status();
            let bytes = response.bytes().await.unwrap();
            if status.is_success()
                && uri.path().ends_with("/call/service_git")
                && serde_json::from_slice::<Value>(&body).unwrap()[1] == "state"
            {
                let inner = serde_json::from_slice::<String>(&bytes).unwrap();
                let mut state: Value = serde_json::from_str(&inner).unwrap();
                if state["folderId"] == folder {
                    state["storage"] = json!("native");
                    return axum::Json(state.to_string()).into_response();
                }
            }
            (status, bytes).into_response()
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let address = listener.local_addr()?;
    let (stop, shutdown) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = shutdown.await;
            })
            .await;
    });
    source.close().await;
    let runtime = Instance::start(InstanceConfig {
        database_url: Some(format!("http://{address}")),
        ..source.config.clone()
    })
    .await?;
    Ok((runtime, stop))
}

async fn staged_repository_reads(t: &Ctx) -> Result<()> {
    use super::agent_git_support::run_git_local;
    let work = t.temp("dar-git-staged")?;
    let source =
        Instance::isolated(&work, "dar-git-staged", InstanceConfig::default(), true).await?;
    session::setup_admin(&source.base).await?;
    let owner = login(&source.base).await?;
    let db = owner.connect().await?;
    let id = uuid();
    create_tracker_repo(&owner, &db, &id).await?;
    let user = format!("reader-{}", &uuid()[..8]);
    let (reader, _) = share_with_reader(&owner, &db, &id, &user).await?;
    drop(db);
    let secret = create_app_password(&owner, "Author", "write").await?;
    let git = git_as(&work, "admin", &secret);
    let read_secret = create_app_password(&reader, "Clone", "read").await?;
    let read = git_as(&work, &user, &read_secret);
    let api = format!("/api/v1/git/repositories/{id}");
    let url = source.url(&format!("/dav/git/{id}.git"));
    let repo = owner.get_json(&api).await?;
    let alias = repo["clone"]["alias"].as_str().context("alias")?;
    git(&work, &["clone", "-q", alias, "author"])?;
    read(&work, &["clone", "-q", &url, "early"])?;
    let author = work.join("author");
    git(&author, &["checkout", "-qb", "topic"])?;
    std::fs::write(author.join("change.txt"), "change\n")?;
    git(&author, &["add", "."])?;
    git(&author, &["commit", "-qm", "Topic change"])?;
    git(&author, &["tag", "-a", "v1", "-m", "Release"])?;
    git(&author, &["push", "-q", "origin", "topic", "v1"])?;
    let tip = git(&author, &["rev-parse", "HEAD"])?;
    owner
        .post(
            &format!("{api}/issues"),
            &json!({
                "kind":"pull", "base":"main", "head":"topic", "title":"Change"
            }),
        )
        .await?
        .expect(201)?;
    let responses = async || -> Result<Vec<(String, Vec<u8>)>> {
        let mut result = Vec::new();
        for path in [
            "",
            "/tree",
            "/tree?ref=topic",
            "/blob?ref=topic&path=change.txt&view",
            "/archive?ref=v1",
            "/commits",
            &format!("/commits/{tip}"),
            "/tags",
            "/branches",
            "/compare?base=main&head=topic",
            "/issues/1/changes",
        ] {
            let reply = reader.get(&format!("{api}{path}")).await?.expect(200)?;
            result.push((path.to_owned(), reply.body));
        }
        Ok(result)
    };
    let expected = responses().await?;
    let refs = read(&work, &["ls-remote", &url])?;
    let bundle = async |name: &str| -> Result<String> {
        let bytes = owner
            .get(&format!("/api/v1/files/history/{id}/bundle"))
            .await?
            .expect(200)?
            .body;
        std::fs::write(work.join(name), bytes)?;
        Ok(run_git_local(&work, &work, &["bundle", "list-heads", name])?.out)
    };
    let heads = bundle("folder.bundle").await?;
    let cache = source.root().join(format!("git/{id}.git"));
    let staged = source.root().join(format!("repositories/{id}.git"));
    let local = |dir: &Path, args: &[&str]| run_git_local(dir, &work, args).map(|r| r.out);
    local(
        &work,
        &[
            "clone",
            "--mirror",
            "--no-local",
            cache.to_str().unwrap(),
            staged.to_str().unwrap(),
        ],
    )?;
    let objects = ["rev-list", "--objects", "--all"];
    assert_eq!(local(&cache, &objects)?, local(&staged, &objects)?);
    std::fs::rename(&cache, work.join("old-cache"))?;
    let (runtime, _stop) = staged_reads(&source, &id).await?;
    for (actual, saved) in responses().await?.iter().zip(&expected) {
        ensure!(
            actual == saved,
            "staged Git API response differs from Folder History at {api}{}",
            actual.0
        );
    }
    assert_eq!(bundle("native.bundle").await?, heads);
    assert_eq!(git(&work, &["ls-remote", alias])?, refs);
    read(&work, &["clone", "-q", &url, "late"])?;
    read(&work.join("early"), &["fetch", "-q", "origin"])?;
    for clone in ["early", "late"] {
        assert_eq!(
            local(&work.join(clone), &["rev-parse", "origin/topic"])?,
            tip
        );
        assert_eq!(
            local(&work.join(clone), &["show", "origin/topic:change.txt"])?,
            "change"
        );
    }
    let files_auth = format!(
        "Basic {}",
        dar_acceptance::base64(format!("{user}:{read_secret}").as_bytes())
    );
    let response = session::client()
        .get(runtime.url(&api))
        .header("authorization", files_auth)
        .send()
        .await?;
    assert_eq!(response.status(), 401);
    reader
        .get(&format!(
            "/dav/git/{id}.git/info/refs?service=git-upload-pack"
        ))
        .await?
        .expect(401)?;
    let apps = "/api/v1/admin/installedApps";
    let toggle = async |enabled: bool| -> Result<()> {
        let revision = owner.get_json(apps).await?["revision"]
            .as_u64()
            .context("apps revision")?;
        let result = owner
            .request("PUT", apps)
            .header("if-match", format!("\"apps:{revision}\""))
            .json(&json!({ "id":"git", "enabled":enabled, "revision":revision }))
            .send()
            .await?;
        assert_eq!(result.status(), 200);
        Ok(())
    };
    toggle(false).await?;
    owner.get(&api).await?.expect(404)?;
    read(&work, &["clone", "-q", &url, "disabled"])?;
    toggle(true).await?;
    assert!(!cache.exists());
    // An otherwise readable repository must not borrow objects from a disposable cache.
    let alternates = staged.join("objects/info/alternates");
    std::fs::write(
        &alternates,
        format!("{}/old-cache/objects\n", work.display()),
    )?;
    owner.get(&format!("{api}/tree")).await?.expect(503)?;
    std::fs::remove_file(alternates)?;
    local(&staged, &["update-ref", "refs/heads/topic", "main"])?;
    owner.get(&format!("{api}/tree")).await?.expect(503)?;
    assert_eq!(
        local(&staged, &["rev-parse", "topic"])?,
        local(&staged, &["rev-parse", "main"])?
    );
    local(&staged, &["update-ref", "refs/heads/topic", &tip])?;
    std::fs::rename(&staged, work.join("offline"))?;
    owner.get(&api).await?.expect(503)?;
    let error = owner.get(&format!("{api}/tree")).await?.expect(503)?;
    assert!(error.text().contains("backup"));
    reader.get(&format!("{api}/issues/1")).await?.expect(503)?;
    assert!(!cache.exists() && !staged.exists());
    runtime.close().await;
    Ok(())
}

pub async fn git_tracker_issues_pulls_and_agent_branches(t: &Ctx) -> Result<()> {
    let fixture = t.fixture().await?;
    let base = fixture.base.clone();
    let session = login(&base).await?;
    let db = session.connect().await?;
    let work = t.temp("dar-git-tracker")?;

    let folder_id = uuid();
    let repo_api = format!("/api/v1/git/repositories/{folder_id}");

    let api = |who: &Session, method: &str, route: &str, body: Option<Value>, expected: u16| {
        let path = format!("{repo_api}{route}");
        let who = who.clone();
        let method = method.to_owned();
        async move {
            let reply = match body {
                Some(b) => who.send_json(&method, &path, &b).await?,
                None => Reply::from(who.request(&method, &path).send().await?).await?,
            };
            let reply = reply.expect(expected)?;
            if reply.body.is_empty() {
                Ok(Value::Null)
            } else {
                reply.json()
            }
        }
    };

    let readme = create_tracker_repo(&session, &db, &folder_id).await?;
    let secret = create_app_password(&session, "Tracker", "write").await?;
    let git = git_as(&work, "admin", &secret);

    // Labels, then issues numbered from 1; a reference records itself on the item it names.
    let bug = api(
        &session,
        "POST",
        "/labels",
        Some(json!({ "name": "bug", "color": "rose", "description": "Something is wrong" })),
        201,
    )
    .await?;
    let bug_id = bug["id"].as_str().context("bug id")?.to_owned();
    api(
        &session,
        "POST",
        "/labels",
        Some(json!({ "name": "Bug", "color": "blue" })),
        409,
    )
    .await?;
    api(
        &session,
        "POST",
        "/labels",
        Some(json!({ "name": "style", "color": "neon" })),
        400,
    )
    .await?;
    let docs = api(
        &session,
        "POST",
        "/labels",
        Some(json!({ "name": "docs", "color": "teal" })),
        201,
    )
    .await?;
    let docs_id = docs["id"].as_str().context("docs id")?.to_owned();

    let first = api(&session, "POST", "/issues", Some(json!({ "kind": "issue", "title": "  Search   is slow ", "body": "Typing lags.", "labels": [bug_id] })), 201).await?;
    assert_eq!(first["number"], json!(1));
    let second = api(
        &session,
        "POST",
        "/issues",
        Some(json!({ "kind": "issue", "title": "Document search", "body": "Follows #1 and #99." })),
        201,
    )
    .await?;
    assert_eq!(second["number"], json!(2));
    let mut issue = api(&session, "GET", "/issues/1", None, 200).await?;
    assert_eq!(issue["title"], json!("Search is slow"));
    assert_eq!(issue["labels"], json!([bug_id]));
    assert_eq!(issue["state"], json!("open"));
    let timeline_refs: Vec<Value> = issue["timeline"]
        .as_array()
        .context("timeline")?
        .iter()
        .map(|item| {
            if item["kind"] == "event" {
                json!([item["event"], item["number"]])
            } else {
                json!(["comment"])
            }
        })
        .collect();
    assert_eq!(timeline_refs, vec![json!(["referenced", 2])]);
    assert_eq!(
        issue["permissions"],
        json!({ "edit": true, "close": true, "label": true, "merge": false, "comment": true })
    );

    // Comments, edits, renames, labels and close/reopen, guarded by the revision.
    let comment = api(
        &session,
        "POST",
        "/issues/1/comments",
        Some(json!({ "body": "Seen on large folders." })),
        201,
    )
    .await?;
    let comment_id = comment["id"].as_str().context("comment id")?.to_owned();
    api(
        &session,
        "PATCH",
        &format!("/comments/{comment_id}"),
        Some(json!({ "body": "Seen on large folders too." })),
        200,
    )
    .await?;
    issue = api(&session, "GET", "/issues/1", None, 200).await?;
    let rev = issue["revision"].as_u64().context("issue revision")?;
    api(
        &session,
        "PATCH",
        "/issues/1",
        Some(json!({ "revision": rev - 1, "title": "Stale" })),
        409,
    )
    .await?;
    api(&session, "PATCH", "/issues/1", Some(json!({ "revision": rev, "title": "Search is slow on large folders", "labels": [bug_id, docs_id], "state": "closed" })), 200).await?;
    issue = api(&session, "GET", "/issues/1", None, 200).await?;
    assert_eq!(issue["state"], json!("closed"));
    assert_eq!(issue["comments"], json!(1));
    let events: Vec<&str> = issue["timeline"]
        .as_array()
        .context("timeline")?
        .iter()
        .map(|item| {
            if item["kind"] == "event" {
                item["event"].as_str().unwrap_or("")
            } else {
                "comment"
            }
        })
        .collect();
    assert_eq!(
        events,
        vec!["referenced", "comment", "renamed", "labeled", "closed"]
    );
    let edited = issue["timeline"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["kind"] == "comment")
        .context("edited comment")?;
    assert!(edited["editedAt"].as_u64().unwrap_or(0) > 0);
    assert!(edited["body"].as_str().unwrap_or("").ends_with("too."));
    api(
        &session,
        "PATCH",
        "/issues/1",
        Some(json!({ "revision": issue["revision"], "state": "open" })),
        200,
    )
    .await?;
    let mut list = api(&session, "GET", "/issues?kind=issue&state=open", None, 200).await?;
    let nums: Vec<u64> = list["items"]
        .as_array()
        .context("items")?
        .iter()
        .filter_map(|i| i["number"].as_u64())
        .collect();
    assert_eq!(nums, vec![2, 1]);
    assert_eq!(list["open"], json!(2));
    assert_eq!(list["closed"], json!(0));
    let docs_list = api(
        &session,
        "GET",
        &format!("/issues?kind=issue&state=open&label={docs_id}"),
        None,
        200,
    )
    .await?;
    let docs_nums: Vec<u64> = docs_list["items"]
        .as_array()
        .context("docs items")?
        .iter()
        .filter_map(|i| i["number"].as_u64())
        .collect();
    assert_eq!(docs_nums, vec![1]);
    let label_names: Vec<&str> = list["labels"]
        .as_array()
        .context("labels")?
        .iter()
        .filter_map(|l| l["name"].as_str())
        .collect();
    assert_eq!(label_names, vec!["bug", "docs"]);

    // A reader the folder is shared with sees the repository, opens issues and comments, nothing more.
    let username = format!("tracker-{}", &uuid()[..8]);
    let (reader, folder_name) = share_with_reader(&session, &db, &folder_id, &username).await?;
    let reader_repos = reader.get_json("/api/v1/git/repositories").await?;
    let shared = reader_repos
        .as_array()
        .context("reader repos")?
        .iter()
        .find(|r| r["id"] == folder_id)
        .context("shared repo")?;
    assert_eq!(shared["role"], json!("read"));
    assert_eq!(shared["owner"], json!("Test Administrator"));
    assert_eq!(
        shared["clone"]["alias"],
        json!(format!("{base}/dav/git/{folder_id}.git"))
    );
    assert_eq!(shared["path"], json!(folder_name));
    assert_eq!(shared["openIssues"], json!(2));
    let asked = api(
        &reader,
        "POST",
        "/issues",
        Some(json!({ "kind": "issue", "title": "Question from a reader" })),
        201,
    )
    .await?;
    assert_eq!(asked["number"], json!(3));
    api(
        &reader,
        "POST",
        "/issues",
        Some(json!({ "kind": "issue", "title": "With a label", "labels": [bug_id] })),
        403,
    )
    .await?;
    api(
        &reader,
        "POST",
        "/labels",
        Some(json!({ "name": "mine", "color": "plum" })),
        403,
    )
    .await?;
    let theirs = api(
        &reader,
        "POST",
        "/issues/1/comments",
        Some(json!({ "body": "Me too" })),
        201,
    )
    .await?;
    let theirs_id = theirs["id"].as_str().context("reader comment id")?;
    api(
        &session,
        "PATCH",
        &format!("/comments/{theirs_id}"),
        Some(json!({ "body": "Not yours" })),
        403,
    )
    .await?;
    issue = api(&reader, "GET", "/issues/1", None, 200).await?;
    assert_eq!(
        issue["permissions"],
        json!({ "edit": false, "close": false, "label": false, "merge": false, "comment": true })
    );
    api(
        &reader,
        "PATCH",
        "/issues/1",
        Some(json!({ "revision": issue["revision"], "state": "closed" })),
        403,
    )
    .await?;
    api(
        &session,
        "DELETE",
        &format!("/comments/{theirs_id}"),
        None,
        200,
    )
    .await?;

    // A pull request from a pushed branch; the web merge closes it and the issue it names.
    let git_url = format!("{base}/dav/git/{folder_id}.git");
    git(&work, &["clone", "-q", &git_url, "clone"])?;
    let clone = work.join("clone");
    git(&clone, &["checkout", "-q", "-b", "feature/fast-search"])?;
    std::fs::write(clone.join("search.txt"), "fast\n")?;
    git(&clone, &["add", "-A"])?;
    git(&clone, &["commit", "-qm", "Index names"])?;
    git(&clone, &["push", "-q", "origin", "feature/fast-search"])?;
    api(&reader, "POST", "/issues", Some(json!({ "kind": "pull", "title": "Not allowed", "base": "main", "head": "feature/fast-search" })), 403).await?;
    api(
        &session,
        "POST",
        "/issues",
        Some(json!({ "kind": "pull", "title": "Missing", "base": "main", "head": "feature/none" })),
        404,
    )
    .await?;
    let pull = api(&session, "POST", "/issues", Some(json!({ "kind": "pull", "title": "Faster search", "body": "Closes #1.", "base": "main", "head": "feature/fast-search" })), 201).await?;
    let pull_num = pull["number"].as_u64().context("pull number")?;
    assert_eq!(pull_num, 4);
    api(&session, "POST", "/issues", Some(json!({ "kind": "pull", "title": "Twice", "base": "main", "head": "feature/fast-search" })), 409).await?;
    let open_pulls = api(&session, "GET", "/issues?kind=pull&state=open", None, 200).await?;
    let pull_rows: Vec<Value> = open_pulls["items"]
        .as_array()
        .context("pulls")?
        .iter()
        .map(|i| json!([i["number"], i["base"], i["head"], i["agent"]]))
        .collect();
    assert_eq!(
        pull_rows,
        vec![json!([4, "main", "feature/fast-search", false])]
    );

    // Another push to the branch is recorded on the pull request.
    std::fs::write(clone.join("search.txt"), "faster\n")?;
    git(&clone, &["commit", "-qam", "Tune index"])?;
    git(&clone, &["push", "-q", "origin", "feature/fast-search"])?;
    let mut changes = api(
        &session,
        "GET",
        &format!("/issues/{pull_num}/changes"),
        None,
        200,
    )
    .await?;
    assert_eq!(
        changes["compare"]["ahead"].as_array().map(Vec::len),
        Some(2)
    );
    assert_eq!(changes["compare"]["fastForward"], json!(true));
    let paths: Vec<&str> = changes["compare"]["files"]
        .as_array()
        .context("files")?
        .iter()
        .filter_map(|f| f["path"].as_str())
        .collect();
    assert_eq!(paths, vec!["search.txt"]);
    api(&session, "POST", "/merge", Some(json!({ "base": "main", "head": "feature/fast-search", "baseSha": changes["compare"]["baseSha"], "headSha": changes["compare"]["headSha"], "mode": "merge", "deleteBranch": true })), 200).await?;
    let merged = api(&session, "GET", &format!("/issues/{pull_num}"), None, 200).await?;
    assert_eq!(merged["state"], json!("merged"));
    assert_eq!(merged["headSha"], changes["compare"]["headSha"]);
    assert!(merged["mergedSha"].as_str().is_some_and(|s| !s.is_empty()));
    let merged_events: Vec<&str> = merged["timeline"]
        .as_array()
        .context("timeline")?
        .iter()
        .filter(|i| i["kind"] == "event")
        .filter_map(|i| i["event"].as_str())
        .collect();
    assert_eq!(merged_events, vec!["pushed", "merged"]);
    issue = api(&session, "GET", "/issues/1", None, 200).await?;
    assert_eq!(issue["state"], json!("closed"));
    assert!(
        issue["timeline"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["kind"] == "event" && i["event"] == "closed" && i["number"] == pull_num)
    );
    // Its commits stay readable after the branch is gone.
    changes = api(
        &session,
        "GET",
        &format!("/issues/{pull_num}/changes"),
        None,
        200,
    )
    .await?;
    assert_eq!(
        changes["compare"]["ahead"].as_array().map(Vec::len),
        Some(2)
    );

    // A plain push that merges a branch closes its pull request as merged too.
    git(&clone, &["checkout", "-q", "main"])?;
    git(&clone, &["pull", "-q", "--ff-only"])?;
    git(&clone, &["checkout", "-q", "-b", "topic"])?;
    std::fs::write(clone.join("topic.txt"), "topic\n")?;
    git(&clone, &["add", "-A"])?;
    git(&clone, &["commit", "-qm", "Topic"])?;
    git(&clone, &["push", "-q", "origin", "topic"])?;
    let by_push = api(
        &session,
        "POST",
        "/issues",
        Some(json!({ "kind": "pull", "title": "Topic", "base": "main", "head": "topic" })),
        201,
    )
    .await?;
    let by_push_num = by_push["number"].as_u64().context("by_push number")?;
    git(&clone, &["checkout", "-q", "main"])?;
    git(
        &clone,
        &["merge", "-q", "--no-ff", "-m", "Merge topic", "topic"],
    )?;
    git(&clone, &["push", "-q", "origin", "main"])?;
    assert_eq!(
        api(
            &session,
            "GET",
            &format!("/issues/{by_push_num}"),
            None,
            200
        )
        .await?["state"],
        json!("merged")
    );

    // Deleting a branch closes its pull request; reopening needs the branch back.
    git(&clone, &["checkout", "-q", "-b", "doomed"])?;
    std::fs::write(clone.join("doomed.txt"), "x\n")?;
    git(&clone, &["add", "-A"])?;
    git(&clone, &["commit", "-qm", "Doomed"])?;
    git(&clone, &["push", "-q", "origin", "doomed"])?;
    let doomed = api(
        &session,
        "POST",
        "/issues",
        Some(json!({ "kind": "pull", "title": "Doomed", "base": "main", "head": "doomed" })),
        201,
    )
    .await?;
    let doomed_num = doomed["number"].as_u64().context("doomed number")?;
    git(&clone, &["push", "-q", "origin", "--delete", "doomed"])?;
    let mut closed = api(&session, "GET", &format!("/issues/{doomed_num}"), None, 200).await?;
    assert_eq!(closed["state"], json!("closed"));
    assert!(
        closed["timeline"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["kind"] == "event" && i["event"] == "branchDeleted")
    );
    api(
        &session,
        "PATCH",
        &format!("/issues/{doomed_num}"),
        Some(json!({ "revision": closed["revision"], "state": "open" })),
        409,
    )
    .await?;
    git(&clone, &["push", "-q", "origin", "doomed"])?;
    api(
        &session,
        "PATCH",
        &format!("/issues/{doomed_num}"),
        Some(json!({ "revision": closed["revision"], "state": "open" })),
        200,
    )
    .await?;
    closed = api(&session, "GET", &format!("/issues/{doomed_num}"), None, 200).await?;
    api(
        &session,
        "PATCH",
        &format!("/issues/{doomed_num}"),
        Some(json!({ "revision": closed["revision"], "state": "closed" })),
        200,
    )
    .await?;
    changes = api(
        &session,
        "GET",
        &format!("/issues/{doomed_num}/changes"),
        None,
        200,
    )
    .await?;
    let doomed_subjects: Vec<&str> = changes["compare"]["ahead"]
        .as_array()
        .context("ahead")?
        .iter()
        .filter_map(|c| c["subject"].as_str())
        .collect();
    assert_eq!(doomed_subjects, vec!["Doomed"]);

    // A pull request from an Agent branch shows its changes and is merged by Agent's merge.
    let project_id = uuid();
    let thread_id = uuid();
    session.post("/api/v1/agent/projects", &json!({ "id": project_id, "name": "Tracker project", "sourceType": "files", "sourceRef": folder_id })).await?.expect(201)?;
    session
        .post(
            "/api/v1/agent/threads",
            &json!({ "id": thread_id, "projectId": project_id, "title": "Tidy" }),
        )
        .await?
        .expect(201)?;
    session
        .get(&format!("/api/v1/agent/threads/{thread_id}/branch"))
        .await?
        .expect(200)?;
    reducer(|done| {
        db.reducers.browse_then(
            folder_id.clone(),
            "files".into(),
            String::new(),
            String::new(),
            done,
        )
    })
    .await?;
    let readme_row = db
        .db
        .my_files()
        .iter()
        .find(|row| row.id == readme.file_id)
        .context("readme row")?;
    let me = db.db.me().iter().next().context("me row")?.id;
    let thread_dir = fixture
        .root()
        .join("agent-workspaces")
        .join(&me)
        .join(&thread_id);
    std::fs::create_dir_all(thread_dir.join("work"))?;
    std::fs::write(thread_dir.join("work").join("README.md"), "# Tidy\n")?;
    std::fs::write(
        thread_dir.join("baseline.json"),
        json!({
            "source": {
                "project": { "id": project_id, "ownerId": me, "name": "Tracker project", "sourceType": "files", "sourceRef": folder_id, "createdAt": 0 },
                "files": [{ "id": readme.file_id, "path": "README.md", "revision": readme_row.revision, "size": 10, "mediaType": "text/plain" }]
            },
            "files": [{ "path": "README.md", "content": dar_acceptance::base64(b"# Tracker\n") }]
        })
        .to_string(),
    )?;
    let staged = session
        .post(
            &format!("/api/v1/agent/threads/{thread_id}/branch"),
            &json!({}),
        )
        .await?
        .expect(201)?
        .json()?;
    let branch_name = staged["branch"]["name"]
        .as_str()
        .context("branch name")?
        .to_owned();
    api(&session, "POST", "/issues", Some(json!({ "kind": "pull", "title": "Into a branch", "base": "topic", "head": branch_name })), 400).await?;
    let from_agent = api(&session, "POST", "/issues", Some(json!({ "kind": "pull", "title": "Tidy the README", "base": "main", "head": branch_name })), 201).await?;
    let from_agent_num = from_agent["number"].as_u64().context("from_agent number")?;
    changes = api(
        &session,
        "GET",
        &format!("/issues/{from_agent_num}/changes"),
        None,
        200,
    )
    .await?;
    let agent_changes: Vec<(&str, &str)> = changes["agent"]["changes"]
        .as_array()
        .context("agent changes")?
        .iter()
        .map(|c| {
            (
                c["kind"].as_str().unwrap_or(""),
                c["path"].as_str().unwrap_or(""),
            )
        })
        .collect();
    assert_eq!(agent_changes, vec![("modified", "README.md")]);
    assert_eq!(changes["agent"]["threadId"], json!(thread_id));
    session
        .post(
            &format!("/api/v1/files/history/{folder_id}/branches/merge"),
            &json!({ "name": branch_name, "revision": changes["agent"]["revision"] }),
        )
        .await?
        .expect(200)?;
    assert_eq!(
        api(
            &session,
            "GET",
            &format!("/issues/{from_agent_num}"),
            None,
            200
        )
        .await?["state"],
        json!("merged")
    );

    // Counts follow; the tracker goes with the folder's history.
    let repo = api(&session, "GET", "", None, 200).await?;
    assert_eq!(repo["openIssues"], json!(2));
    assert_eq!(repo["openPulls"], json!(0));
    tracker_snapshot(&fixture.database()?, &base).await?;
    let state = session
        .get_json(&format!("/api/v1/files/history/{folder_id}"))
        .await?;
    session
        .post(
            &format!("/api/v1/files/history/{folder_id}"),
            &json!({ "action": "untrack", "revision": state["repo"]["revision"] }),
        )
        .await?
        .expect(200)?;
    session
        .post(
            &format!("/api/v1/files/history/{folder_id}"),
            &json!({ "action": "track" }),
        )
        .await?
        .expect(200)?;
    list = api(&session, "GET", "/issues?kind=issue&state=open", None, 200).await?;
    assert_eq!(list["items"].as_array().map(Vec::len), Some(0));
    assert_eq!(list["labels"].as_array().map(Vec::len), Some(0));
    Ok(())
}

async fn operator_restore_and_merge(t: &Ctx) -> Result<()> {
    let work = t.temp("dar-tracker-recovery")?;
    let source =
        Instance::isolated(&work, "dar-tracker-source", InstanceConfig::default(), true).await?;
    session::setup_admin(&source.base).await?;
    let owner = login(&source.base).await?;
    let db = owner.connect().await?;
    let folder_id = uuid();
    create_tracker_repo(&owner, &db, &folder_id).await?;
    let username = format!("reader-{}", &uuid()[..8]);
    let (reader, _) = share_with_reader(&owner, &db, &folder_id, &username).await?;
    drop(db);

    // Two independent branches. Only the merged one will be reachable from main at backup.
    let url = format!("/dav/git/{folder_id}.git");
    let secret = create_app_password(&owner, "Source", "write").await?;
    let git = git_as(&work, "admin", &secret);
    git(&work, &["clone", "-q", &source.url(&url), "author"])?;
    let author = work.join("author");
    let initial = git(&author, &["rev-parse", "HEAD"])?;
    for (branch, file, contents) in [
        ("docs", "guide.txt", "Search guide\n"),
        ("fix", "index.txt", "Search index\n"),
    ] {
        git(&author, &["checkout", "-qb", branch, "main"])?;
        std::fs::write(author.join(file), contents)?;
        git(&author, &["add", file])?;
        git(&author, &["commit", "-qm", branch])?;
    }
    git(&author, &["push", "-q", "origin", "docs", "fix"])?;
    let docs = git(&author, &["rev-parse", "docs"])?;
    let fix = git(&author, &["rev-parse", "fix"])?;

    let repo = format!("/api/v1/git/repositories/{folder_id}");
    let labels = format!("{repo}/labels");
    let issues = format!("{repo}/issues");
    let issue = format!("{issues}/1");
    let merged = format!("{issues}/2");
    let open = format!("{issues}/3");
    let merge = format!("{repo}/merge");
    let create = async |who: &Session, number: u32, body: Value| -> Result<()> {
        let result = who.post(&issues, &body).await?.expect(201)?.json()?;
        assert_eq!(result["number"], number);
        Ok(())
    };
    let bug = json!({"name": "bug", "color": "rose", "description": "Needs a fix"});
    let label = owner.post(&labels, &bug).await?.expect(201)?.json()?;
    let report = json!({"kind": "issue", "title": "Search is slow", "labels": [label["id"]]});
    create(&owner, 1, report).await?;
    let comment = json!({"body": "On large folders."});
    reader
        .post(&format!("{issue}/comments"), &comment)
        .await?
        .expect(201)?;
    let guide = json!({"kind": "pull", "title": "Document search", "base": "main", "head": "docs"});
    create(&owner, 2, guide).await?;
    let request = json!({
        "base": "main", "head": "docs", "baseSha": initial, "headSha": docs,
        "mode": "merge", "deleteBranch": true
    });
    let result = owner.post(&merge, &request).await?.expect(200)?.json()?;
    let main = result["sha"].as_str().context("merge commit")?.to_owned();
    let index = json!({
        "kind": "pull", "title": "Index search", "base": "main", "head": "fix",
        "body": "Closes #1."
    });
    create(&owner, 3, index).await?;
    let refs = git(&author, &["ls-remote", "origin"])?;
    assert!(!refs.contains("refs/heads/docs"));
    let before_issue = reader.get_json(&issue).await?;
    let before_merged = reader.get_json(&merged).await?;
    let before_open = owner.get_json(&open).await?;

    // Only the operator backup crosses over. Start the target after restoring into a fresh root.
    let backup = work.join("backup");
    let database = source.database()?;
    support::backup(&database, source.root(), &backup)?;
    source.close().await;
    let port = free_port()?;
    let name = format!("dar-tracker-recovered-{}", &uuid()[..8]);
    instance::publish_module(&name, &format!("http://127.0.0.1:{port}"))?;
    let target = Database::new(&database.url, &name, &database.token_file)?;
    let root = work.join("restored");
    support::restore(&target, &backup, &root)?;
    let runtime = Instance::start(InstanceConfig {
        port,
        root,
        database_name: name,
        ..InstanceConfig::default()
    })
    .await?;
    let owner = login(&runtime.base).await?;
    let reader = login_as(&runtime.base, &username, PASSWORD).await?;
    let secret = create_app_password(&reader, "Recovery", "read").await?;
    let git = git_as(&work, &username, &secret);
    git(&work, &["clone", "-q", &runtime.url(&url), "reader"])?;
    let clone = work.join("reader");
    assert_eq!(git(&clone, &["ls-remote", "origin"])?, refs);
    assert_eq!(git(&clone, &["rev-parse", "HEAD"])?, main);
    assert_eq!(git(&clone, &["rev-parse", "origin/fix"])?, fix);
    assert_eq!(
        std::fs::read_to_string(clone.join("guide.txt"))?,
        "Search guide\n"
    );
    assert_eq!(
        git(&clone, &["show", "origin/fix:index.txt"])?,
        "Search index"
    );

    let restored = reader.get_json(&issue).await?;
    assert_eq!(restored, before_issue);
    assert_eq!(restored["state"], "open");
    assert_eq!(restored["author"], "Test Administrator");
    assert_eq!(reader.get_json(&labels).await?, json!([label]));
    assert_eq!(restored["labels"], json!([label["id"]]));
    let comment = &restored["timeline"][0];
    assert_eq!(comment["author"], "Tracker Reader");
    assert_eq!(comment["body"], "On large folders.");
    assert_eq!(comment["canEdit"], true);
    let link = &restored["timeline"][1];
    assert_eq!(link["event"], "referenced");
    assert_eq!(link["number"], 3);
    assert_eq!(link["title"], before_open["title"]);
    assert_eq!(reader.get_json(&repo).await?["role"], "read");
    assert_eq!(reader.get_json(&open).await?["permissions"]["merge"], false);
    let pull = owner.get_json(&open).await?;
    assert_eq!(pull, before_open);
    assert_eq!(pull["author"], "Test Administrator");
    assert_eq!(pull["permissions"]["merge"], true);

    // The deleted branch must still have a readable comparison at its saved tips.
    let prior = reader.get_json(&merged).await?;
    assert_eq!(prior, before_merged);
    assert_eq!(prior["state"], "merged");
    assert_eq!(prior["mergedSha"], main);
    assert_eq!(prior["baseSha"], initial);
    assert_eq!(prior["headSha"], docs);
    for (path, base, head) in [(&merged, &initial, &docs), (&open, &main, &fix)] {
        let changes = reader.get_json(&format!("{path}/changes")).await?;
        assert_eq!(changes["compare"]["baseSha"], *base);
        assert_eq!(changes["compare"]["headSha"], *head);
    }

    let revision = before_issue["revision"]
        .as_u64()
        .context("issue revision")?;
    let edit = json!({"revision": revision, "body": "Confirmed."});
    reader.patch(&issue, &edit).await?.expect(403)?;
    let edited = owner.patch(&issue, &edit).await?.expect(200)?.json()?;
    assert_eq!(edited["revision"], revision + 1);
    owner
        .patch(&issue, &json!({"revision": revision, "body": "Stale"}))
        .await?
        .expect(409)?;

    // Replaying the merge with the old base must not close the same issue twice.
    let request =
        json!({"base": "main", "head": "fix", "baseSha": main, "headSha": fix, "mode": "merge"});
    let result = owner.post(&merge, &request).await?.expect(200)?.json()?;
    owner.post(&merge, &request).await?.expect(409)?;
    git(&clone, &["fetch", "-q", "origin"])?;
    assert_eq!(result["sha"], git(&clone, &["rev-parse", "origin/main"])?);
    assert_eq!(
        git(&clone, &["show", "origin/main:index.txt"])?,
        "Search index"
    );
    let done = reader.get_json(&open).await?;
    assert_eq!(done["state"], "merged");
    assert_eq!(done["baseSha"], main);
    assert_eq!(done["headSha"], fix);
    assert_eq!(done["mergedSha"], result["sha"]);
    let closed = reader.get_json(&issue).await?;
    assert_eq!(closed["state"], "closed");
    assert_eq!(closed["body"], "Confirmed.");
    assert_eq!(closed["revision"], revision + 2);
    let closures: Vec<_> = closed["timeline"]
        .as_array()
        .context("timeline")?
        .iter()
        .filter(|item| item["event"] == "closed")
        .collect();
    assert_eq!(closures.len(), 1);
    assert_eq!(closures[0]["number"], 3);
    assert_eq!(closures[0]["author"], "Test Administrator");
    create(&reader, 4, json!({"kind": "issue", "title": "Follow-up"})).await?;
    runtime.close().await;
    Ok(())
}
