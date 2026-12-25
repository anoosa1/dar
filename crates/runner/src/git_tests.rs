use super::*;

const THREAD: &str = "00000000-0000-4000-8000-000000000001";
const TURN: &str = "00000000-0000-4000-8000-000000000002";

struct Place {
    _dir: tempfile::TempDir,
    root: PathBuf,
    git: Git,
}

/// A repository with a submodule, both with one commit.
async fn place() -> Place {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let environment: BTreeMap<OsString, OsString> = [
        ("PATH", std::env::var_os("PATH").unwrap()),
        ("HOME", root.clone().into()),
        ("GIT_CONFIG_NOSYSTEM", "1".into()),
        ("GIT_AUTHOR_NAME", "A".into()),
        ("GIT_AUTHOR_EMAIL", "a@localhost".into()),
        ("GIT_COMMITTER_NAME", "A".into()),
        ("GIT_COMMITTER_EMAIL", "a@localhost".into()),
    ]
    .map(|(k, v)| (k.into(), v))
    .into();
    let git = Git {
        environment: Arc::new(environment),
    };
    for name in ["sub", "work"] {
        let folder = root.join(name);
        std::fs::create_dir(&folder).unwrap();
        git.run(&folder, &["init", "-q", "-b", "main"])
            .await
            .unwrap();
        std::fs::write(folder.join("a.txt"), "one\ntwo\n").unwrap();
        std::fs::write(folder.join(".gitignore"), "ignored\n").unwrap();
        git.run(&folder, &["add", "."]).await.unwrap();
        git.run(&folder, &["commit", "-qm", "first"]).await.unwrap();
    }
    let work = root.join("work");
    let source = root.join("sub").to_string_lossy().into_owned();
    let args = [
        "-c",
        "protocol.file.allow=always",
        "submodule",
        "add",
        "-q",
        &source,
        "sub",
    ];
    git.run(&work, &args).await.unwrap();
    git.run(&work, &["commit", "-qm", "sub"]).await.unwrap();
    Place {
        _dir: dir,
        root,
        git,
    }
}

#[tokio::test]
async fn a_turn_is_counted_shown_and_undone_also_in_submodules() {
    let p = place().await;
    let work = p.root.join("work");
    std::fs::write(work.join("draft.txt"), "mine\n").unwrap();
    std::fs::write(work.join("a.txt"), "one\nstaged\n").unwrap();
    p.git.run(&work, &["add", "a.txt"]).await.unwrap();
    let staged = p.git.run(&work, &["diff", "--cached"]).await.unwrap();

    assert!(p.git.before(&work, THREAD, TURN).await);
    std::fs::write(work.join("a.txt"), "one\nagent\n").unwrap();
    std::fs::remove_file(work.join("draft.txt")).unwrap();
    std::fs::create_dir(work.join("new")).unwrap();
    std::fs::write(work.join("new/b.txt"), "b\n").unwrap();
    std::fs::write(work.join("ignored"), "x\n").unwrap();
    std::fs::write(work.join("sub/a.txt"), "one\ntwo\nthree\n").unwrap();
    let changed = p.git.after(&work, THREAD, TURN).await;
    assert_eq!((changed.files, changed.added, changed.removed), (4, 3, 2));
    assert!(changed.checkpoint);

    let scope = ChangeScope::Turn {
        turn_id: TURN.into(),
    };
    let shown = p
        .git
        .changes(&work, THREAD, &Workspace::default(), &scope)
        .await
        .unwrap();
    let paths: Vec<&str> = shown["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, ["a.txt", "draft.txt", "new/b.txt", "sub/a.txt"]);
    assert_eq!(shown["files"][2]["change"], "added");
    assert_eq!(
        shown["files"][3]["diff"],
        "@@ -1,2 +1,3 @@\n one\n two\n+three\n"
    );

    let undone = p.git.restore(&work, THREAD, TURN).await.unwrap();
    assert_eq!(undone["files"], 4);
    let read = |path: &str| std::fs::read_to_string(work.join(path)).unwrap_or_default();
    assert_eq!(read("a.txt"), "one\nstaged\n");
    assert_eq!(read("draft.txt"), "mine\n");
    assert_eq!(read("sub/a.txt"), "one\ntwo\n");
    assert!(!work.join("new").exists());
    assert_eq!(read("ignored"), "x\n");
    // What the user had staged is as it was.
    let now = p.git.run(&work, &["diff", "--cached"]).await.unwrap();
    assert_eq!(now, staged);

    p.git.forget(&work, THREAD).await;
    let left = p
        .git
        .run(&work, &["for-each-ref", "refs/dar"])
        .await
        .unwrap();
    assert_eq!(left, "");
}

#[tokio::test]
async fn a_worktree_brings_its_submodules_and_goes_away() {
    let p = place().await;
    let work = p.root.join("work");
    let root = p.root.join("trees");
    let wanted = Workspace {
        worktree: true,
        ..Workspace::default()
    };
    let made = p
        .git
        .add_worktree(&work, &root, THREAD, &wanted)
        .await
        .unwrap();
    let path = PathBuf::from(made.path.as_ref().unwrap());
    assert_eq!(made.branch.as_deref(), Some("dar/00000000"));
    assert!(path.starts_with(&root));
    assert_eq!(
        std::fs::read_to_string(path.join("sub/a.txt")).unwrap(),
        "one\ntwo\n"
    );
    let outside = p.git.outside(&path).await;
    assert!(outside.contains(&work.join(".git")), "{outside:?}");
    let status = p.git.status(&path).await;
    assert_eq!(
        (&status["branch"], &status["files"]),
        (&json!("dar/00000000"), &json!(0))
    );

    p.git
        .remove_worktree(&work, &path, made.branch.as_deref())
        .await;
    assert!(!path.exists());
    let branches = p
        .git
        .run(&work, &["branch", "--format=%(refname:short)"])
        .await
        .unwrap();
    assert_eq!(branches, "main");
}

#[tokio::test]
async fn a_worktree_can_have_a_named_branch() {
    let p = place().await;
    let work = p.root.join("work");
    let root = p.root.join("trees");
    let named = |name: &str| Workspace {
        worktree: true,
        branch: Some(name.into()),
        ..Workspace::default()
    };
    for bad in ["-d", "a..b", "a b"] {
        let made = p.git.add_worktree(&work, &root, THREAD, &named(bad)).await;
        assert_eq!(made.unwrap_err().code, "invalidInput", "{bad}");
    }
    let wanted = named("fix/names");
    let made = p.git.add_worktree(&work, &root, THREAD, &wanted).await;
    assert_eq!(made.unwrap().branch.as_deref(), Some("fix/names"));
}

#[tokio::test]
async fn a_change_in_the_same_instant_as_the_index_is_seen() {
    let p = place().await;
    let work = p.root.join("work");
    // Git also looks at the time of the last change, which cannot be set.
    let args = ["config", "core.trustctime", "false"];
    p.git.run(&work, &args).await.unwrap();
    let instant = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
    let stamp = |path: PathBuf| {
        let file = std::fs::File::options().write(true).open(path).unwrap();
        file.set_modified(instant).unwrap();
    };
    stamp(work.join("a.txt"));
    p.git.run(&work, &["add", "."]).await.unwrap();
    // As long as before, and at the same time.
    std::fs::write(work.join("a.txt"), "changed\n").unwrap();
    stamp(work.join("a.txt"));
    stamp(work.join(".git/index"));
    let workspace = Workspace::default();
    let shown = p
        .git
        .changes(&work, THREAD, &workspace, &ChangeScope::Uncommitted)
        .await
        .unwrap();
    assert_eq!(shown["files"][0]["path"], "a.txt", "{shown:#}");
}

#[tokio::test]
async fn changes_are_committed_or_discarded() {
    let p = place().await;
    let work = p.root.join("work");
    std::fs::write(work.join("a.txt"), "changed\n").unwrap();
    std::fs::write(work.join("b.txt"), "new\n").unwrap();
    let workspace = Workspace::default();
    let shown = p
        .git
        .changes(&work, THREAD, &workspace, &ChangeScope::Uncommitted)
        .await
        .unwrap();
    assert_eq!(shown["files"].as_array().unwrap().len(), 2);
    let paths = vec!["b.txt".to_owned()];
    p.git
        .act(&work, GitAction::Discard { paths })
        .await
        .unwrap();
    assert!(!work.join("b.txt").exists());
    let message = "change".to_owned();
    p.git
        .act(
            &work,
            GitAction::Commit {
                message,
                paths: Vec::new(),
            },
        )
        .await
        .unwrap();
    assert_eq!(p.git.status(&work).await["files"], 0);
    let name = "--force".to_owned();
    assert!(p.git.act(&work, GitAction::Switch { name }).await.is_err());
    let error = p.git.act(&work, GitAction::Push).await.unwrap_err();
    assert_eq!(error.code, "gitFailed");
}

#[test]
fn binary_and_deleted_files_have_names() {
    let text = "diff --git a/x y.png b/x y.png\nnew file mode 100644\nindex 0..1\nBinary files /dev/null and b/x y.png differ\n\
                diff --git a/gone b/gone\ndeleted file mode 100644\n--- a/gone\n+++ /dev/null\n@@ -1 +0,0 @@\n-x\n";
    let files = parse_diff(text);
    assert_eq!(
        (files[0].path.as_str(), files[0].change),
        ("x y.png", Change::Added)
    );
    assert_eq!(
        (files[1].path.as_str(), files[1].change),
        ("gone", Change::Deleted)
    );
    assert_eq!(files[1].diff, "@@ -1 +0,0 @@\n-x\n");
}
