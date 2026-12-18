//! The pilot is enabled only for the throwaway instance's admin.
use super::agent_git_support::{create_app_password, run_git, run_git_local};
use super::pim_workspace_support::{app_password, basic_auth, dav_request};
use dar_acceptance::prelude::*;
use dar_acceptance::stack::free_port;
use std::path::Path;

pub const SUITE: Suite = Suite {
    name: "git-native",
    cases: &[
        case!(recover_publication, 360),
        case!(native_project, 360),
        case!(native_agent_review, 180),
        case!(native_files_browser, 180),
        case!(owner_conversion, 420),
    ],
};

async fn pilot(work: &Path) -> Result<(Instance, Session, String, String)> {
    let instance = Instance::isolated(
        work,
        "dar-native",
        InstanceConfig {
            env: vec![("DAR_TEST_NATIVE_GIT_USER".into(), "admin".into())],
            codex_file: Some(work.join("codex.json")),
            ..Default::default()
        },
        true,
    )
    .await?;
    session::setup_admin(&instance.base).await?;
    let owner = login(&instance.base).await?;
    let reply = owner
        .post("/api/v1/git/repositories", &json!({"name":"Native"}))
        .await?
        .expect(201)?
        .json()?;
    let id = reply["id"].as_str().context("native id")?.to_owned();
    let secret = create_app_password(&owner, "Git native", "write").await?;
    let url = instance.url(&format!("/dav/git/{id}.git"));
    git(work, &secret, &["clone", "-q", &url, "project"], true)?;
    Ok((instance, owner, id, secret))
}

fn git(work: &Path, secret: &str, args: &[&str], ok: bool) -> Result<String> {
    let dir = work.join("project");
    let cwd = if dir.is_dir() { dir.as_path() } else { work };
    Ok(run_git(
        cwd,
        work,
        "Ada Lovelace",
        "ada@example.com",
        "admin",
        secret,
        args,
        ok,
        None,
    )?
    .out)
}

async fn journal(db: &Database) -> Result<Value> {
    Ok(db
        .call("service_native_git", json!(["pending", "{}"]))
        .await?)
}

async fn recover_publication(t: &Ctx) -> Result<()> {
    let work = t.temp("dar-native-recovery")?;
    let (mut instance, owner, id, secret) = pilot(&work).await?;
    let db = instance.database()?;
    let route = format!("/api/v1/git/repositories/{id}");
    let git = |args: &[&str], ok| git(&work, &secret, args, ok);
    let project = work.join("project");
    std::fs::write(project.join("file"), "start")?;
    git(&["add", "."], true)?;
    git(&["commit", "-qm", "start"], true)?;
    git(&["push", "-q", "origin", "main"], true)?;
    let mut tip = git(&["rev-parse", "HEAD"], true)?;
    let issues = format!("{route}/issues");
    owner
        .post(&issues, &json!({"kind":"issue","title":"Recovery"}))
        .await?
        .expect(201)?;
    for boundary in [
        "reserved",
        "objects",
        "authorized",
        "refs",
        "durable",
        "complete",
    ] {
        std::fs::write(project.join("file"), boundary)?;
        git(&["commit", "-qam", boundary], true)?;
        let next = git(&["rev-parse", "HEAD"], true)?;
        if boundary == "refs" {
            git(&["push", "origin", "HEAD:refs/heads/topic"], true)?;
            owner.post(&issues,&json!({"kind":"pull","title":"Recover merge","base":"main","head":"topic","body":"Closes #1"}))
                .await?.expect(201)?;
        }
        let before = owner.get_json(&route).await?;
        instance
            .config
            .env
            .push(("DAR_TEST_GIT_CRASH".into(), boundary.into()));
        instance.restart().await?;
        git(&["push", "origin", "main"], false)?;
        instance.close().await;
        let pending = journal(&db).await?;
        assert_eq!(
            pending.as_array().context("journal")?.len(),
            usize::from(boundary != "complete"),
            "{boundary}"
        );
        instance.config.env.pop();
        instance.restart().await?;
        let after = owner.get_json(&route).await?;
        if matches!(boundary, "refs" | "durable" | "complete") {
            tip = next;
            assert_eq!(
                after["revision"].as_u64(),
                before["revision"].as_u64().map(|n| n + 1)
            );
        } else {
            assert_eq!(after["size"], before["size"]);
            assert_eq!(after["revision"], before["revision"]);
        }
        assert_eq!(after["commit"], tip, "{boundary}");
        if matches!(boundary, "refs" | "durable" | "complete") {
            assert_eq!(
                owner.get_json(&format!("{issues}/2")).await?["state"],
                "merged"
            );
            let issue = owner.get_json(&format!("{issues}/1")).await?;
            assert_eq!(issue["state"], "closed");
            assert_eq!(
                issue["timeline"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|e| e["event"] == "closed")
                    .count(),
                1
            );
        }
        assert_eq!(journal(&db).await?, json!([]));
        let live = owner.connect().await?;
        let usage = live.db.my_usage().iter().next().context("account usage")?;
        assert_eq!(usage.reserved, 0.0, "{boundary}");
        assert_eq!(usage.used, after["size"].as_f64().context("size")?);
        drop(live);
        git(&["reset", "--hard", &tip], true)?;
    }
    // Simulate a crash in the middle of Git's lockfile renames.
    let healthy = owner
        .post("/api/v1/git/repositories", &json!({"name":"Working"}))
        .await?
        .expect(201)?
        .json()?;
    git(&["tag", "first"], true)?;
    git(&["tag", "second"], true)?;
    instance
        .config
        .env
        .push(("DAR_TEST_GIT_CRASH".into(), "refs".into()));
    instance.restart().await?;
    git(&["push", "--atomic", "origin", "first", "second"], false)?;
    instance.close().await;
    instance.config.env.pop();
    let dir = instance.root().join(format!("repositories/{id}.git"));
    run_git_local(&dir, &work, &["update-ref", "-d", "refs/tags/second"])?;
    instance.restart().await?;
    owner.get(&format!("{route}/tree")).await?.expect(503)?;
    let list = owner.get_json("/api/v1/git/repositories").await?;
    let rows = list.as_array().context("repository listing")?;
    assert!(rows.iter().any(|r| r["id"] == id && r["error"].is_string()));
    assert!(
        rows.iter()
            .any(|r| r["id"] == healthy["id"] && r["error"].is_null())
    );
    assert_eq!(journal(&db).await?.as_array().unwrap().len(), 1);
    owner
        .post(&issues, &json!({"kind":"issue","title":"Blocked"}))
        .await?
        .expect(503)?;
    let live = owner.connect().await?;
    assert!(
        reducer(|done| live.reducers.trash_entry_then(id.clone(), 1, done))
            .await
            .is_err()
    );
    drop(live);
    assert!(support::backup(&db, instance.root(), &work.join("blocked-backup")).is_err());
    instance.close().await;
    run_git_local(&dir, &work, &["update-ref", "refs/tags/second", &tip])?;
    instance.restart().await?;
    let restored = owner.get_json(&route).await?;
    assert_eq!(restored["tags"], 2);
    assert_eq!(journal(&db).await?, json!([]));
    // Maintenance keeps only Folder History directories in the cache set.
    let caches = db.call("service_git_repos", json!([])).await?;
    assert_eq!(caches, json!([]));
    std::fs::remove_dir_all(instance.root().join("git"))?;
    instance.restart().await?;
    assert_eq!(owner.get_json(&route).await?, restored);
    // Restoring a historical tree only adds a commit. Both the blob and
    // the tree were already charged, even though neither is at the old tip.
    std::fs::write(project.join("file"), "start")?;
    git(&["commit", "-qam", "Restore original contents"], true)?;
    let bytes = git(&["cat-file", "-s", "HEAD"], true)?.parse::<u64>()?;
    git(&["push", "origin", "main"], true)?;
    assert_eq!(
        owner.get_json(&route).await?["size"].as_u64(),
        restored["size"].as_u64().map(|n| n + bytes)
    );
    instance.close().await;
    Ok(())
}

async fn native_files_browser(t: &Ctx) -> Result<()> {
    let work = t.temp("dar-native-browser")?;
    let (source, owner, id, secret) = pilot(&work).await?;
    std::fs::write(work.join("project/README.md"), "Read this\n")?;
    git(&work, &secret, &["add", "."], true)?;
    git(&work, &secret, &["commit", "-qm", "First"], true)?;
    git(&work, &secret, &["push", "origin", "main"], true)?;
    let tip = git(&work, &secret, &["rev-parse", "HEAD"], true)?;
    let browser = Browser::shared().await?;
    let context = browser
        .new_context(ContextOptions::sized(1280, 900))
        .await?;
    let page = context.new_page().await?;
    super::agent_git_support::sign_in_at(&page, &format!("{}/git", source.base), "admin", PASSWORD)
        .await?;
    page.get_by_role("button", "New repository").click().await?;
    let pane = page.get_by_role("complementary", "New repository");
    pane.get_by_role("radio", "Native Git").check().await?;
    pane.get_by_label("Name").fill("Fresh").await?;
    pane.get_by_role("button", "Create").click().await?;
    pane.wait_for_state(State::Detached).await?;
    page.get_by_role("main", "Fresh").wait_for().await?;
    let rows = owner.get_json("/api/v1/git/repositories").await?;
    assert!(
        rows.as_array()
            .unwrap()
            .iter()
            .any(|r| r["name"] == "Fresh" && r["storage"] == "native")
    );
    page.goto(&source.base).await?;
    page.locator(".folder-shelf")
        .get_by_role("button", "Native")
        .click()
        .await?;
    let table = page.get_by_role("table", "Files on main");
    let file = table.get_by_role("link", "README.md");
    file.wait_for().await?;
    let url = file
        .get_attribute("href")
        .await?
        .context("read-only file URL")?;
    assert!(url.contains(&id) && url.contains(&tip));
    assert_eq!(
        page.request()
            .get(&format!("{}{url}", source.base))
            .await?
            .body,
        b"Read this\n"
    );
    page.set_viewport_size(390, 844).await?;
    page.get_by_text("Read-only").wait_for().await?;
    file.wait_for().await?;
    page.get_by_role("link", "Open in Git").click().await?;
    page.get_by_role("main", "Native").wait_for().await?;
    context.close().await?;
    source.close().await;
    Ok(())
}

async fn agent_edit(work: &Path, owner: &Session, me: &str, id: &str) -> Result<(String, String)> {
    let project_id = uuid();
    let thread = uuid();
    owner
        .post(
            "/api/v1/agent/projects",
            &json!({"id":project_id,"name":"Native","sourceType":"files","sourceRef":id}),
        )
        .await?
        .expect(201)?;
    owner
        .post(
            "/api/v1/agent/threads",
            &json!({"id":thread,"projectId":project_id,"title":"Fix"}),
        )
        .await?
        .expect(201)?;
    use std::os::unix::fs::DirBuilderExt;
    let executable = instance::fixture_command(work, "codex", &[])?;
    let home = work.join("codex-home");
    std::fs::DirBuilder::new().mode(0o700).create(&home)?;
    std::fs::write(
        work.join("codex.json"),
        json!({"executable":executable,"home":home,"userId":me,"gitHosts":[]}).to_string(),
    )?;
    let run = super::codex::call_agent(owner,&format!("/threads/{thread}/runs"),
        Some(&json!({"id":uuid(),"messageId":uuid(),"model":"fixture-model","content":"Update the greeting."})),Some(1)).await?;
    super::codex::wait_run(
        owner,
        run["id"].as_str().context("run id")?,
        "completed",
        |_| true,
    )
    .await?;
    Ok((project_id, thread))
}

async fn native_agent_review(t: &Ctx) -> Result<()> {
    let work = t.temp("dar-native-review")?;
    let (source, owner, id, secret) = pilot(&work).await?;
    let git = |args: &[&str]| git(&work, &secret, args, true);
    std::fs::write(work.join("project/greeting.txt"), "First\n")?;
    git(&["add", "."])?;
    git(&["commit", "-qm", "First"])?;
    git(&["push", "origin", "main"])?;
    let first = git(&["rev-parse", "HEAD"])?;
    let db = owner.connect().await?;
    let (writer, _) = super::git_tracker::share_with_reader(&owner, &db, &id, "reviewer").await?;
    let me = writer
        .connect()
        .await?
        .db
        .me()
        .iter()
        .next()
        .context("reviewer")?
        .id;
    let (project, thread) = agent_edit(&work, &writer, &me, &id).await?;
    let branch = format!("/api/v1/agent/threads/{thread}/branch");
    writer.post(&branch, &json!({})).await?.expect(403)?;
    let grant = uuid();
    reducer(|done| {
        db.reducers.grant_access_then(
            grant.clone(),
            id.clone(),
            "reviewer".into(),
            "write".into(),
            2,
            done,
        )
    })
    .await?;

    let file = source
        .root()
        .join("agent-workspaces")
        .join(&me)
        .join(&thread)
        .join("work/greeting.txt");
    let reviewed = std::fs::read(&file)?;
    std::fs::write(&file, "Changed after review")?;
    writer.post(&branch, &json!({})).await?.expect(409)?;
    std::fs::write(&file, reviewed)?;
    assert!(!git(&["ls-remote", "origin"])?.contains("agent/"));

    let browser = Browser::shared().await?;
    let context = browser.new_context_sized(1440, 950).await?;
    let page = context.new_page().await?;
    let url = source.url(&format!("/agent?project={project}&thread={thread}"));
    super::agent_git_support::sign_in_at(&page, &url, "reviewer", PASSWORD).await?;
    page.get_by_role("button", "Show changes").click().await?;
    page.get_by_role("button", "Commit to branch")
        .click()
        .await?;
    let merge = page.get_by_role("button", "Merge into folder");
    merge.wait_for().await?;
    let saved = writer.get_json(&branch).await?;
    let sha = saved["branch"]["sha"].as_str().context("saved branch")?;
    assert_eq!(saved["branch"]["changes"][0]["path"], "greeting.txt");
    let retry = writer
        .post(&branch, &json!({}))
        .await?
        .expect(201)?
        .json()?;
    assert_eq!(retry, saved);
    let finish = format!("/api/v1/files/history/{id}/branches/merge");
    let mut action = json!({"name":format!("agent/{thread}"),"revision":1});
    writer.post(&finish, &action).await?.expect(409)?;
    action["revision"] = saved["revision"].clone();
    reducer(|done| db.reducers.revoke_grant_then(grant.clone(), done)).await?;
    writer.post(&finish, &action).await?.expect(404)?;
    writer.post(&branch, &json!({})).await?.expect(404)?;
    git(&["fetch", "origin"])?;
    assert_eq!(git(&["rev-parse", "origin/main"])?, first);
    assert_eq!(git(&["rev-parse", &format!("origin/agent/{thread}")])?, sha);
    reducer(|done| {
        db.reducers.grant_access_then(
            uuid(),
            id.clone(),
            "reviewer".into(),
            "write".into(),
            3,
            done,
        )
    })
    .await?;
    page.reload().await?;
    merge.click().await?;
    page.get_by_role("button", "Commit to branch")
        .wait_for()
        .await?;
    git(&["fetch", "--prune", "origin"])?;
    assert_eq!(git(&["rev-parse", "origin/main"])?, sha);
    assert_eq!(
        git(&["show", "origin/main:greeting.txt"])?,
        "Updated by Codex fixture."
    );
    assert!(!git(&["ls-remote", "origin"])?.contains("agent/"));
    assert!(writer.get_json(&branch).await?["branch"].is_null());
    context.close().await?;
    source.close().await;
    Ok(())
}

async fn native_project(t: &Ctx) -> Result<()> {
    let work = t.temp("dar-native-project")?;
    let (source, owner, id, secret) = pilot(&work).await?;
    let git = |args: &[&str], ok| git(&work, &secret, args, ok);
    let route = format!("/api/v1/git/repositories/{id}");
    let project = work.join("project");
    let db = owner.connect().await?;
    let me = db.db.me().iter().next().context("me")?.id;
    let (reader, _) = super::git_tracker::share_with_reader(&owner, &db, &id, "readergit").await?;
    reader
        .post("/api/v1/git/repositories", &json!({"name":"Disabled"}))
        .await?
        .expect(404)?;
    let reader_key = create_app_password(&reader, "Reader clone", "read").await?;
    let url = source.url(&format!("/dav/git/{id}.git"));
    run_git(
        &work,
        &work,
        "Grace",
        "reader@example.com",
        "readergit",
        &reader_key,
        &["ls-remote", &url],
        true,
        None,
    )?;
    let legacy = uuid();
    reducer(|done| {
        db.reducers
            .create_folder_then(legacy.clone(), String::new(), "Tracked".into(), done)
    })
    .await?;
    owner
        .post(
            &format!("/api/v1/files/history/{legacy}"),
            &json!({"action":"track"}),
        )
        .await?
        .expect(200)?;
    let repositories = owner.get_json("/api/v1/git/repositories").await?;
    assert_eq!(repositories.as_array().context("repositories")?.len(), 2);
    assert_eq!(
        repositories
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["storage"] == "native")
            .count(),
        1
    );
    let key = work.join("sign");
    assert!(
        std::process::Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-f"])
            .arg(&key)
            .status()?
            .success()
    );
    std::fs::write(
        work.join("allowed"),
        format!(
            "ada@example.com {}",
            std::fs::read_to_string(work.join("sign.pub"))?
        ),
    )?;
    std::fs::write(project.join("greeting.txt"), "First\n")?;
    std::fs::write(project.join("tool"), "echo hello\n")?;
    std::os::unix::fs::symlink("tool", project.join("link"))?;
    git(&["add", "."], true)?;
    git(&["update-index", "--chmod=+x", "tool"], true)?;
    git(
        &[
            "-c",
            "gpg.format=ssh",
            "-c",
            &format!("user.signingkey={}", key.display()),
            "commit",
            "-qS",
            "-m",
            "First",
        ],
        true,
    )?;
    let first = git(&["rev-parse", "HEAD"], true)?;
    let admin = IdentityAdmin::new(&source.base).await?;
    let quota = format!("/users/{me}/storage");
    admin
        .write(&quota, "PUT", Some(&json!({"quota":1})), None)
        .await?
        .expect(200)?;
    git(&["push", "origin", "main"], false)?;
    assert!(git(&["ls-remote", "origin"], true)?.is_empty());
    admin
        .write(&quota, "PUT", Some(&json!({"quota":null})), None)
        .await?
        .expect(200)?;
    git(&["tag", "-a", "v1", "-m", "Release"], true)?;
    git(&["notes", "add", "-m", "A note"], true)?;
    git(
        &[
            "push",
            "--atomic",
            "origin",
            "main",
            "v1",
            "refs/notes/commits",
        ],
        true,
    )?;
    git(
        &[
            "push",
            "--atomic",
            "origin",
            "HEAD:refs/heads/other",
            "HEAD:refs/heads/agent/spoof",
        ],
        false,
    )?;
    assert!(!git(&["ls-remote", "origin"], true)?.contains("other"));
    git(&["push", "origin", ":main"], false)?;
    let current = reader.get_json(&route).await?;
    assert_eq!(current["commit"], first);
    assert_eq!(current["storage"], "native");
    assert_eq!(current["role"], "read");
    run_git(
        &project,
        &work,
        "Grace",
        "reader@example.com",
        "readergit",
        &reader_key,
        &["push", &url, "HEAD:refs/heads/rejected"],
        false,
        None,
    )?;
    assert!(!git(&["ls-remote", "origin"], true)?.contains("rejected"));
    let folder = format!("/api/v1/files/history/{id}");
    let listing = reader.get_json(&format!("{folder}/tree")).await?;
    assert_eq!(listing["commit"], first);
    let content = format!("{folder}/blob?path=greeting.txt&commit={first}&view");
    assert_eq!(reader.get(&content).await?.expect(200)?.text(), "First\n");
    assert_eq!(
        reader
            .get(&format!("{folder}/blob?path=link&commit={first}"))
            .await?
            .expect(200)?
            .text(),
        "tool"
    );
    owner
        .post(
            "/api/v1/files/uploads",
            &json!({"name":"extra","parentId":id,"size":1,"mediaType":"text/plain"}),
        )
        .await?
        .expect(403)?;
    let credentials = app_password(&owner, "DAV boundary", "write").await?;
    let dav = credentials["davUrl"].as_str().context("DAV URL")?;
    let auth = basic_auth(
        "admin",
        credentials["secret"].as_str().context("DAV secret")?,
    );
    let put = dav_request(
        "PUT",
        &format!("{dav}Native/extra"),
        &[("authorization", &auth)],
        Some(b"x".to_vec()),
    )
    .await?;
    assert_eq!(put.status, 403);
    // An empty collection or a missing child would tell sync clients to delete local files.
    for (method, path) in [("PROPFIND", "Native/"), ("GET", "Native/extra")] {
        let reply = dav_request(
            method,
            &format!("{dav}{path}"),
            &[("authorization", &auth), ("depth", "1")],
            None,
        )
        .await?;
        assert_eq!(reply.status, 403);
    }
    owner
        .post(
            &folder,
            &json!({"action":"untrack","revision":current["revision"]}),
        )
        .await?
        .expect(403)?;
    assert!(
        reducer(|done| db
            .reducers
            .create_folder_then(uuid(), id.clone(), "child".into(), done))
        .await
        .is_err()
    );
    let issue = owner
        .post(
            &format!("{route}/issues"),
            &json!({"kind":"issue","title":"A problem"}),
        )
        .await?
        .expect(201)?
        .json()?;
    assert_eq!(issue["number"], 1);
    use std::os::unix::fs::PermissionsExt;
    let (_, thread) = agent_edit(&work, &owner, &me, &id).await?;
    let dir = source
        .root()
        .join("agent-workspaces")
        .join(&me)
        .join(&thread);
    assert!(std::fs::symlink_metadata(dir.join("work/link")).is_err());
    assert_ne!(
        std::fs::metadata(dir.join("work/tool"))?
            .permissions()
            .mode()
            & 0o100,
        0
    );
    let branch = format!("/api/v1/agent/threads/{thread}/branch");
    admin
        .write(&quota, "PUT", Some(&json!({"quota":1})), None)
        .await?
        .expect(200)?;
    owner.post(&branch, &json!({})).await?.expect(507)?;
    assert!(owner.get_json(&branch).await?["branch"].is_null());
    admin
        .write(&quota, "PUT", Some(&json!({"quota":null})), None)
        .await?
        .expect(200)?;
    let staged = owner.post(&branch, &json!({})).await?.expect(201)?.json()?;
    let head = staged["branch"]["name"].as_str().context("Agent branch")?;
    assert_eq!(head, format!("agent/{thread}"));
    assert_eq!(reader.get_json(&route).await?["agentBranches"], 1);
    let branches = reader.get_json(&format!("{route}/branches")).await?;
    assert_eq!(branches["agent"][0]["threadId"], thread);
    assert_eq!(branches["agent"][0]["files"], 1);
    owner
        .post(
            &format!("{route}/issues"),
            &json!({"kind":"pull","title":"Fix","body":"Closes #1","base":"main","head":head}),
        )
        .await?
        .expect(201)?;
    let merge=owner.post(&format!("{route}/merge"),&json!({"base":"main","head":head,"mode":"merge","baseSha":first,"headSha":staged["branch"]["sha"]})).await?.expect(200)?.json()?;
    let main = merge["sha"].as_str().context("merge tip")?;
    assert_eq!(
        reader.get_json(&format!("{route}/issues/2")).await?["state"],
        "merged"
    );
    assert_eq!(
        reader.get_json(&format!("{route}/issues/1")).await?["state"],
        "closed"
    );
    // Main advanced through the web merge. The old workspace cannot republish.
    owner.post(&branch, &json!({})).await?.expect(409)?;
    let updated = owner.get_json(&branch).await?;
    owner
        .post(
            &format!("{folder}/branches/discard"),
            &json!({"name":head,"revision":updated["revision"]}),
        )
        .await?
        .expect(200)?;
    assert!(owner.get_json(&branch).await?["branch"].is_null());
    assert_eq!(reader.get_json(&route).await?["agentBranches"], 0);
    git(&["push", "--force", "origin", "main"], false)?;
    git(&["fetch", "origin"], true)?;
    assert_eq!(
        git(&["show", "origin/main:greeting.txt"], true)?,
        "Updated by Codex fixture."
    );
    assert_eq!(git(&["rev-parse", "origin/main"], true)?, main);
    assert_eq!(reader.get(&content).await?.expect(200)?.text(), "First\n");
    assert_eq!(
        reader.get_json(&format!("{folder}/tree")).await?["commit"],
        main
    );
    assert!(git(&["ls-tree", "origin/main", "tool"], true)?.starts_with("100755"));
    assert!(git(&["ls-tree", "origin/main", "link"], true)?.starts_with("120000"));
    assert!(!source.root().join(format!("git/{id}.git")).exists());
    let saved = source.database()?;
    assert_eq!(
        saved.sql("SELECT * FROM versions").await?[0]["rows"],
        json!([])
    );
    assert_eq!(
        saved.sql("SELECT * FROM file_trees").await?[0]["rows"],
        json!([])
    );
    git(&["checkout", "-qb", "temporary", "origin/main"], true)?;
    std::fs::write(project.join("other"), "review")?;
    git(&["add", "other"], true)?;
    git(&["commit", "-qm", "Review"], true)?;
    git(&["push", "origin", "temporary"], true)?;
    owner
        .post(
            &format!("{route}/issues"),
            &json!({"kind":"pull","title":"Review","base":"main","head":"temporary"}),
        )
        .await?
        .expect(201)?;
    git(&["push", "origin", ":temporary"], true)?;
    let compare = format!("{route}/issues/3/changes");
    let comparison = reader.get_json(&compare).await?;
    assert_eq!(comparison["compare"]["ahead"][0]["subject"], "Review");
    let refs = git(&["ls-remote", "origin"], true)?;
    assert!(!refs.contains("refs/dar/"));
    let empty = owner
        .post("/api/v1/git/repositories", &json!({"name":"Empty"}))
        .await?
        .expect(201)?
        .json()?;
    let empty_id = empty["id"].as_str().context("empty repository")?;
    reducer(|done| {
        db.reducers
            .move_entry_then(id.clone(), String::new(), 2, Some("Renamed".into()), done)
    })
    .await?;
    reducer(|done| db.reducers.trash_entry_then(id.clone(), 3, done)).await?;
    reader.get(&route).await?.expect(404)?;
    reducer(|done| db.reducers.restore_entry_then(id.clone(), 4, done)).await?;
    assert_eq!(reader.get_json(&route).await?["name"], "Renamed");
    let expected = reader.get_json(&route).await?;
    let backup = work.join("backup");
    let marker: Value =
        serde_json::from_slice(&std::fs::read(source.root().join("instance.json"))?)?;
    assert_eq!(marker["format"], "dar-spacetime-v2");
    // Fail after the snapshot has pinned its blobs. The durable token is
    // enough for an operator to abandon the attempt and retry safely.
    let failed = work.join("interrupted");
    let alternates = source
        .root()
        .join(format!("repositories/{id}.git/objects/info/alternates"));
    std::fs::create_dir_all(alternates.parent().unwrap())?;
    std::fs::write(&alternates, b"")?;
    assert!(support::backup(&saved, source.root(), &failed).is_err());
    assert!(!failed.join("complete.json").exists());
    let release: Value = serde_json::from_slice(&std::fs::read(failed.join("pending.json"))?)?;
    support::operator(
        Some(&saved),
        Some(source.root()),
        &[
            "release-backup",
            release["id"].as_str().context("backup id")?,
        ],
    )?;
    std::fs::remove_file(alternates)?;
    support::operator(Some(&saved), Some(source.root()), &["reconcile-storage"])?;
    support::backup(&saved, source.root(), &backup)?;
    let bundle = backup.join(format!("{id}.bundle"));
    assert!(bundle.is_file());
    assert!(!backup.join(format!("{empty_id}.bundle")).exists());
    drop(db);
    source.close().await;
    let port = free_port()?;
    let database_name = format!("dar-native-target-{}", &uuid()[..8]);
    instance::publish_module(&database_name, &format!("http://127.0.0.1:{port}"))?;
    let target = Database::new(&saved.url, &database_name, &saved.token_file)?;
    let mut invalid: Value = serde_json::from_slice(&std::fs::read(backup.join("snapshot.json"))?)?;
    assert_eq!(invalid["format"], support::BACKUP_FORMAT);
    assert_eq!(invalid["grants"][0]["role"], "read");
    invalid["grants"][0]["role"] = json!("owner");
    let error = target
        .call("service_restore", json!([invalid.to_string()]))
        .await
        .unwrap_err();
    assert_eq!(error.code, "invalidInput");
    let root = work.join("restore");
    let misplaced = work.join("misplaced.bundle");
    std::fs::rename(&bundle, &misplaced)?;
    assert!(support::restore(&target, &backup, &root).is_err());
    std::fs::write(&bundle, b"damaged")?;
    assert!(support::restore(&target, &backup, &root).is_err());
    std::fs::rename(&misplaced, &bundle)?;
    // Exercise the original native format without the new conversion fields.
    let mut legacy: Value = serde_json::from_slice(&std::fs::read(backup.join("snapshot.json"))?)?;
    assert_eq!(
        legacy.as_object_mut().unwrap().remove("gitArchives"),
        Some(json!([]))
    );
    legacy["format"] = json!("dar-backup-v15");
    for row in legacy["nativeGit"].as_array_mut().unwrap() {
        assert_eq!(
            row.as_object_mut().unwrap().remove("converted"),
            Some(json!(false))
        );
    }
    let text = legacy.to_string();
    std::fs::write(backup.join("snapshot.json"), &text)?;
    std::fs::write(
        backup.join("complete.json"),
        json!({"format":"dar-backup-v1",
        "snapshotDigest":dar_acceptance::sha256_hex(&text)})
        .to_string(),
    )?;
    support::restore(&target, &backup, &root)?;
    let restored = Instance::start(InstanceConfig {
        port,
        database_name,
        root,
        ..Default::default()
    })
    .await?;
    let reader = login_as(&restored.base, "readergit", PASSWORD).await?;
    let actual = reader.get_json(&route).await?;
    for key in [
        "name",
        "role",
        "size",
        "revision",
        "commit",
        "openIssues",
        "openPulls",
    ] {
        assert_eq!(actual[key], expected[key], "{key}");
    }
    assert_eq!(reader.get_json(&compare).await?, comparison);
    let admin = login(&restored.base).await?;
    assert_eq!(
        admin
            .get_json(&format!("/api/v1/git/repositories/{empty_id}"))
            .await?["commits"],
        0
    );
    assert_eq!(
        admin
            .connect()
            .await?
            .db
            .my_usage()
            .iter()
            .next()
            .context("restored usage")?
            .used,
        expected["size"].as_f64().unwrap()
    );
    let secret = create_app_password(&reader, "Restore", "read").await?;
    let read = |cwd: &Path, args: &[&str]| {
        run_git(
            cwd,
            &work,
            "Ada",
            "ada@example.com",
            "readergit",
            &secret,
            args,
            true,
            None,
        )
        .map(|r| r.out)
    };
    let url = restored.url(&format!("/dav/git/{id}.git"));
    read(&work, &["clone", "-q", &url, "recovered"])?;
    let clone = work.join("recovered");
    assert_eq!(read(&clone, &["ls-remote", "origin"])?, refs);
    read(
        &clone,
        &[
            "-c",
            &format!(
                "gpg.ssh.allowedSignersFile={}",
                work.join("allowed").display()
            ),
            "verify-commit",
            &first,
        ],
    )?;
    read(
        &clone,
        &["fetch", "origin", "refs/notes/commits:refs/notes/commits"],
    )?;
    assert_eq!(read(&clone, &["notes", "show", &first])?, "A note");
    restored.close().await;
    Ok(())
}

async fn owner_conversion(t: &Ctx) -> Result<()> {
    let work = t.temp("dar-convert")?;
    let source = Instance::isolated(&work, "dar-convert", InstanceConfig::default(), true).await?;
    session::setup_admin(&source.base).await?;
    let owner = login(&source.base).await?;
    let db = source.database()?;
    let live = owner.connect().await?;
    let id = uuid();
    let file = super::git_tracker::create_tracker_repo(&owner, &live, &id).await?;
    let (reader, _) = super::git_tracker::share_with_reader(&owner, &live, &id, "gitguest").await?;
    let route = format!("/api/v1/git/repositories/{id}");
    let action = format!("{route}/conversion");
    let archive = format!("{action}/archive");
    let issues = format!("{route}/issues");
    let allowed = work.join("allowed");
    let run = |step: &str, extra: &[&str]| -> Result<Value> {
        let mut args = vec!["git-convert", step, &id];
        args.extend_from_slice(extra);
        let text = support::operator_env(
            Some(&db),
            Some(source.root()),
            &[("DAR_GIT_ALLOWED_SIGNERS", allowed.to_str().unwrap())],
            &args,
        )
        .context(format!("conversion step {step}"))?;
        Ok(serde_json::from_str(&text)?)
    };
    let approve = async || -> Result<Value> {
        let status = owner.get_json(&action).await?;
        let consent = json!({"action":"approve","sourceGeneration":status["sourceGeneration"],
            "revision":status["revision"],"acceptReadOnlyFiles":true});
        reader.post(&action, &consent).await?.expect(403)?;
        Ok(owner.post(&action, &consent).await?.expect(200)?.json()?)
    };
    // A grant on the repository survives conversion. A direct grant or a
    // live link on a child would lose its meaning in the private archive.
    let grant = uuid();
    reducer(|done| {
        live.reducers.grant_access_then(
            grant.clone(),
            file.file_id.clone(),
            "gitguest".into(),
            "write".into(),
            1,
            done,
        )
    })
    .await?;
    let link = uuid();
    let (_, digest) = support::create_opaque_token();
    let expires = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as f64
        + 600_000.0;
    reducer(|done| {
        live.reducers.create_public_share_then(
            link.clone(),
            file.file_id.clone(),
            digest.clone(),
            expires,
            2,
            done,
        )
    })
    .await?;
    assert_eq!(
        run("inspect", &[])?["blockers"],
        json!(["childGrant", "publicLink"])
    );
    assert!(approve().await.is_err());
    reducer(|done| live.reducers.revoke_public_share_then(link.clone(), done)).await?;
    reducer(|done| live.reducers.revoke_grant_then(grant.clone(), done)).await?;
    let dry = run("inspect", &[])?;
    assert_eq!(dry["pendingPins"], 1);
    assert_eq!(dry, {
        let mut next = run("inspect", &[])?;
        next["disk"] = dry["disk"].clone();
        next
    });
    assert_eq!(dry["blockers"], json!([]));
    assert_eq!(
        dry["quota"]["projectedUsed"].as_u64().unwrap(),
        dry["quota"]["used"].as_u64().unwrap() + dry["quota"]["nativeBytes"].as_u64().unwrap()
    );
    assert!(!source.root().join(format!("git/{id}.git")).exists());
    let before = work.join("before");
    let dir = before.to_str().unwrap();
    assert!(run("prepare", &[dir]).is_err());
    assert!(!before.exists());
    let admin = IdentityAdmin::new(&source.base).await?;
    let quota = format!("/users/{}/storage", dry["ownerId"].as_str().unwrap());
    let limit = dry["quota"]["projectedUsed"].as_u64().unwrap() - 1;
    admin
        .write(&quota, "PUT", Some(&json!({"quota":limit})), None)
        .await?
        .expect(200)?;
    assert_eq!(run("inspect", &[])?["blockers"], json!(["quotaExceeded"]));
    let choice = approve().await?;
    assert!(run("prepare", &[dir]).is_err());
    assert!(!before.exists());
    admin
        .write(&quota, "PUT", Some(&json!({"quota":null})), None)
        .await?
        .expect(200)?;
    owner
        .post(
            &action,
            &json!({"action":"withdraw","generation":choice["generation"]}),
        )
        .await?
        .expect(200)?;
    assert!(run("prepare", &[dir]).is_err());
    assert!(!before.exists());
    run("cancel", &[])?;
    approve().await?;
    assert_eq!(run("prepare", &[dir])?["stage"], "prepared");
    assert_eq!(run("inspect", &[])?["pendingPins"], 0);
    let checked = run("verify", &[])?;
    assert_eq!(checked["verification"]["refs"], dry["projectedRefs"]);
    let manifest = before.join("complete.json");
    let complete = std::fs::read(&manifest)?;
    std::fs::write(&manifest, b"{}")?;
    assert!(run("switch", &[dir]).is_err());
    assert_eq!(run("status", &[])?["stage"], "verified");
    std::fs::write(&manifest, complete)?;
    owner
        .post(
            &issues,
            &json!({"kind":"issue","title":"Keep the conversation"}),
        )
        .await?
        .expect(201)?;
    assert!(run("switch", &[dir]).is_err());
    assert_eq!(run("status", &[])?["stage"], "stale");
    run("cancel", &[])?;
    let second = work.join("second");
    let second = second.to_str().unwrap();
    approve().await?;
    run("prepare", &[second])?;
    run("verify", &[])?;
    let desktop_key = create_app_password(&owner, "Conversion observer", "read").await?;
    let client = session::client();
    let request = |operation: &str| {
        client
            .post(source.url(&format!("/api/v1/files/desktop/{operation}")))
            .basic_auth("admin", Some(&desktop_key))
    };
    let identity: Value = request("profile")
        .json(&json!({}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let scan = || request("manifest").json(&identity).send();
    let changes = |page: &Value| {
        let mut query = identity.clone();
        query["cursor"] = page["cursor"].clone();
        request("changes").json(&query).send()
    };
    let has_child = |page: &Value| {
        page["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["id"] == file.file_id)
    };
    let initial: Value = scan().await?.error_for_status()?.json().await?;
    assert!(has_child(&initial));
    let browser = Browser::shared().await?;
    let context = browser
        .new_context(ContextOptions::sized(1100, 820))
        .await?;
    let page = context.new_page().await?;
    super::agent_git_support::sign_in_at(
        &page,
        &format!("{}/?folder={id}", source.base),
        "admin",
        PASSWORD,
    )
    .await?;
    page.get_by_role("button", "README.md").click().await?;
    let editor = page.get_by_role("region", "Editor for README.md");
    editor.get_by_text("All changes saved").wait_for().await?;
    assert!(
        support::operator_env(
            Some(&db),
            Some(source.root()),
            &[
                ("DAR_DEVELOPMENT", "1"),
                ("DAR_TEST_GIT_CRASH", "converted-directory")
            ],
            &["git-convert", "switch", &id, second]
        )
        .is_err()
    );
    assert_eq!(run("status", &[])?["stage"], "switching");
    let draft = editor.get_by_label("File contents");
    draft.fill("Keep this local edit").await?;
    assert!(
        reducer(|done| live.reducers.create_folder_then(
            uuid(),
            id.clone(),
            "blocked".into(),
            done
        ))
        .await
        .is_err()
    );
    assert!(
        owner
            .post(&issues, &json!({"kind":"issue","title":"Not yet"}))
            .await?
            .status
            >= 400
    );
    assert_eq!(run("switch", &[second])?["stage"], "observing");
    assert_eq!(
        changes(&initial)
            .await?
            .error_for_status()?
            .json::<Value>()
            .await?["reset"],
        true
    );
    let converted: Value = scan().await?.error_for_status()?.json().await?;
    assert!(!has_child(&converted));
    editor
        .get_by_role("button", "Retry save")
        .wait_for()
        .await?;
    assert_eq!(draft.input_value().await?, "Keep this local edit");
    page.wait_for_function("() => Object.keys(sessionStorage).some(k => k.startsWith('dar.file-draft.') && sessionStorage[k].includes('Keep this local edit'))").await?;
    context.close().await?;
    assert_eq!(run("rollback", &[])?["stage"], "rolledBack");
    assert_eq!(
        changes(&converted)
            .await?
            .error_for_status()?
            .json::<Value>()
            .await?["reset"],
        true
    );
    assert!(has_child(&scan().await?.error_for_status()?.json().await?));
    let history = format!("/api/v1/files/history/{id}");
    assert_eq!(
        owner.get_json(&history).await?["status"]["changes"],
        json!([])
    );
    assert_eq!(run("inspect", &[])?["quota"]["used"], dry["quota"]["used"]);

    let secret = create_app_password(&owner, "Convert", "write").await?;
    let url = source.url(&format!("/dav/git/{id}.git"));
    let git = |args: &[&str], ok| git(&work, &secret, args, ok);
    git(&["clone", "-q", &url, "project"], true)?;
    let project = work.join("project");
    let key = work.join("key");
    assert!(
        std::process::Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-f"])
            .arg(&key)
            .status()?
            .success()
    );
    std::fs::write(
        &allowed,
        format!(
            "ada@example.com {}",
            std::fs::read_to_string(work.join("key.pub"))?
        ),
    )?;
    std::fs::write(project.join("tool"), "echo hello\n")?;
    std::os::unix::fs::symlink("tool", project.join("link"))?;
    git(&["add", "."], true)?;
    git(&["update-index", "--chmod=+x", "tool"], true)?;
    git(
        &[
            "-c",
            "gpg.format=ssh",
            "-c",
            &format!("user.signingkey={}", key.display()),
            "commit",
            "-qS",
            "-m",
            "Signed",
        ],
        true,
    )?;
    git(
        &[
            "-c",
            "gpg.format=ssh",
            "-c",
            &format!("user.signingkey={}", key.display()),
            "tag",
            "-s",
            "v1",
            "-m",
            "Signed tip",
        ],
        true,
    )?;
    git(&["push", "-q", "origin", "main", "v1"], true)?;
    git(&["checkout", "-qb", "feature"], true)?;
    std::fs::write(project.join("README.md"), "feature\n")?;
    git(&["commit", "-qam", "feature"], true)?;
    git(&["push", "-q", "origin", "feature"], true)?;
    owner
        .post(
            &issues,
            &json!({"kind":"pull","title":"Review","base":"main","head":"feature"}),
        )
        .await?
        .expect(201)?;
    reader
        .post(
            &format!("{issues}/1/comments"),
            &json!({"body":"From the reader"}),
        )
        .await?
        .expect(201)?;
    let issue = reader.get_json(&format!("{issues}/1")).await?;
    let compare = format!("{issues}/2/changes");
    let changes = reader.get_json(&compare).await?;
    let original = owner.get_json(&route).await?;
    let refs = git(&["ls-remote", "origin"], true)?;
    let third = work.join("third");
    let third = third.to_str().unwrap();
    let projected = run("inspect", &[])?["quota"]["projectedUsed"]
        .as_f64()
        .unwrap();
    let choice = approve().await?;
    run("prepare", &[third])?;
    // The same bytes must fail verification without the trusted SSH public key.
    let trusted = std::fs::read(&allowed)?;
    std::fs::write(&allowed, b"")?;
    assert!(run("verify", &[]).is_err());
    assert_eq!(run("status", &[])?["stage"], "prepared");
    std::fs::write(&allowed, trusted)?;
    let proof = run("verify", &[])?;
    assert_eq!(
        proof["verification"]["signatures"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let browser = Browser::shared().await?;
    let context = browser
        .new_context(ContextOptions::sized(1100, 820))
        .await?;
    let page = context.new_page().await?;
    super::agent_git_support::sign_in_at(
        &page,
        &format!("{}/?folder={id}", source.base),
        "admin",
        PASSWORD,
    )
    .await?;
    page.get_by_text("README.md").first().wait_for().await?;
    assert_eq!(run("switch", &[third])?["stage"], "observing");
    page.get_by_role("table", "Files on main")
        .wait_for()
        .await?;
    context.close().await?;
    git(&["fetch", "origin"], true)?;
    assert_eq!(git(&["ls-remote", "origin"], true)?, refs);
    let now = owner.get_json(&route).await?;
    assert_eq!(now["clone"], original["clone"]);
    assert_eq!(
        git(
            &["ls-remote", now["clone"]["alias"].as_str().unwrap()],
            true
        )?,
        refs
    );
    assert_eq!(reader.get_json(&format!("{issues}/1")).await?, issue);
    assert_eq!(reader.get_json(&compare).await?, changes);
    reader.get(&archive).await?.expect(403)?;
    assert_eq!(
        owner
            .get(&format!("{archive}?versionId={}", file.id))
            .await?
            .expect(200)?
            .text(),
        "# Tracker\n"
    );
    let preserved = owner.get_json(&archive).await?;
    assert!(
        preserved["files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["id"] == file.file_id)
    );
    git(&["push", "origin", "HEAD:refs/heads/blocked"], false)?;
    assert!(
        owner
            .post(&issues, &json!({"kind":"issue","title":"Read only"}))
            .await?
            .status
            >= 400
    );
    let observed = work.join("observe");
    let backup = observed.to_str().unwrap();
    run("observe", &[backup])?;
    let target_root = work.join("recovered");
    let restored = target_root.to_str().unwrap();
    let confirm = json!({"action":"confirm","generation":choice["generation"],"cloneFetched":true,
        "historyChecked":true,"discussionsChecked":true});
    owner.post(&action, &confirm).await?.expect(200)?;
    assert!(run("enable", &[backup, restored]).is_err());
    let port = free_port()?;
    let database_name = format!("dar-convert-cold-{}", &uuid()[..8]);
    instance::publish_module(&database_name, &format!("http://127.0.0.1:{port}"))?;
    let target = Database::new(&db.url, &database_name, &db.token_file)?;
    let mut bad: Value = serde_json::from_slice(&std::fs::read(observed.join("snapshot.json"))?)?;
    bad["gitArchives"][0]["conversion"]["ownerId"] = json!(uuid());
    assert_eq!(
        target
            .call("service_restore", json!([bad.to_string()]))
            .await
            .unwrap_err()
            .code,
        "invalidInput"
    );
    support::restore(&target, &observed, &target_root)?;
    let recovered = Instance::start(InstanceConfig {
        port,
        database_name,
        root: target_root.clone(),
        ..Default::default()
    })
    .await?;
    let cold = login(&recovered.base).await?;
    assert_eq!(cold.get_json(&archive).await?, preserved);
    assert_eq!(
        cold.connect()
            .await?
            .db
            .my_usage()
            .iter()
            .next()
            .context("converted usage")?
            .used,
        projected
    );
    assert_eq!(cold.get_json(&route).await?["commit"], now["commit"]);
    assert_eq!(
        login_as(&recovered.base, "gitguest", PASSWORD)
            .await?
            .get_json(&compare)
            .await?,
        changes
    );
    recovered.close().await;
    assert_eq!(run("enable", &[backup, restored])?["stage"], "enabled");
    git(&["push", "-q", "origin", "HEAD:refs/heads/latest"], true)?;
    owner
        .post(&issues, &json!({"kind":"issue","title":"Acknowledged"}))
        .await?
        .expect(201)?;
    let recovery = work.join("recovery");
    assert_eq!(
        run("rollback", &[recovery.to_str().unwrap()])?["stage"],
        "frozen"
    );
    assert!(git(&["ls-remote", "origin"], true)?.contains("refs/heads/latest"));
    git(&["push", "origin", "HEAD:refs/heads/refused"], false)?;
    let snapshot: Value = serde_json::from_slice(&std::fs::read(recovery.join("snapshot.json"))?)?;
    assert_eq!(snapshot["tracker"]["issues"].as_array().unwrap().len(), 3);
    assert!(
        snapshot["nativeGit"][0]["refs"]
            .as_str()
            .unwrap()
            .contains("refs/heads/latest")
    );
    assert_eq!(owner.get_json(&archive).await?, preserved);
    let port = free_port()?;
    let database_name = format!("dar-frozen-{}", &uuid()[..8]);
    instance::publish_module(&database_name, &format!("http://127.0.0.1:{port}"))?;
    let target = Database::new(&db.url, &database_name, &db.token_file)?;
    let root = work.join("repair");
    support::restore(&target, &recovery, &root)?;
    let repair = Instance::start(InstanceConfig {
        port,
        database_name,
        root,
        ..Default::default()
    })
    .await?;
    let repaired = login(&repair.base).await?;
    assert_eq!(
        repaired.get_json(&action).await?["conversion"]["stage"],
        "frozen"
    );
    assert_eq!(
        repaired.get_json(&format!("{issues}/3")).await?,
        owner.get_json(&format!("{issues}/3")).await?
    );
    assert_eq!(repaired.get_json(&archive).await?, preserved);
    let secret = create_app_password(&repaired, "Recovered clone", "read").await?;
    assert!(
        self::git(
            &work,
            &secret,
            &["ls-remote", &repair.url(&format!("/dav/git/{id}.git"))],
            true
        )?
        .contains("refs/heads/latest")
    );
    repair.close().await;
    drop(live);
    source.close().await;
    Ok(())
}
