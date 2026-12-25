//! What the runner keeps on this PC: its connection, its owner's limits, and the environment
//! agents run in.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io::Write;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use dar_agent_protocol::{Failure, Permission};
use serde::{Deserialize, Serialize};

pub type Result<T> = std::result::Result<T, Failure>;

pub fn fail<T>(code: &str, message: impl Into<String>) -> Result<T> {
    Err(failure(code, message))
}

pub fn failure(code: &str, message: impl Into<String>) -> Failure {
    Failure {
        code: code.into(),
        message: message.into(),
    }
}

pub fn now_ms() -> f64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.unwrap_or_default().as_millis() as f64
}

pub fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).expect("the system has random numbers");
    bytes
}

pub fn uuid() -> String {
    let mut b = random::<16>();
    b[6] = b[6] & 0x0f | 0x40;
    b[8] = b[8] & 0x3f | 0x80;
    let hex: String = b.iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

/// Which Dar this PC belongs to.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Account {
    pub server: String,
    pub token: String,
    pub runner_id: String,
    #[serde(default)]
    pub account: String,
}

/// `policy.json`, written by the PC's owner. Dar cannot change it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default, deny_unknown_fields)]
pub struct Policy {
    /// Folders agents may work in. `~` is the home folder.
    pub folders: Vec<String>,
    /// The most an agent may do without asking.
    pub highest: Permission,
    pub terminal: bool,
    /// Whether threads may use a browser here.
    pub preview: bool,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            folders: vec!["~".into()],
            highest: Permission::Full,
            terminal: true,
            preview: true,
        }
    }
}

#[derive(Clone)]
pub struct Paths {
    pub home: PathBuf,
    pub config: PathBuf,
    pub state: PathBuf,
}

impl Paths {
    pub fn from_env() -> Self {
        let home = std::env::var_os("HOME").map_or_else(|| "/".into(), PathBuf::from);
        let folder = |name: &str, default: &str| {
            std::env::var_os(name)
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .unwrap_or_else(|| home.join(default))
                .join("dar-runner")
        };
        Self {
            config: folder("XDG_CONFIG_HOME", ".config"),
            state: folder("XDG_STATE_HOME", ".local/state"),
            home,
        }
    }

    pub fn account(&self) -> PathBuf {
        self.state.join("account.json")
    }

    pub fn worktrees(&self) -> PathBuf {
        self.state.join("worktrees")
    }

    pub fn attachments(&self, thread_id: &str) -> PathBuf {
        self.state.join("attachments").join(thread_id)
    }

    /// The password for a repository in Dar that this PC cloned, as Git reads it.
    pub fn repository(&self, folder_id: &str) -> PathBuf {
        self.state.join("repositories").join(folder_id)
    }

    /// Pictures and videos that agents made of pages.
    pub fn captures(&self, thread_id: &str) -> PathBuf {
        self.state.join("captures").join(thread_id)
    }

    /// Values the user typed for an agent, while its turn runs.
    pub fn secrets(&self, thread_id: &str) -> PathBuf {
        self.state.join("secrets").join(thread_id)
    }

    /// The owner's limits. A file that cannot be read allows nothing rather than everything.
    pub fn policy(&self) -> std::result::Result<Policy, String> {
        let path = self.config.join("policy.json");
        let policy = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice::<Policy>(&bytes)
                .map_err(|e| format!("{}: {e}", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Policy::default(),
            Err(e) => return Err(format!("{}: {e}", path.display())),
        };
        Ok(Policy {
            folders: policy
                .folders
                .iter()
                .map(|f| self.expand(f).to_string_lossy().into_owned())
                .collect(),
            ..policy
        })
    }

    pub fn expand(&self, folder: &str) -> PathBuf {
        let path = match folder.strip_prefix('~') {
            Some(rest) => self.home.join(rest.trim_start_matches('/')),
            None => PathBuf::from(folder),
        };
        std::fs::canonicalize(&path).unwrap_or(path)
    }
}

/// A folder only its owner can read.
pub fn private_folder(path: &Path) -> std::io::Result<()> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
}

/// Writes a whole file or leaves the old one; only its owner can read it.
pub fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        private_folder(parent)?;
    }
    let part = path.with_extension(format!("part-{}", uuid()));
    let written = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&part)
        .and_then(|mut file| {
            file.write_all(bytes)?;
            file.sync_all()
        })
        .and_then(|()| std::fs::rename(&part, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    written
}

pub fn read_json<T: for<'a> Deserialize<'a>>(path: &Path) -> Option<T> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// The environment of a login shell, as programs in a terminal have it. A user service starts
/// with much less.
pub async fn login_environment() -> BTreeMap<OsString, OsString> {
    let shell = std::env::var_os("SHELL").unwrap_or_else(|| "/bin/sh".into());
    let read = tokio::process::Command::new(shell)
        .args(["-l", "-c", "env -0"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    let mut environment: BTreeMap<OsString, OsString> = std::env::vars_os().collect();
    if let Ok(Ok(output)) = tokio::time::timeout(Duration::from_secs(15), read).await {
        for pair in output.stdout.split(|b| *b == 0) {
            if let Some(at) = pair.iter().position(|b| *b == b'=') {
                environment.insert(
                    OsString::from_vec(pair[..at].to_vec()),
                    OsString::from_vec(pair[at + 1..].to_vec()),
                );
            }
        }
    }
    // Variables of an agent or service that this process runs in.
    environment.retain(|name, _| {
        let name = name.to_string_lossy();
        !name.starts_with("CLAUDECODE")
            && !name.starts_with("CLAUDE_CODE_")
            && !matches!(
                &*name,
                "_" | "SHLVL"
                    | "NOTIFY_SOCKET"
                    | "INVOCATION_ID"
                    | "JOURNAL_STREAM"
                    | "LISTEN_FDS"
                    | "LISTEN_PID"
            )
    });
    // Tools the runner brings along come last, so the user's own win.
    if let Some(own) = option_env!("DAR_RUNNER_PATH") {
        let mut path = environment
            .remove(&OsString::from("PATH"))
            .unwrap_or_default();
        path.push(":");
        path.push(own);
        environment.insert("PATH".into(), path);
    }
    environment
}

/// Finds a program in an environment's `PATH`.
pub fn find(environment: &BTreeMap<OsString, OsString>, name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let path = environment.get(&OsString::from("PATH"))?;
    std::env::split_paths(path)
        .map(|folder| folder.join(name))
        .find(|file| {
            std::fs::metadata(file)
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_what_dar_accepts() {
        assert!(dar_agent_protocol::is_id(&uuid()));
        assert_ne!(uuid(), uuid());
    }

    #[test]
    fn the_policy_defaults_to_the_home_folder_and_refuses_mistakes() {
        let dir = tempfile::tempdir().unwrap();
        let home = std::fs::canonicalize(dir.path()).unwrap();
        let paths = Paths {
            home: home.clone(),
            config: home.join("config"),
            state: home.join("state"),
        };
        assert_eq!(paths.policy().unwrap().folders, [home.to_str().unwrap()]);
        std::fs::create_dir(&paths.config).unwrap();
        let file = paths.config.join("policy.json");
        std::fs::write(&file, r#"{"folders":["~/code"],"highest":"workspace"}"#).unwrap();
        let policy = paths.policy().unwrap();
        assert_eq!(policy.folders, [home.join("code").to_str().unwrap()]);
        assert_eq!(policy.highest, Permission::Workspace);
        assert!(policy.terminal);
        std::fs::write(&file, r#"{"folder":["~/code"]}"#).unwrap();
        assert!(paths.policy().is_err());
    }
}
