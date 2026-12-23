//! A v15 snapshot identifies each self-contained bundle by folder and checksum.
//! All of these operations run under the cross-process repository barrier.
use super::*;
use sha2::{Digest, Sha256};
use std::io::Read;

#[derive(Deserialize)]
struct Record {
    id: String,
    generation: String,
    refs: String,
    used: f64,
}

impl Record {
    fn parse(row: &Value) -> Result<Self> {
        let record: Self = serde_json::from_value(row.clone()).map_err(|_| recovery_required())?;
        if !uuid_like(&record.id) || !uuid_like(&record.generation) {
            return Err(recovery_required());
        }
        Ok(record)
    }
    fn index(&self) -> Result<Refs> {
        serde_json::from_str(&self.refs).map_err(|_| recovery_required())
    }
    fn dir(&self, root: &Path) -> PathBuf {
        root.join(format!("repositories/{}.git", self.id))
    }
    fn bundle(&self, directory: &Path) -> PathBuf {
        directory.join(format!("{}.bundle", self.id))
    }
    async fn verify(&self, root: &Path) -> Result<u64> {
        let dir = self.dir(root);
        check_layout(&root.join("repositories"), &dir, &self.generation)?;
        if actual_refs(&dir).await? != self.index()? {
            return Err(recovery_required());
        }
        git(
            &dir,
            &[
                "--git-dir",
                path_str(&dir),
                "fsck",
                "--full",
                "--no-reflogs",
                "--no-dangling",
            ],
        )
        .await?;
        reachable(&dir, &[("GIT_DIR", path_str(&dir))], &self.index()?, None).await
    }
}

pub(crate) fn digest(path: &Path) -> Result<String> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(crate::root::libc_nofollow())
        .open(path)
        .map_err(disk)?;
    if !file.metadata().map_err(disk)?.is_file() {
        return Err(recovery_required());
    }
    let mut buf = vec![0; 128 * 1024];
    let mut hash = Sha256::new();
    loop {
        let n = file.read(&mut buf).map_err(disk)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    Ok(format!("{:x}", hash.finalize()))
}

pub async fn capture(root: &Path, destination: &Path, snapshot: &mut Value) -> Result<()> {
    let rows = snapshot["nativeGit"]
        .as_array_mut()
        .ok_or_else(recovery_required)?;
    for row in rows {
        let record = Record::parse(row)?;
        if record.verify(root).await? as f64 != record.used {
            return Err(recovery_required());
        }
        row["head"] = json!(MAIN_REF);
        row["empty"] = json!(record.index()?.is_empty());
        if row["empty"] == true {
            continue;
        }
        let dir = record.dir(root);
        let bundle = record.bundle(destination);
        git(
            &dir,
            &[
                "--git-dir",
                path_str(&dir),
                "bundle",
                "create",
                "-q",
                path_str(&bundle),
                "--all",
            ],
        )
        .await?;
        File::open(&bundle)
            .and_then(|f| f.sync_all())
            .map_err(disk)?;
        row["bundleSha256"] = json!(digest(&bundle)?);
    }
    sync_directory(destination).map_err(disk)
}

pub(crate) fn verify_bundles(source: &Path, snapshot: &Value) -> Result<()> {
    if ["dar-backup-v16", "dar-backup-v17"]
        .iter()
        .any(|f| snapshot["format"] == *f)
    {
        for item in snapshot["gitArchives"]
            .as_array()
            .ok_or_else(recovery_required)?
        {
            let proof: Value = serde_json::from_str(
                item["conversion"]["verification"]
                    .as_str()
                    .ok_or_else(recovery_required)?,
            )
            .map_err(|_| recovery_required())?;
            let archive = item["archive"]["document"]
                .as_str()
                .ok_or_else(recovery_required)?;
            if proof["archiveSha256"] != format!("{:x}", Sha256::digest(archive.as_bytes())) {
                return Err(recovery_required());
            }
        }
    }
    let rows = snapshot["nativeGit"]
        .as_array()
        .ok_or_else(recovery_required)?;
    for row in rows {
        let record = Record::parse(row)?;
        let index = record.index()?;
        if row["head"] != MAIN_REF || row["empty"] != index.is_empty() {
            return Err(recovery_required());
        }
        if !index.is_empty() && row["bundleSha256"] != digest(&record.bundle(source))? {
            return Err(recovery_required());
        }
    }
    Ok(())
}

pub async fn restore(root: &Path, source: &Path, snapshot: &Value) -> Result<()> {
    verify_bundles(source, snapshot)?;
    let rows = snapshot["nativeGit"]
        .as_array()
        .ok_or_else(recovery_required)?;
    if !rows.is_empty() {
        mark(root)?;
    }
    for row in rows {
        let record = Record::parse(row)?;
        let expected = record.index()?;
        let dir = record.dir(root);
        init(&dir, &record.generation).await?;
        if !expected.is_empty() {
            let bundle = record.bundle(source);
            let run = async |op: &str| {
                git(
                    &dir,
                    &["--git-dir", path_str(&dir), "bundle", op, path_str(&bundle)],
                )
                .await
            };
            run("verify").await?;
            let listed = run("unbundle").await?;
            let mut commands = Vec::new();
            let mut refs = Refs::new();
            for line in lines(&listed.stdout) {
                let (sha, name) = line.split_once(' ').ok_or_else(recovery_required)?;
                if name == "HEAD" {
                    if expected.get(MAIN_REF).is_none_or(|s| s != sha) {
                        return Err(recovery_required());
                    }
                    continue;
                }
                refs.insert(name.to_owned(), sha.to_owned());
                commands.push(RefCommand {
                    old: ZERO.into(),
                    new: sha.into(),
                    name: name.into(),
                });
            }
            if refs != expected {
                return Err(recovery_required());
            }
            let packs = dir.join("objects/pack");
            for path in fs::read_dir(&packs).map_err(disk)? {
                File::open(path.map_err(disk)?.path())
                    .and_then(|f| f.sync_all())
                    .map_err(disk)?;
            }
            sync_directory(&packs).map_err(disk)?;
            update_refs(&dir, &commands).await?;
            sync_refs(&dir, &Refs::new(), &refs)?;
        }
        if record.verify(root).await? as f64 != record.used {
            return Err(recovery_required());
        }
        for issue in snapshot["tracker"]["issues"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|i| i["repoId"] == record.id && i["kind"] == "pull")
        {
            for key in ["baseSha", "headSha", "mergedSha"] {
                if let Some(tip) = issue[key].as_str().filter(|s| !s.is_empty()) {
                    if !is_sha(tip) {
                        return Err(recovery_required());
                    }
                    git(
                        &dir,
                        &[
                            "--git-dir",
                            path_str(&dir),
                            "cat-file",
                            "-e",
                            &format!("{tip}^{{commit}}"),
                        ],
                    )
                    .await?;
                }
            }
        }
    }
    Ok(())
}

pub async fn reconcile(db: &Database, root: &Path) -> Result<()> {
    let _lock = barrier(root, true).await?;
    if !recover(db, root).await? {
        return Err(recovery_required());
    }
    let inventory = service(db, "inventory", json!({})).await?;
    for row in inventory.as_array().ok_or_else(recovery_required)? {
        let record = Record::parse(row)?;
        let used = record.verify(root).await?;
        if used as f64 != record.used {
            service(
                db,
                "reconcile",
                json!({"folderId":record.id,"generation":record.generation,
                "refs":record.refs,"used":used}),
            )
            .await?;
        }
    }
    Ok(())
}
