//! Conversion always exports afresh. Neither a populated cache nor a previous
//! successful check is evidence for the bytes we are about to publish.
use super::*;
use sha2::{Digest, Sha256};
use std::os::unix::fs::{DirBuilderExt, MetadataExt};

struct Scratch(PathBuf);
impl Scratch {
    fn new(parent: &Path) -> Result<Self> {
        let path = parent.join(format!("dar-export-{}", crate::root::uuid()));
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&path)
            .map_err(disk)?;
        Ok(Self(path))
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

use crate::staging::available;

/// Refuse links anywhere in the stage, including borrowed loose objects.
fn allocated(path: &Path, durable: bool) -> Result<u64> {
    let m = fs::symlink_metadata(path).map_err(disk)?;
    let mut bytes = m.blocks() * 512;
    if m.is_dir() {
        for entry in fs::read_dir(path).map_err(disk)? {
            bytes += allocated(&entry.map_err(disk)?.path(), durable)?;
        }
    } else if !m.is_file() || m.nlink() != 1 {
        return Err(recovery_required());
    }
    if durable {
        File::open(path).and_then(|f| f.sync_all()).map_err(disk)?;
    }
    Ok(bytes)
}

struct Export {
    scratch: Scratch,
    refs: Refs,
    made: Materialized,
    signed: Vec<(&'static str, String)>,
    tips: Vec<String>,
    used: u64,
}

impl Export {
    async fn build(repos: &Repositories, parent: &Path, source: &Value) -> Result<Self> {
        let scratch = Scratch::new(parent)?;
        let dir = &scratch.0;
        git(dir, &["init", "--bare", "-q", "-b", "main", path_str(dir)]).await?;
        let export: GitExport =
            serde_json::from_value(source["export"].clone()).map_err(|_| mismatch())?;
        let mut signed = Vec::new();
        for commit in &export.commits {
            if let (Some(sha), Some(raw)) = (&commit.sha, &commit.raw) {
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(raw)
                    .map_err(|_| mismatch())?;
                if header_of(&bytes)
                    .iter()
                    .any(|line| line.starts_with("gpgsig ") || line.starts_with("gpgsig-sha256 "))
                {
                    signed.push(("verify-commit", sha.clone()));
                }
            }
        }
        for tag in &export.tags {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(&tag.raw)
                .map_err(|_| mismatch())?;
            if bytes
                .split(|b| *b == b'\n')
                .any(|line| line.starts_with(b"-----BEGIN ") && line.ends_with(b"SIGNATURE-----"))
            {
                signed.push(("verify-tag", tag.sha.clone()));
            }
        }
        signed.sort_unstable();
        let (main, made) = repos.rebuild(dir, export).await?;
        let mut refs: Refs =
            serde_json::from_value(source["refs"].clone()).map_err(|_| mismatch())?;
        if let Some(sha) = main {
            if refs
                .insert(MAIN_REF.into(), sha.clone())
                .is_some_and(|old| old != sha)
            {
                return Err(mismatch());
            }
        }
        let tips: Vec<String> =
            serde_json::from_value(source["tips"].clone()).map_err(|_| mismatch())?;
        for tip in &tips {
            if !is_sha(tip) {
                return Err(mismatch());
            }
            git(
                dir,
                &[
                    "--git-dir",
                    path_str(dir),
                    "cat-file",
                    "-e",
                    &format!("{tip}^{{commit}}"),
                ],
            )
            .await
            .map_err(|_| mismatch())?;
            refs.insert(format!("refs/dar/keep/{tip}"), tip.clone());
        }
        repos.set_refs(dir, &refs).await?;
        if source["archive"].is_object() {
            verify_main(dir, &source["archive"], &made, refs.contains_key(MAIN_REF)).await?;
        }
        let used = reachable(dir, &[("GIT_DIR", path_str(dir))], &refs, None).await?;
        Ok(Self {
            scratch,
            refs,
            made,
            signed,
            tips,
            used,
        })
    }

    async fn stage(&self, stage: &Path, generation: &str) -> Result<()> {
        init(stage, generation).await?;
        if !self.refs.is_empty() {
            git(
                stage,
                &[
                    "-c",
                    "protocol.file.allow=always",
                    "--git-dir",
                    path_str(stage),
                    "fetch",
                    "--no-write-fetch-head",
                    "--no-tags",
                    "--no-auto-maintenance",
                    path_str(&self.scratch.0),
                    "+refs/*:refs/*",
                ],
            )
            .await?;
        }
        allocated(stage, true)?;
        Ok(())
    }

    async fn verify(&self, stage: &Path, generation: &str) -> Result<Value> {
        allocated(stage, false)?;
        check_layout(stage.parent().ok_or_else(mismatch)?, stage, generation)?;
        if actual_refs(stage).await? != self.refs {
            return Err(mismatch());
        }
        git(
            stage,
            &[
                "--git-dir",
                path_str(stage),
                "fsck",
                "--full",
                "--no-dangling",
            ],
        )
        .await?;
        let objects = async |dir: &Path| -> Result<Vec<String>> {
            let mut ids = lines(
                &git(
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
                .await?
                .stdout,
            );
            ids.sort_unstable();
            Ok(ids)
        };
        let ids = objects(&self.scratch.0).await?;
        if ids != objects(stage).await? {
            return Err(mismatch());
        }
        let tree = async |dir: &Path| -> Result<Vec<u8>> {
            if !self.refs.contains_key(MAIN_REF) {
                return Ok(vec![]);
            }
            Ok(git(
                dir,
                &[
                    "--git-dir",
                    path_str(dir),
                    "ls-tree",
                    "-r",
                    "-t",
                    "-z",
                    MAIN_REF,
                ],
            )
            .await?
            .stdout)
        };
        let main = tree(&self.scratch.0).await?;
        if main != tree(stage).await? {
            return Err(mismatch());
        }
        // Git verifies SSH signatures against the operator's trust file and
        // OpenPGP signatures against the selected keyring. Missing keys fail closed.
        let signers = std::env::var("DAR_GIT_ALLOWED_SIGNERS").unwrap_or_default();
        let keyring = std::env::var("GNUPGHOME").ok();
        for (kind, sha) in &self.signed {
            let mut args = vec!["--git-dir", path_str(stage)];
            let config = format!("gpg.ssh.allowedSignersFile={signers}");
            if !signers.is_empty() {
                args.extend(["-c", &config]);
            }
            args.extend([*kind, sha]);
            let env = keyring
                .as_deref()
                .map(|v| ("GNUPGHOME", v))
                .into_iter()
                .collect::<Vec<_>>();
            git_full(
                &self.scratch.0,
                &args,
                &env,
                b"",
                false,
                Duration::from_secs(60),
            )
            .await
            .map_err(|_| {
                AppError::with(
                    "invalidSignature",
                    409,
                    "Signature verification failed. Check DAR_GIT_ALLOWED_SIGNERS or GNUPGHOME.",
                )
            })?;
        }
        self.test_client(stage).await?;
        Ok(
            json!({"refs":self.refs,"used":self.used,"objects":ids.len(),
            "objectsSha256":format!("{:x}",Sha256::digest(ids.join("\n"))),
            "mainTreeSha256":format!("{:x}",Sha256::digest(main)),
            "signatures":self.signed,"pullTips":self.tips,"fsck":true,"clone":true,"fetch":true}),
        )
    }

    async fn test_client(&self, stage: &Path) -> Result<u64> {
        let temp = Scratch::new(self.scratch.0.parent().ok_or_else(mismatch)?)?;
        let client = temp.0.join("client.git");
        git(
            &self.scratch.0,
            &[
                "-c",
                "protocol.file.allow=always",
                "clone",
                "--mirror",
                "--no-local",
                "-q",
                "--",
                path_str(stage),
                path_str(&client),
            ],
        )
        .await?;
        git(
            &client,
            &[
                "-c",
                "protocol.file.allow=always",
                "--git-dir",
                path_str(&client),
                "fetch",
                "-q",
                "origin",
            ],
        )
        .await?;
        let mut public = self.refs.clone();
        public.retain(|name, _| !name.starts_with("refs/dar/"));
        if actual_refs(&client).await? != public {
            return Err(mismatch());
        }
        allocated(&client, false)
    }
}

fn add_blocker(report: &mut Value, reason: &str) -> Result<()> {
    report["blockers"]
        .as_array_mut()
        .ok_or_else(mismatch)?
        .push(json!(reason));
    Ok(())
}

async fn check_workspaces(root: &Path, report: &mut Value) -> Result<()> {
    let mut pending = Vec::new();
    let folder = report["folderId"].as_str().ok_or_else(mismatch)?;
    for (thread, user) in report["threads"].as_object().ok_or_else(mismatch)? {
        let user = user.as_str().ok_or_else(mismatch)?;
        if !uuid_like(user) || !uuid_like(thread) {
            return Err(mismatch());
        }
        let mut dir = root.join("agent-workspaces");
        let mut exists = true;
        for component in [user, thread] {
            dir.push(component);
            match fs::symlink_metadata(&dir) {
                Ok(m) if m.is_dir() => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    exists = false;
                    break;
                }
                _ => return Err(recovery_required()),
            }
        }
        if exists
            && !crate::agent::workspace::branch_changes(root, user, thread, folder, false, None)
                .await
                .is_ok_and(|(_, changes)| changes.is_empty())
        {
            pending.push(thread.clone());
        }
    }
    if !pending.is_empty() {
        add_blocker(report, "unpublishedWorkspace")?;
    }
    report["pendingWorkspaces"] = json!(pending);
    Ok(())
}

fn projection(
    report: &mut Value,
    export: &Export,
    free: u64,
    stage_bytes: u64,
    client_bytes: u64,
) -> Result<()> {
    let number = |name: &str| {
        report["quota"][name]
            .as_f64()
            .map(|n| n as u64)
            .ok_or_else(mismatch)
    };
    let (used, reserved, limit) = (number("used")?, number("reserved")?, number("quota")?);
    let projected = used.checked_add(export.used).ok_or_else(mismatch)?;
    report["quota"]["nativeBytes"] = json!(export.used);
    report["quota"]["projectedUsed"] = json!(projected);
    report["quota"]["projectedWithReservations"] = json!(projected + reserved);
    if limit > 0 && projected + reserved > limit {
        add_blocker(report, "quotaExceeded")?;
    }
    let scratch = allocated(&export.scratch.0, false)?;
    let temporary = scratch + stage_bytes + client_bytes;
    report["disk"] = json!({"availableBytes":free,"exportBytes":scratch,"stageBytes":stage_bytes,
        "clientBytes":client_bytes,"temporaryBytes":temporary});
    if free < temporary {
        add_blocker(report, "insufficientSpace")?;
    }
    report["projectedRefs"] = json!(export.refs);
    report["pendingPins"] = json!(export.made.pins.len());
    Ok(())
}

/// Measure the actual export, stage and test clone in private temporary
/// storage. No live cache, lock file, root marker or database row is touched.
async fn preview(repos: &Repositories, root: &Path, mut report: Value) -> Result<Value> {
    check_workspaces(root, &mut report).await?;
    let free = available(&root.join("repositories"))?;
    let temp = Scratch::new(&std::env::temp_dir())?;
    let stage = temp.0.join("stage.git");
    let generation = crate::root::uuid();
    if report["blockers"]
        .as_array()
        .ok_or_else(mismatch)?
        .iter()
        .any(|v| {
            matches!(
                v.as_str(),
                Some("missingPullTip" | "invalidRef" | "missingVersion")
            )
        })
    {
        report["disk"] = json!({"availableBytes":free});
        report["quota"]["projectedUsed"] = Value::Null;
    } else {
        let export = Export::build(repos, &temp.0, &report).await?;
        export.stage(&stage, &generation).await?;
        let client = export.test_client(&stage).await?;
        projection(
            &mut report,
            &export,
            free,
            allocated(&stage, false)?,
            client,
        )?;
    }
    let fields = report.as_object_mut().ok_or_else(mismatch)?;
    for key in ["export", "source", "archive"] {
        fields.remove(key);
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn unpinned_export_is_independent_and_counts_reused_content_once() {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let root = Scratch::new(&std::env::temp_dir()).unwrap();
        fs::create_dir(root.0.join("repositories")).unwrap();
        let blobs = Blobs::open(&root.0).unwrap();
        let digest = format!("{:x}", Sha256::digest(b"data"));
        fs::write(blobs.path(&digest).unwrap(), b"data").unwrap();
        let repos = Repositories::new(
            Database::new("http://127.0.0.1:1", "offline", ""),
            &root.0,
            blobs,
        );
        let mut report = json!({"folderId":crate::root::uuid(),"refs":{},"threads":{},"tips":[],"blockers":[],
            "archive":{"history":{"trees":[{"path":"a","mode":"100755","versionId":"one"},
                {"path":"b","mode":"120000","versionId":"one"}],"gitBlobs":[]},
                "versions":[{"id":"one","blobId":digest}]},
            "quota":{"quota":1000,"reserved":900,"used":80},
            "export":{"headId":"first","commits":[{"id":"first","message":"test","createdAt":1795000000000u64,
            "author":{"name":"Ada","username":"ada"},"changes":[
                {"path":"a","kind":"added","mode":"100755","size":4,"blobId":digest},
                {"path":"b","kind":"added","mode":"120000","size":4,"blobId":digest}]}],"tags":[]}});
        let dry = preview(&repos, &root.0, report.clone()).await.unwrap();
        assert_eq!(dry["blockers"], json!(["quotaExceeded"]));
        assert_eq!(
            fs::read_dir(root.0.join("repositories")).unwrap().count(),
            0
        );
        let export = Export::build(&repos, &root.0, &report).await.unwrap();
        let generation = crate::root::uuid();
        let stage = root.0.join("stage.git");
        export.stage(&stage, &generation).await.unwrap();
        projection(
            &mut report,
            &export,
            0,
            allocated(&stage, false).unwrap(),
            0,
        )
        .unwrap();
        assert_eq!(report["pendingPins"], 1);
        assert_eq!(
            report["blockers"],
            json!(["quotaExceeded", "insufficientSpace"])
        );
        let proof = export.verify(&stage, &generation).await.unwrap();
        report["archive"]["history"]["trees"][0]["mode"] = json!("100644");
        assert!(Export::build(&repos, &root.0, &report).await.is_err());
        assert_eq!(proof["objects"], 3);
        assert_eq!(
            proof["used"].as_u64().unwrap() + 80,
            report["quota"]["projectedUsed"]
        );
        drop(export);
        git(&stage, &["--git-dir", path_str(&stage), "fsck", "--full"])
            .await
            .unwrap();
    }
}

/// Cross-check the export against the independently stored Files tree index,
/// including executable and link modes. A commit hash comparison alone cannot
/// detect a pre-existing divergence between that index and the change log.
async fn verify_main(
    dir: &Path,
    archive: &Value,
    made: &Materialized,
    has_main: bool,
) -> Result<()> {
    let history = &archive["history"];
    let versions: HashMap<_, _> = archive["versions"]
        .as_array()
        .ok_or_else(mismatch)?
        .iter()
        .map(|v| {
            Ok((
                v["id"].as_str().ok_or_else(mismatch)?,
                v["blobId"].as_str().ok_or_else(mismatch)?,
            ))
        })
        .collect::<Result<_>>()?;
    let mut blobs = HashMap::new();
    for blob in history["gitBlobs"]
        .as_array()
        .ok_or_else(mismatch)?
        .iter()
        .chain(&made.blobs)
    {
        blobs.insert(
            blob["blobId"].as_str().ok_or_else(mismatch)?,
            blob["sha"].as_str().ok_or_else(mismatch)?,
        );
    }
    let mut tree = BTreeMap::new();
    for entry in history["trees"].as_array().ok_or_else(mismatch)? {
        let mode = match entry["mode"].as_str().unwrap_or_default() {
            "" => "100644",
            mode => mode,
        };
        let blob = versions
            .get(entry["versionId"].as_str().ok_or_else(mismatch)?)
            .ok_or_else(mismatch)?;
        let sha = blobs.get(blob).ok_or_else(mismatch)?;
        let path = entry["path"].as_str().ok_or_else(mismatch)?;
        if tree.insert(path, format!("{mode} blob {sha}")).is_some() {
            return Err(mismatch());
        }
    }
    if has_main {
        let listing = git(
            dir,
            &["--git-dir", path_str(dir), "ls-tree", "-rz", MAIN_REF],
        )
        .await?;
        for item in listing.stdout.split(|b| *b == 0).filter(|s| !s.is_empty()) {
            let (meta, path) = std::str::from_utf8(item)
                .ok()
                .and_then(|s| s.split_once('\t'))
                .ok_or_else(mismatch)?;
            if tree.remove(path).as_deref() != Some(meta) {
                return Err(mismatch());
            }
        }
    }
    if !tree.is_empty() {
        return Err(mismatch());
    }
    Ok(())
}

fn invalid(reason: &str) -> AppError {
    AppError::with("conflict", 409, reason)
}
fn field<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v[key].as_str().ok_or_else(mismatch)
}
fn checksum(value: &Value) -> String {
    format!("{:x}", Sha256::digest(value.to_string().as_bytes()))
}

async fn capture(db: &Database, root: &Path, dest: &Path) -> Result<Value> {
    let dest = std::path::absolute(dest).map_err(disk)?;
    if fs::canonicalize(dest.parent().ok_or_else(mismatch)?)
        .map_err(disk)?
        .starts_with(root)
    {
        return Err(invalid(
            "Choose a new backup directory outside the data root.",
        ));
    }
    let dest = dest.as_path();
    let result = crate::operator::backup(db, root, dest)
        .await
        .map_err(|e| invalid(&e))?;
    let result: Value = serde_json::from_str(&result).map_err(|_| mismatch())?;
    crate::operator::verify_backup(dest, root, field(&result, "id")?).map_err(|e| invalid(&e))
}

fn check_content(root: &Path, archive: &Value) -> Result<()> {
    let mut checked = HashSet::new();
    for v in archive["versions"].as_array().ok_or_else(mismatch)? {
        let digest = field(v, "blobId")?;
        if !crate::blobs::is_blob_id(digest) {
            return Err(mismatch());
        }
        let path = root.join("blobs").join(digest);
        if fs::symlink_metadata(&path).map_err(disk)?.len()
            != v["size"].as_u64().ok_or_else(mismatch)?
            || checked.insert(digest) && backup::digest(&path)? != digest
        {
            return Err(mismatch());
        }
    }
    Ok(())
}

fn check_archive(saved: &Value, state: &Value, root: &Path) -> Result<Value> {
    let text = field(saved, "archive")?;
    if state["verification"]["archiveSha256"] != format!("{:x}", Sha256::digest(text.as_bytes())) {
        return Err(mismatch());
    }
    let archive = serde_json::from_str(text).map_err(|_| mismatch())?;
    check_content(root, &archive)?;
    Ok(archive)
}

async fn checked_native(dir: &Path, state: &Value) -> Result<()> {
    check_layout(
        dir.parent().ok_or_else(mismatch)?,
        dir,
        field(state, "generation")?,
    )?;
    let refs = actual_refs(dir).await?;
    if json!(refs) != state["verification"]["refs"] {
        return Err(mismatch());
    }
    git(
        dir,
        &[
            "--git-dir",
            path_str(dir),
            "fsck",
            "--full",
            "--no-dangling",
        ],
    )
    .await?;
    Ok(())
}

async fn check_restore(
    state: &Value,
    root: &Path,
    backup_dir: &Path,
    restored: &Path,
) -> Result<()> {
    if fs::canonicalize(restored).map_err(disk)? == root
        || !fs::symlink_metadata(restored).is_ok_and(|m| m.is_dir())
    {
        return Err(invalid(
            "Use a separate root restored from the observation backup.",
        ));
    }
    let receipt = restored.join("restore-receipt.json");
    if !fs::symlink_metadata(&receipt).is_ok_and(|m| m.is_file()) {
        return Err(invalid("A successful restore is required."));
    }
    let receipt: Value =
        serde_json::from_slice(&fs::read(receipt).map_err(disk)?).map_err(|_| mismatch())?;
    let snapshot = crate::operator::verify_backup(backup_dir, root, field(&receipt, "id")?)
        .map_err(|e| invalid(&e))?;
    if receipt["digest"] != backup::digest(&backup_dir.join("snapshot.json"))? {
        return Err(mismatch());
    }
    let saved = snapshot["gitArchives"]
        .as_array()
        .ok_or_else(mismatch)?
        .iter()
        .find(|a| a["conversion"]["id"] == state["folderId"])
        .ok_or_else(mismatch)?;
    let c = &saved["conversion"];
    if c["generation"] != state["generation"]
        || !matches!(c["stage"].as_str(), Some("observing" | "confirmed"))
        || serde_json::from_str::<Value>(field(c, "verification")?).map_err(|_| mismatch())?
            != state["verification"]
    {
        return Err(invalid(
            "Select a fresh observation backup of this conversion.",
        ));
    }
    let archive: Value =
        serde_json::from_str(field(&saved["archive"], "document")?).map_err(|_| mismatch())?;
    check_content(restored, &archive)?;
    checked_native(
        &restored.join(format!("repositories/{}.git", field(state, "folderId")?)),
        state,
    )
    .await
}

async fn proof(
    repos: &Repositories,
    root: &Path,
    source: &Value,
    dir: &Path,
    generation: &str,
) -> Result<Value> {
    check_content(root, &source["archive"])?;
    let export = Export::build(repos, &root.join("repositories"), source).await?;
    if !export.made.pins.is_empty() {
        return Err(mismatch());
    }
    let mut proof = export.verify(dir, generation).await?;
    proof["archiveSha256"] = json!(checksum(&source["archive"]));
    Ok(proof)
}

fn require_clean(report: &Value) -> Result<()> {
    if report["blockers"] != json!([]) {
        return Err(invalid(&format!(
            "Conversion blocked by {}. Run inspect again.",
            report["blockers"]
        )));
    }
    Ok(())
}

fn remove_stage(dir: &Path, generation: &str) -> Result<()> {
    if !dir.try_exists().map_err(disk)? {
        return Ok(());
    }
    check_layout(dir.parent().ok_or_else(mismatch)?, dir, generation)?;
    fs::remove_dir_all(dir).map_err(disk)?;
    sync_directory(dir.parent().ok_or_else(mismatch)?).map_err(disk)
}

/// The directory lock serializes only operators. The normal repository
/// barrier also covers backup, ref transactions and recovery at publication.
pub(crate) async fn run(db: &Database, root: &Path, args: &[String]) -> Result<Value> {
    let usage = || {
        invalid(
            "git-convert inspect|status|prepare|verify|switch|observe|enable|rollback|cancel <folder-id> [backup-directory] [restored-root]",
        )
    };
    let [step, id, extra @ ..] = args else {
        return Err(usage());
    };
    let step = step.as_str();
    if !uuid_like(id)
        || !match step {
            "inspect" | "status" | "verify" | "cancel" => extra.is_empty(),
            "prepare" | "switch" | "observe" => extra.len() == 1,
            "enable" => extra.len() == 2,
            "rollback" => extra.len() <= 1,
            _ => false,
        }
    {
        return Err(usage());
    }
    let root = &fs::canonicalize(root).map_err(disk)?;
    for name in [
        "repositories",
        "blobs",
        "uploads",
        "agent-workspaces",
        "secrets",
    ] {
        if !fs::symlink_metadata(root.join(name)).is_ok_and(|m| m.is_dir()) {
            return Err(recovery_required());
        }
    }
    let base = root.join("repositories");
    let repos = Repositories::new(db.clone(), root, Blobs::open(root).map_err(disk)?);
    if step == "inspect" {
        let report = service(db, "convert", json!({"folderId":id,"step":"inspect"})).await?;
        return preview(&repos, root, report).await;
    }
    let operator = File::open(&base).map_err(disk)?;
    operator
        .try_lock()
        .map_err(|_| invalid("A conversion command is already running."))?;
    let state = service(db, "convert", json!({"folderId":id,"step":"status"})).await?;
    if step == "status" {
        return Ok(state);
    }
    let stage = field(&state, "stage")?;
    let generation = field(&state, "generation")?;
    if !uuid_like(generation) {
        return Err(mismatch());
    }
    let dir = base.join(format!("{id}.git"));
    let staged = base.join(format!(".{generation}.stage"));
    let call = async |name: &str, mut args: Value| -> Result<Value> {
        args["folderId"] = json!(id);
        args["generation"] = json!(generation);
        args["step"] = json!(name);
        let result = service(db, "convert", args).await?;
        if result["stage"] == "stale" {
            return Err(invalid(
                "The source changed. Verification was discarded. Cancel and inspect again before a new owner approval.",
            ));
        }
        Ok(result)
    };
    let source = async || -> Result<Value> {
        let mut report = call("source", json!({})).await?;
        check_workspaces(root, &mut report).await?;
        require_clean(&report)?;
        Ok(report)
    };
    let backup_path = || Path::new(&extra[0]);
    let wrong = || {
        invalid(&format!(
            "Cannot {step} at stage {stage}. Check owner consent and the previous step."
        ))
    };
    match step {
        "prepare" => {
            if stage == "prepared" {
                return Ok(state);
            }
            if !matches!(stage, "approved" | "pinned") {
                return Err(wrong());
            }
            let report = source().await?;
            let dry = preview(&repos, root, report.clone()).await?;
            require_clean(&dry)?;
            if stage == "approved" {
                let backup = capture(db, root, backup_path()).await?;
                let export = Export::build(&repos, &base, &report).await?;
                call("pin",json!({"commits":export.made.pins,"blobs":export.made.blobs,"backupId":backup["id"]})).await?;
            } else {
                crate::operator::verify_backup(backup_path(), root, field(&state, "backupId")?)
                    .map_err(|e| invalid(&e))?;
            }
            let report = source().await?;
            let export = Export::build(&repos, &base, &report).await?;
            if !export.made.pins.is_empty() {
                return Err(mismatch());
            }
            let work = Scratch::new(&base)?;
            let ready = work.0.join("ready.git");
            export.stage(&ready, generation).await?;
            remove_stage(&staged, generation)?;
            fs::rename(&ready, &staged).map_err(disk)?;
            sync_directory(&base).map_err(disk)?;
            call("prepared", json!({})).await
        }
        "verify" => {
            if !matches!(stage, "prepared" | "verified") {
                return Err(wrong());
            }
            let result = proof(&repos, root, &source().await?, &staged, generation).await;
            if result.is_err() && stage == "verified" {
                call("invalidate", json!({})).await?;
            }
            call("verify", json!({"proof":result?})).await
        }
        "switch" => {
            if stage == "observing" {
                return Ok(state);
            }
            if !matches!(stage, "verified" | "switching") {
                return Err(wrong());
            }
            crate::operator::verify_backup(backup_path(), root, field(&state, "backupId")?)
                .map_err(|e| invalid(&e))?;
            let _barrier = barrier(root, true).await?;
            let published = dir.try_exists().map_err(disk)?;
            if published && (stage != "switching" || staged.try_exists().map_err(disk)?) {
                return Err(recovery_required());
            }
            call("lock", json!({})).await?;
            let current = if published { &dir } else { &staged };
            let result = proof(&repos, root, &source().await?, current, generation).await?;
            if result != state["verification"] {
                return Err(mismatch());
            }
            allocated(current, true)?;
            mark(root)?;
            if !published {
                fs::rename(&staged, &dir).map_err(disk)?;
                sync_directory(&base).map_err(disk)?;
            }
            if std::env::var("DAR_DEVELOPMENT").as_deref() == Ok("1")
                && std::env::var("DAR_TEST_GIT_CRASH").as_deref() == Ok("converted-directory")
            {
                std::process::exit(86);
            }
            call("publish", json!({"proof":result})).await
        }
        "observe" => {
            if !matches!(stage, "observing" | "confirmed") {
                return Err(wrong());
            }
            checked_native(&dir, &state).await?;
            let backup = capture(db, root, backup_path()).await?;
            Ok(json!({"stage":stage,"backupId":backup["id"],"restoreRequired":true}))
        }
        "enable" => {
            if stage != "confirmed" {
                return Err(wrong());
            }
            let _barrier = barrier(root, true).await?;
            check_restore(&state, root, backup_path(), Path::new(&extra[1])).await?;
            checked_native(&dir, &state).await?;
            call("enable", json!({})).await
        }
        "rollback" => {
            let lock = barrier(root, true).await?;
            if !recover(db, root).await? {
                return Err(recovery_required());
            }
            if stage != "rolledBack" {
                let paused = call("pause", json!({})).await?;
                if paused["stage"] == "frozen" {
                    drop(lock);
                    if extra.is_empty() {
                        return Err(invalid(
                            "Writes frozen. Retry rollback with a fresh backup destination for separate-root recovery. Folder History cannot be used.",
                        ));
                    }
                    let backup = capture(db, root, backup_path()).await?;
                    return Ok(
                        json!({"stage":"frozen","backupId":backup["id"],"separateRootRequired":true}),
                    );
                }
                checked_native(&dir, &state).await?;
                let saved = call("archive", json!({})).await?;
                check_archive(&saved, &state, root)?;
                call("undo", json!({})).await?;
            }
            if dir.try_exists().map_err(disk)? {
                checked_native(&dir, &state).await?;
                fs::rename(&dir, base.join(format!(".{generation}.rolled-back"))).map_err(disk)?;
                sync_directory(&base).map_err(disk)?;
            }
            call("cancel", json!({})).await?;
            Ok(json!({"stage":"rolledBack"}))
        }
        "cancel" => {
            if !matches!(
                stage,
                "approved"
                    | "pinned"
                    | "prepared"
                    | "verified"
                    | "switching"
                    | "stale"
                    | "withdrawn"
            ) {
                return Err(wrong());
            }
            let _barrier = barrier(root, true).await?;
            if dir.try_exists().map_err(disk)? {
                if staged.try_exists().map_err(disk)? {
                    return Err(recovery_required());
                }
                check_layout(&base, &dir, generation)?;
                fs::rename(&dir, &staged).map_err(disk)?;
                sync_directory(&base).map_err(disk)?;
            }
            remove_stage(&staged, generation)?;
            call("cancel", json!({})).await
        }
        _ => Err(usage()),
    }
}
