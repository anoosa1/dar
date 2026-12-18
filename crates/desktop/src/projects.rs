//! Real Git worktrees. Never give Git an authenticated URL or use a shared
//! ref for unfinished changes. Snapshot reads must not refresh the real index.
use crate::{
    api::{Api, Profile},
    load, private, random_id, save,
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    env, fs,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

fn valid_id(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
}

// Git invokes this helper with its credential protocol on a pipe. Check the
// entire path, decline redirects and never persist credentials in a checkout.
pub fn credential(args: &[String]) -> Result<()> {
    if args != ["get"] {
        return Ok(());
    }
    let mut request = String::new();
    std::io::stdin().take(8192).read_to_string(&mut request)?;
    let field = |name: &str| {
        request
            .lines()
            .find_map(|l| l.strip_prefix(name))
            .unwrap_or("")
    };
    let profile: Profile = load(Path::new(&env::var("DAR_GIT_PROFILE")?))?;
    let id = env::var("DAR_GIT_FOLDER")?;
    ensure!(
        valid_id(&id)
            && field("protocol=") == "https"
            && format!("https://{}", field("host=")) == profile.origin
            && field("path=") == format!("dav/git/{id}.git"),
        "unexpected Git endpoint"
    );
    println!(
        "username={}\npassword={}\n",
        profile.username, profile.secret
    );
    Ok(())
}

fn git(dir: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .current_dir(dir)
        .env_clear()
        .env("PATH", env::var_os("PATH").unwrap_or_default())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args([
            "--literal-pathspecs",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
        ])
        .stdin(Stdio::null());
    command
}

fn checked(cmd: &mut Command) -> Result<Vec<u8>> {
    let out = cmd.output()?;
    ensure!(
        out.status.success(),
        "Git operation failed ({})",
        out.status
    );
    Ok(out.stdout)
}

fn selected(path: &str) -> Result<()> {
    ensure!(
        path.split('/')
            .all(|p| !matches!(p, "" | "." | "..") && !p.eq_ignore_ascii_case(".git")),
        "unsafe untracked path"
    );
    Ok(())
}

pub fn run(api: &Api, state: &Path, dar: &Path, op: &str, args: &[String]) -> Result<Value> {
    let id = args.first().context("expected folder ID")?;
    ensure!(valid_id(id), "invalid folder ID");
    private(dar)?;
    let projects = dar.join("Projects");
    private(&projects)?;
    let path = projects.join(id);
    let url = format!("{}/dav/git/{id}.git", api.profile.origin);
    if op != "clone" && op != "resume" {
        ensure!(
            path.canonicalize()? == path && path.join(".git").symlink_metadata()?.is_dir(),
            "not a managed checkout"
        );
    }
    match op {
        "clone" | "fetch" | "push" => {
            let mut cmd = git(if op == "clone" { &projects } else { &path });
            let exe = env::current_exe()?;
            cmd.env("DAR_GIT_PROFILE", state.join("profile.json"))
                .env("DAR_GIT_FOLDER", id)
                .args([
                    "-c",
                    "credential.helper=",
                    "-c",
                    "credential.useHttpPath=true",
                    "-c",
                    "http.followRedirects=false",
                    "-c",
                    "http.sslVerify=true",
                    "-c",
                    "protocol.allow=never",
                    "-c",
                    "protocol.https.allow=always",
                    "-c",
                ])
                .arg(format!("credential.helper={} credential", exe.display()));
            if let Some(ca) = &api.profile.ca {
                cmd.env("GIT_SSL_CAINFO", ca);
            }
            if op == "clone" {
                ensure!(path.symlink_metadata().is_err(), "project already exists");
                checked(cmd.args(["clone", "--", &url, id]))?;
            } else {
                // An instance move changes the origin, never the folder ID.
                checked(git(&path).args(["remote", "set-url", "origin", &url]))?;
                if op == "fetch" {
                    checked(cmd.args(["fetch", "origin"]))?;
                } else {
                    checked(cmd.args(["push", "origin", "HEAD"]))?;
                }
            }
            Ok(json!({"path":path,"url":url}))
        }
        "snapshot" => {
            let snapshot = random_id();
            let dir = state.join(&snapshot);
            private(&dir)?;
            let diff = |cached: bool| {
                let mut cmd = git(&path);
                cmd.args(["diff", "--binary", "--no-ext-diff", "--no-textconv"]);
                if cached {
                    cmd.arg("--cached");
                }
                checked(&mut cmd)
            };
            let head = || checked(git(&path).args(["rev-parse", "HEAD"]));
            let base = String::from_utf8(head()?)?;
            let staged = diff(true)?;
            let unstaged = diff(false)?;
            checked(
                git(&path)
                    .args(["bundle", "create"])
                    .arg(dir.join("base.bundle"))
                    .arg("HEAD"),
            )?;
            fs::write(dir.join("index.patch"), &staged)?;
            fs::write(dir.join("work.patch"), &unstaged)?;
            for (i, name) in args[1..].iter().enumerate() {
                selected(name)?;
                let file = path.join(name);
                ensure!(
                    file.canonicalize()? == file && file.symlink_metadata()?.is_file(),
                    "unsafe untracked file"
                );
                let files = checked(git(&path).args([
                    "ls-files",
                    "--others",
                    "--exclude-standard",
                    "-z",
                    "--",
                    name,
                ]))?;
                ensure!(
                    files == format!("{name}\0").as_bytes(),
                    "select only untracked, non-ignored files"
                );
                fs::copy(file, dir.join(i.to_string()))?;
            }
            ensure!(
                head()? == base.as_bytes() && diff(true)? == staged && diff(false)? == unstaged,
                "checkout changed during snapshot"
            );
            let info =
                json!({"folder":id,"base":base.trim(),"untracked":&args[1..],"snapshot":snapshot});
            save(&dir.join("snapshot.json"), &info)?;
            Ok(info)
        }
        "resume" => {
            let snapshot = args
                .get(1)
                .filter(|s| valid_id(s))
                .context("expected snapshot ID")?;
            let dir = state.join(snapshot);
            let info: Value = load(&dir.join("snapshot.json"))?;
            ensure!(
                info["folder"] == *id && info["snapshot"] == *snapshot,
                "snapshot mismatch"
            );
            let dest = projects.join(format!("{id}-{}", random_id()));
            private(&dest)?;
            checked(git(&dest).args(["init", "-q"]))?;
            checked(
                git(&dest)
                    .args(["fetch", "--no-tags"])
                    .arg(dir.join("base.bundle"))
                    .arg("HEAD"),
            )?;
            let base = String::from_utf8(checked(git(&dest).args(["rev-parse", "FETCH_HEAD"]))?)?;
            ensure!(info["base"] == base.trim(), "snapshot base mismatch");
            checked(git(&dest).args(["checkout", "--detach", "FETCH_HEAD"]))?;
            checked(git(&dest).args(["remote", "add", "origin", &url]))?;
            for (name, staged) in [("index.patch", true), ("work.patch", false)] {
                let patch = dir.join(name);
                if patch.metadata()?.len() > 0 {
                    let mut cmd = git(&dest);
                    cmd.arg("apply");
                    if staged {
                        cmd.arg("--index");
                    }
                    checked(cmd.arg(patch))?;
                }
            }
            for (i, name) in info["untracked"]
                .as_array()
                .context("missing files")?
                .iter()
                .enumerate()
            {
                let name = name.as_str().context("invalid name")?;
                selected(name)?;
                let target = dest.join(name);
                let mut parent = PathBuf::from(&dest);
                for part in Path::new(name).parent().unwrap().components() {
                    parent.push(part);
                    if !parent.try_exists()? {
                        fs::create_dir(&parent)?;
                    }
                    ensure!(parent.symlink_metadata()?.is_dir(), "unsafe directory");
                }
                ensure!(
                    target.symlink_metadata().is_err(),
                    "untracked path collision"
                );
                fs::copy(dir.join(i.to_string()), target)?;
            }
            Ok(json!({"path":dest,"base":base.trim()}))
        }
        _ => bail!("unknown project operation"),
    }
}
