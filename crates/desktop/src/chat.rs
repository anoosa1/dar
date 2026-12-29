//! A copy of Dar's Chat on this PC, for reading without a connection. It is read from Dar with an
//! app password for Chat that may only read, and nothing ever goes back. `docs/chat-copy.md` says
//! what the files are; `achat` shows them.

use crate::{load, private, save};
use anyhow::{Context, Result, bail, ensure};
use reqwest::{StatusCode, blocking::Client};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, MutexGuard},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// How often Dar is asked what is new.
const EVERY: Duration = Duration::from_secs(60);
/// The longest wait after something did not work.
const PATIENCE: Duration = Duration::from_secs(900);
/// So many messages are asked for at once.
const PAGE: usize = 200;
/// No file is copied when the disk has less space than this.
const KEEP_FREE: u64 = 2 << 30;
const VERSION: u32 = 1;
const DAY: f64 = 86_400_000.0;

/// Where to read, and with which app password.
#[derive(Clone, Serialize, Deserialize)]
struct Profile {
    origin: String,
    username: String,
    secret: String,
    ca: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Files {
    All,
    None,
    /// Of this many days.
    Days(u32),
}

/// What is copied. Without a word everything is.
#[derive(Clone, Default, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Rule {
    copy: Option<bool>,
    files: Option<Files>,
    /// Larger files are left out; 0 is no limit.
    largest: Option<u64>,
}

#[derive(Clone, Default, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Settings {
    all: Rule,
    accounts: BTreeMap<String, Rule>,
}

impl Settings {
    fn of(&self, account: &str) -> (bool, Files, u64) {
        let own = self.accounts.get(account);
        let own = own.unwrap_or(&self.all);
        (
            own.copy.or(self.all.copy).unwrap_or(true),
            own.files.or(self.all.files).unwrap_or(Files::All),
            own.largest.or(self.all.largest).unwrap_or(0),
        )
    }

    /// Reads words such as `files=30d`, `largest=50M`, `copy=off`.
    fn change(&mut self, account: Option<&str>, words: &[&str]) -> Result<()> {
        let mut rule = match account {
            Some(id) => self.accounts.get(id).cloned().unwrap_or_default(),
            None => self.all.clone(),
        };
        for word in words {
            let (key, value) = word.split_once('=').context("expected name=value")?;
            match (key, value) {
                ("copy", "on") => rule.copy = Some(true),
                ("copy", "off") => rule.copy = Some(false),
                ("files", "all") => rule.files = Some(Files::All),
                ("files", "none") => rule.files = Some(Files::None),
                ("files", days) => {
                    let days = days.strip_suffix('d').and_then(|d| d.parse().ok());
                    let days = days.context("files=all, files=none, or days such as files=30d")?;
                    rule.files = Some(Files::Days(days));
                }
                ("largest", size) => {
                    let (number, unit) = match size.strip_suffix('M') {
                        Some(n) => (n, 1 << 20),
                        None => (size.strip_suffix('G').unwrap_or(size), 1 << 30),
                    };
                    let number: u64 = number.parse().context("a size such as largest=50M")?;
                    rule.largest = Some(number.saturating_mul(unit));
                }
                _ => bail!("unknown setting {key}: use copy, files or largest"),
            }
        }
        match account {
            Some(id) => {
                self.accounts.insert(id.to_owned(), rule);
            }
            None => self.all = rule,
        }
        Ok(())
    }
}

/// What the copy is of, and how far it goes.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct About {
    version: u32,
    origin: String,
    username: String,
    /// Dar's changes up to here are in the copy, or written down in `Progress`.
    revision: Option<u64>,
    /// When it was last the same as Dar, in milliseconds.
    at: f64,
    /// Every message was copied once.
    is_whole: bool,
    /// When files that got too old were last looked for.
    cleaned: f64,
}

/// What is still to do in a chat.
#[derive(Clone, Default, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Progress {
    /// Where the next older messages are.
    before: Option<String>,
    /// The time of the oldest message that was copied on the way back.
    oldest: Option<f64>,
    is_whole: bool,
    /// Messages to read again.
    changed: BTreeSet<String>,
    /// The months whose files were not looked at since they changed.
    months: BTreeSet<String>,
}

type Work = BTreeMap<String, Progress>;

/// The name of a file or folder for an ID of a chat, account or message.
pub fn place(id: &str) -> String {
    let mut out = String::new();
    for (i, b) in id.bytes().enumerate() {
        let is_plain = b.is_ascii_alphanumeric() || b"@_-".contains(&b) || (b == b'.' && i > 0);
        if is_plain {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `2026-05` of a time in milliseconds, in UTC.
fn month(at: f64) -> String {
    let days = (at / DAY).floor() as i64 + 719_468;
    let era = days.div_euclid(146_097);
    let day = days.rem_euclid(146_097);
    let year = (day - day / 1460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let shifted = (5 * day + 2) / 153;
    let month = if shifted < 10 {
        shifted + 3
    } else {
        shifted - 9
    };
    let year = year + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}")
}

fn now() -> f64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0.0, |d| d.as_millis() as f64)
}

fn write(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension(format!("{}.tmp", crate::random_id()));
    let mut out = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&tmp)?;
    let done = out.write_all(bytes).and_then(|()| out.sync_data());
    if let Err(e) = done.and_then(|()| fs::rename(&tmp, path)) {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    Ok(())
}

fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    write(path, &serde_json::to_vec(value)?)
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

/// The messages of one chat on the disk, a file for each month.
struct Chat {
    folder: PathBuf,
}

/// The messages of the page before were newer than this; without one there is no page before.
type Range = (Option<f64>, Option<f64>);

impl Chat {
    fn path(&self, month: &str) -> PathBuf {
        self.folder.join(format!("{month}.jsonl"))
    }

    /// The newest is last.
    fn months(&self) -> Vec<String> {
        let entries = fs::read_dir(&self.folder).into_iter().flatten().flatten();
        let names = entries.filter_map(|e| e.file_name().into_string().ok());
        let mut names: Vec<String> = names
            .filter_map(|n| n.strip_suffix(".jsonl").map(str::to_owned))
            .collect();
        names.sort();
        names
    }

    fn read(&self, month: &str) -> Result<BTreeMap<String, Value>> {
        let mut out = BTreeMap::new();
        match fs::read_to_string(self.path(month)) {
            Ok(text) => {
                for line in text.lines() {
                    // What can't be read is missing, and comes again with the next full copy.
                    if let Ok(m) = serde_json::from_str::<Value>(line) {
                        out.insert(text_of_id(&m), m);
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        Ok(out)
    }

    fn save(&self, month: &str, messages: &BTreeMap<String, Value>) -> Result<()> {
        let path = self.path(month);
        if messages.is_empty() {
            let _ = fs::remove_file(path);
            return Ok(());
        }
        let mut all: Vec<&Value> = messages.values().collect();
        let at = |m: &Value| m["at"].as_f64().unwrap_or(0.0);
        all.sort_by(|a, b| {
            let ids = || text(a, "messageId").cmp(text(b, "messageId"));
            at(a).total_cmp(&at(b)).then_with(ids)
        });
        let mut out = String::new();
        for m in all {
            out.push_str(&m.to_string());
            out.push('\n');
        }
        write(&path, out.as_bytes())
    }

    /// Puts messages in place of the ones with the same IDs. With a range, others between its two
    /// times are gone in Dar, and go here too. Returns the months that are different now.
    fn put(&self, messages: &[Value], range: Option<Range>) -> Result<BTreeSet<String>> {
        let at = |m: &Value| m["at"].as_f64().unwrap_or(0.0);
        let mut by_month: BTreeMap<String, Vec<&Value>> = BTreeMap::new();
        for m in messages.iter().filter(|m| !text(m, "messageId").is_empty()) {
            by_month.entry(month(at(m))).or_default().push(m);
        }
        if let Some((from, to)) = range {
            let from = from.map(month).unwrap_or_default();
            let to = to.map(month);
            for name in self.months() {
                if name >= from && to.as_ref().is_none_or(|to| name <= *to) {
                    by_month.entry(name).or_default();
                }
            }
        }
        let mut changed = BTreeSet::new();
        for (name, news) in by_month {
            let mut known = self.read(&name)?;
            let before = known.clone();
            if let Some((from, to)) = range {
                let is_new = |id: &str| news.iter().any(|m| text(m, "messageId") == id);
                known.retain(|id, m| {
                    let at = at(m);
                    // At the very ends there may be others with the same time.
                    let is_inside =
                        from.is_none_or(|from| at > from) && to.is_none_or(|to| at < to);
                    !is_inside || is_new(id)
                });
            }
            for m in news {
                known.insert(text_of_id(m), m.clone());
            }
            for (id, old) in &before {
                if known.get(id).is_none_or(|m| m["deleted"] == true) && old["files"][0].is_object()
                {
                    self.drop_files(id);
                }
            }
            if known != before {
                self.save(&name, &known)?;
                changed.insert(name);
            }
        }
        Ok(changed)
    }

    /// Forgets messages that Dar no longer has.
    fn remove(&self, ids: &BTreeSet<String>) -> Result<()> {
        let mut left: BTreeSet<&String> = ids.iter().collect();
        for name in self.months().into_iter().rev() {
            if left.is_empty() {
                break;
            }
            let mut known = self.read(&name)?;
            let count = known.len();
            left.retain(|id| known.remove(*id).is_none());
            if known.len() != count {
                self.save(&name, &known)?;
            }
        }
        for id in ids {
            self.drop_files(id);
        }
        Ok(())
    }

    fn file(&self, message: &str, index: usize) -> PathBuf {
        self.folder
            .join("files")
            .join(format!("{}-{index}", place(message)))
    }

    fn drop_files(&self, message: &str) {
        for index in 0..32 {
            if fs::remove_file(self.file(message, index)).is_err() {
                break;
            }
        }
    }
}

fn text_of_id(message: &Value) -> String {
    text(message, "messageId").to_owned()
}

/// Dar's answers to an app password.
struct Remote {
    client: Client,
    profile: Profile,
}

/// Dar has no such chat, or no Chat at all.
#[derive(Debug)]
struct Missing;

impl std::fmt::Display for Missing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Dar does not have this")
    }
}
impl std::error::Error for Missing {}

/// Dar does not take the password: asking again changes nothing.
#[derive(Debug)]
struct Refused;

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Dar does not take this user name and app password for Chat")
    }
}
impl std::error::Error for Refused {}

impl Remote {
    fn open(mut profile: Profile) -> Result<Self> {
        let url = url::Url::parse(&profile.origin)?;
        let is_here = matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
        ensure!(
            (url.scheme() == "https" || (url.scheme() == "http" && is_here))
                && url.path() == "/"
                && url.query().is_none()
                && url.fragment().is_none()
                && url.username().is_empty()
                && url.password().is_none()
                && !profile.username.is_empty()
                && !profile.username.contains(':'),
            "use an HTTPS origin without a path or credentials"
        );
        profile.origin = url.origin().ascii_serialization();
        let mut builder = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(120))
            .connect_timeout(Duration::from_secs(10));
        if let Some(ca) = &profile.ca {
            ensure!(ca.is_absolute(), "expected an absolute CA path");
            builder = builder.tls_certs_only([reqwest::Certificate::from_pem(&fs::read(ca)?)?]);
        }
        Ok(Self {
            client: builder.build()?,
            profile,
        })
    }

    fn send(
        &self,
        route: &str,
        query: &[(&str, &str)],
        long: bool,
    ) -> Result<reqwest::blocking::Response> {
        let mut url = url::Url::parse(&format!("{}/api/v1/chat{route}", self.profile.origin))?;
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        let mut request = self
            .client
            .get(url)
            .basic_auth(&self.profile.username, Some(&self.profile.secret));
        if long {
            request = request.timeout(Duration::from_secs(3600));
        }
        let reply = request.send().map_err(reqwest::Error::without_url)?;
        match reply.status() {
            StatusCode::NOT_FOUND | StatusCode::GONE => Err(Missing.into()),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(Refused.into()),
            _ => Ok(reply
                .error_for_status()
                .map_err(reqwest::Error::without_url)?),
        }
    }

    fn get(&self, route: &str, query: &[(&str, &str)]) -> Result<Value> {
        let reply = self.send(route, query, false)?;
        Ok(reply.json().map_err(reqwest::Error::without_url)?)
    }
}

#[derive(Default)]
struct Control {
    profile: Option<Profile>,
    settings: Settings,
    /// Counts what makes the running work pointless: another sign-in, settings, the end.
    turn: u64,
    /// Work is wanted now.
    is_due: bool,
    is_working: bool,
    problem: Option<String>,
}

#[derive(Default)]
struct Shared {
    control: Mutex<Control>,
    ready: Condvar,
}

impl Shared {
    fn control(&self) -> MutexGuard<'_, Control> {
        self.control.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The copy, as the service sees it.
pub struct ChatCopy {
    shared: Arc<Shared>,
    state: PathBuf,
    folder: PathBuf,
}

/// `$XDG_DATA_HOME/chat`.
pub fn default_folder(home: &Path) -> PathBuf {
    let data = env::var_os("XDG_DATA_HOME").map(PathBuf::from);
    let data = data.filter(|d| d.is_absolute());
    data.unwrap_or_else(|| home.join(".local/share"))
        .join("chat")
}

impl ChatCopy {
    /// Goes on with the copy where it stopped, if there is one.
    pub fn open(state: &Path, folder: PathBuf) -> Self {
        let mut control = Control {
            profile: load(&state.join("chat-profile.json")).ok(),
            is_due: true,
            ..Control::default()
        };
        if let Ok(settings) = load(&state.join("chat-settings.json")) {
            control.settings = settings;
        }
        let shared = Arc::new(Shared {
            control: Mutex::new(control),
            ready: Condvar::new(),
        });
        let (work, place) = (Arc::clone(&shared), folder.clone());
        // Without the thread there is no copy, and the rest of the service goes on.
        let _ = std::thread::Builder::new()
            .name("chat-copy".into())
            .spawn(move || work_on(&work, &place));
        Self {
            shared,
            state: state.to_owned(),
            folder,
        }
    }

    /// Ends the running work and lets it begin anew.
    fn restart(&self, change: impl FnOnce(&mut Control)) {
        let mut control = self.shared.control();
        change(&mut control);
        control.turn += 1;
        (control.is_due, control.problem) = (true, None);
        drop(control);
        self.shared.ready.notify_all();
    }

    /// Waits until the thread does nothing, so that its files can be removed.
    fn wait(&self) {
        let mut control = self.shared.control();
        while control.is_working {
            let waited = self
                .shared
                .ready
                .wait_timeout(control, Duration::from_secs(5));
            control = waited.unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    pub fn run(&self, args: &[String], input: &str) -> Result<Value> {
        let words: Vec<&str> = args.iter().map(String::as_str).collect();
        match words.as_slice() {
            ["connect", origin, username, rest @ ..] => {
                let ca = match rest {
                    [] => None,
                    ["--ca", path] => Some(PathBuf::from(path)),
                    _ => bail!("usage: chat connect ORIGIN USER [--ca FILE]"),
                };
                let remote = Remote::open(Profile {
                    origin: (*origin).to_owned(),
                    username: (*username).to_owned(),
                    secret: input.trim().to_owned(),
                    ca,
                })?;
                remote.get("/overview", &[])?;
                let about: About = load(&self.folder.join("copy.json")).unwrap_or_default();
                let profile = remote.profile;
                ensure!(
                    about.origin.is_empty()
                        || (&about.origin, &about.username) == (&profile.origin, &profile.username),
                    "the copy on this PC is of {} at {}: remove it first with `chat forget`",
                    about.username,
                    about.origin
                );
                save(&self.state.join("chat-profile.json"), &profile)?;
                self.restart(|c| c.profile = Some(profile));
                Ok(self.status())
            }
            ["logout" | "forget"] => {
                self.restart(|c| c.profile = None);
                let profile = self.state.join("chat-profile.json");
                if profile.try_exists()? {
                    fs::remove_file(profile)?;
                }
                if words[0] == "forget" {
                    self.wait();
                    if self.folder.try_exists()? {
                        // Only what this program writes there.
                        ensure!(
                            self.folder.join("copy.json").try_exists()?,
                            "{} is not a copy of Chat",
                            self.folder.display()
                        );
                        fs::remove_dir_all(&self.folder)?;
                    }
                }
                Ok(json!({ "ok": true }))
            }
            ["set", rest @ ..] => {
                let (account, rest) = match rest {
                    ["--account", id, rest @ ..] => (Some(*id), rest),
                    rest => (None, rest),
                };
                ensure!(
                    !rest.is_empty(),
                    "usage: chat set [--account ID] NAME=VALUE…"
                );
                let mut settings = self.shared.control().settings.clone();
                settings.change(account, rest)?;
                save(&self.state.join("chat-settings.json"), &settings)?;
                self.wait_for_files(&settings)?;
                Ok(self.status())
            }
            ["sync"] => {
                self.restart(|_| {});
                Ok(json!({ "ok": true }))
            }
            ["status"] | [] => Ok(self.status()),
            _ => bail!("usage: chat connect|status|sync|set|logout|forget"),
        }
    }

    /// Lets the files of every month be looked at again with other settings.
    fn wait_for_files(&self, settings: &Settings) -> Result<()> {
        let profile = self.shared.control().profile.clone();
        self.restart(|c| {
            c.settings = settings.clone();
            c.profile = None;
        });
        self.wait();
        for account in folders(&self.folder.join("accounts")) {
            let mut work: Work = load(&account.join("progress.json")).unwrap_or_default();
            for (jid, progress) in &mut work {
                let chat = Chat {
                    folder: account.join("chats").join(place(jid)),
                };
                progress.months.extend(chat.months());
            }
            write_json(&account.join("progress.json"), &work)?;
        }
        self.restart(|c| c.profile = profile);
        Ok(())
    }

    fn status(&self) -> Value {
        let about: About = load(&self.folder.join("copy.json")).unwrap_or_default();
        let (mut chats, mut done) = (0, 0);
        for account in folders(&self.folder.join("accounts")) {
            let work: Work = load(&account.join("progress.json")).unwrap_or_default();
            chats += work.len();
            done += work.values().filter(|p| p.is_whole).count();
        }
        let control = self.shared.control();
        json!({
            "connected": control.profile.is_some(),
            "origin": about.origin,
            "username": about.username,
            "folder": self.folder.display().to_string(),
            "working": control.is_working,
            "problem": control.problem,
            "at": about.at,
            "whole": about.is_whole,
            "chats": chats,
            "chatsDone": done,
            "bytes": size_of(&self.folder),
            "settings": control.settings,
        })
    }
}

fn folders(folder: &Path) -> Vec<PathBuf> {
    let entries = fs::read_dir(folder).into_iter().flatten().flatten();
    let entries = entries.filter(|e| e.file_type().is_ok_and(|t| t.is_dir()));
    entries.map(|e| e.path()).collect()
}

fn size_of(folder: &Path) -> u64 {
    let mut size = 0;
    for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
        match entry.metadata() {
            Ok(m) if m.is_dir() => size += size_of(&entry.path()),
            Ok(m) => size += m.len(),
            Err(_) => {}
        }
    }
    size
}

/// The thread of the copy.
fn work_on(shared: &Shared, folder: &Path) {
    let mut wait = EVERY;
    loop {
        let (turn, profile, settings) = {
            let mut control = shared.control();
            control.is_working = false;
            shared.ready.notify_all();
            while !control.is_due || control.profile.is_none() {
                if control.profile.is_none() {
                    control = shared
                        .ready
                        .wait(control)
                        .unwrap_or_else(|e| e.into_inner());
                    continue;
                }
                let (next, timeout) = shared
                    .ready
                    .wait_timeout(control, wait)
                    .unwrap_or_else(|e| e.into_inner());
                control = next;
                control.is_due |= timeout.timed_out();
            }
            (control.is_due, control.is_working) = (false, true);
            let Some(profile) = control.profile.clone() else {
                continue;
            };
            (control.turn, profile, control.settings.clone())
        };
        let is_current = || shared.control().turn == turn;
        let copied = Remote::open(profile).and_then(|remote| {
            Copier {
                remote: &remote,
                settings: &settings,
                folder,
                is_current: &is_current,
            }
            .pass()
        });
        let mut control = shared.control();
        if control.turn != turn {
            // Something else is wanted meanwhile.
            continue;
        }
        match copied {
            Ok(is_done) => {
                (control.problem, wait) = (None, EVERY);
                control.is_due = !is_done;
            }
            Err(e) => {
                wait = if e.is::<Refused>() {
                    // Until someone signs in again.
                    Duration::from_secs(24 * 3600)
                } else {
                    (wait * 2).min(PATIENCE)
                };
                control.problem = Some(format!("{e:#}"));
            }
        }
    }
}

struct Copier<'a> {
    remote: &'a Remote,
    settings: &'a Settings,
    folder: &'a Path,
    is_current: &'a dyn Fn() -> bool,
}

/// An account on the disk.
struct Account {
    id: String,
    folder: PathBuf,
    threads: Vec<Value>,
    work: Work,
}

impl Account {
    fn chat(&self, jid: &str) -> Chat {
        Chat {
            folder: self.folder.join("chats").join(place(jid)),
        }
    }

    fn save_work(&self) -> Result<()> {
        write_json(&self.folder.join("progress.json"), &self.work)
    }

    fn save_threads(&self) -> Result<()> {
        let threads = json!({ "threads": self.threads });
        write_json(&self.folder.join("threads.json"), &threads)
    }

    fn set_thread(&mut self, thread: &Value) {
        let id = text(thread, "id");
        match self.threads.iter_mut().find(|t| text(t, "id") == id) {
            Some(old) => *old = thread.clone(),
            None => self.threads.push(thread.clone()),
        }
    }

    /// The chats with the newest messages first.
    fn by_time(&self) -> Vec<String> {
        let at = |t: &Value| t["at"].as_f64().unwrap_or(0.0);
        let mut all: Vec<&Value> = self.threads.iter().collect();
        all.sort_by(|a, b| at(b).total_cmp(&at(a)));
        all.iter().map(|t| text(t, "jid").to_owned()).collect()
    }
}

impl Copier<'_> {
    fn check(&self) -> Result<()> {
        ensure!(
            (self.is_current)() && !crate::STOP.load(std::sync::atomic::Ordering::Relaxed),
            "stopped"
        );
        Ok(())
    }

    fn get(&self, route: &str, query: &[(&str, &str)]) -> Result<Value> {
        self.check()?;
        self.remote.get(route, query)
    }

    /// Brings the copy closer to Dar; `true` when nothing is left to do.
    fn pass(&self) -> Result<bool> {
        let begun = Instant::now();
        private(self.folder)?;
        let about_file = self.folder.join("copy.json");
        let mut about: About = match about_file.try_exists()? {
            true => load(&about_file).context("the copy can't be read")?,
            false => About::default(),
        };
        let profile = &self.remote.profile;
        if about.origin.is_empty() {
            about.version = VERSION;
            about.origin.clone_from(&profile.origin);
            about.username.clone_from(&profile.username);
            write_json(&about_file, &about)?;
        }
        ensure!(
            about.version == VERSION
                && (&about.origin, &about.username) == (&profile.origin, &profile.username),
            "the copy is of another account or from another version"
        );
        let after = about.revision.map(|r| r.to_string());
        let query: Vec<(&str, &str)> = after.iter().map(|r| ("after", r.as_str())).collect();
        let changes = self.get("/changes", &query)?;
        let revision = changes["revision"].as_u64().context("no revision")?;
        let is_new = about.revision != Some(revision) || changes["reset"] == true;
        let mut accounts = self.accounts(&changes, is_new)?;
        about.revision = Some(revision);
        write_json(&about_file, &about)?;

        // First what changed and the newest messages of each chat, then the older ones, then the
        // files, so that the copy is soon of use.
        for account in &mut accounts {
            for jid in account.by_time() {
                self.read_changed(account, &jid)?;
                if account.work.get(&jid).is_some_and(|p| p.oldest.is_none()) {
                    self.read_page(account, &jid)?;
                }
            }
        }
        let is_late = || begun.elapsed() > EVERY;
        for account in &mut accounts {
            for jid in account.by_time() {
                while account.work.get(&jid).is_some_and(|p| !p.is_whole) {
                    if is_late() {
                        return Ok(false);
                    }
                    self.read_page(account, &jid)?;
                }
            }
        }
        (about.is_whole, about.at) = (true, now());
        write_json(&about_file, &about)?;
        let is_daily = now() - about.cleaned > DAY;
        for account in &mut accounts {
            for jid in account.by_time() {
                if !self.read_files(account, &jid, is_daily, &is_late)? {
                    return Ok(false);
                }
            }
        }
        if is_daily {
            about.cleaned = now();
            write_json(&about_file, &about)?;
        }
        Ok(true)
    }

    /// Writes down what is to do because of `changes`, and removes what is gone.
    fn accounts(&self, changes: &Value, is_new: bool) -> Result<Vec<Account>> {
        let root = self.folder.join("accounts");
        private(&root)?;
        let overview_file = self.folder.join("overview.json");
        let overview: Value = if is_new || !overview_file.try_exists()? {
            let overview = self.get("/overview", &[])?;
            write_json(&overview_file, &overview)?;
            overview
        } else {
            load(&overview_file)?
        };
        let list = overview["accounts"].as_array().context("no accounts")?;
        let mut out = Vec::new();
        for a in list {
            let id = text(a, "id").to_owned();
            if id.is_empty() || !self.settings.of(&id).0 {
                continue;
            }
            out.push(self.account(&id, root.join(place(&id)), changes)?);
        }
        for folder in folders(&root) {
            // Accounts that were removed in Dar, or are not wanted here.
            if !out.iter().any(|a| a.folder == folder) {
                fs::remove_dir_all(folder)?;
            }
        }
        Ok(out)
    }

    fn account(&self, id: &str, folder: PathBuf, changes: &Value) -> Result<Account> {
        private(&folder)?;
        let threads: Option<Value> = load(&folder.join("threads.json")).ok();
        let threads = threads.and_then(|v| v["threads"].as_array().cloned());
        let is_known = threads.is_some();
        let mut account = Account {
            id: id.to_owned(),
            threads: threads.unwrap_or_default(),
            work: load(&folder.join("progress.json")).unwrap_or_default(),
            folder,
        };
        let is_reset = changes["reset"] == true || !is_known;
        let named = changes["accounts"].as_array().into_iter().flatten();
        let mut is_other = is_reset || named.into_iter().any(|a| a.as_str() == Some(id));
        let mut in_server = false;
        let mut has_changed = is_reset;
        for change in changes["chats"].as_array().into_iter().flatten() {
            let Some(jid) = text(change, "threadId")
                .split_once('/')
                .and_then(|(a, jid)| (a == id).then_some(jid))
            else {
                continue;
            };
            has_changed = true;
            let thread = account.threads.iter().find(|t| text(t, "jid") == jid);
            is_other |= thread.is_none();
            in_server |= thread.is_some_and(|t| !text(t, "serverId").is_empty());
            let progress = account.work.entry(jid.to_owned()).or_default();
            if change["older"] == true {
                (progress.before, progress.oldest) = (None, None);
                progress.is_whole = false;
            }
            let ids = change["messages"].as_array().into_iter().flatten();
            let ids: Vec<&str> = ids.filter_map(Value::as_str).collect();
            progress.changed.extend(ids.into_iter().map(str::to_owned));
            // Also a chat whose name or marks changed is asked for once.
            progress.changed.insert(String::new());
        }
        if is_reset {
            for progress in account.work.values_mut() {
                (progress.before, progress.oldest) = (None, None);
                progress.is_whole = false;
                progress.changed.clear();
            }
        }
        if is_other || in_server {
            let servers = self.get("/servers", &[("accountId", id)])?;
            write_json(&account.folder.join("servers.json"), &servers)?;
            if is_other {
                self.read_threads(&mut account, &servers)?;
            }
        }
        if has_changed || is_other {
            account.save_threads()?;
            account.save_work()?;
        }
        Ok(account)
    }

    /// Reads which chats there are, and removes the others.
    fn read_threads(&self, account: &mut Account, servers: &Value) -> Result<()> {
        let mut all: Vec<Value> = Vec::new();
        for view in ["chats", "archived"] {
            let mut cursor = String::new();
            loop {
                let mut query = vec![("accountId", account.id.as_str()), ("view", view)];
                if !cursor.is_empty() {
                    query.push(("cursor", &cursor));
                }
                let page = self.get("/threads", &query)?;
                for key in ["pinned", "threads"] {
                    all.extend(page[key].as_array().into_iter().flatten().cloned());
                }
                match page["cursor"].as_str().filter(|c| !c.is_empty()) {
                    Some(next) => cursor = next.to_owned(),
                    None => break,
                }
            }
        }
        for server in servers["servers"].as_array().into_iter().flatten() {
            let channels = server["channels"].as_array().into_iter().flatten();
            all.extend(channels.filter(|c| c["kind"] != "voice").cloned());
        }
        account.threads = all;
        let known: BTreeSet<String> = account.by_time().into_iter().collect();
        account.work.retain(|jid, _| known.contains(jid));
        for jid in &known {
            account.work.entry(jid.clone()).or_default();
        }
        let places: BTreeSet<String> = known.iter().map(|jid| place(jid)).collect();
        for folder in folders(&account.folder.join("chats")) {
            let name = folder.file_name().unwrap_or_default().to_string_lossy();
            if !places.contains(&*name) {
                fs::remove_dir_all(&folder)?;
            }
        }
        Ok(())
    }

    /// Dar has this chat no more.
    fn forget_chat(&self, account: &mut Account, jid: &str) -> Result<()> {
        account.work.remove(jid);
        account.threads.retain(|t| text(t, "jid") != jid);
        let folder = account.chat(jid).folder;
        if folder.try_exists()? {
            fs::remove_dir_all(folder)?;
        }
        account.save_threads()?;
        account.save_work()
    }

    /// The answer about a chat, or nothing when Dar has it no more.
    fn chat(
        &self,
        account: &mut Account,
        jid: &str,
        more: &[(&str, &str)],
    ) -> Result<Option<Value>> {
        let id = format!("{}/{jid}", account.id);
        let mut query = vec![("threadId", id.as_str())];
        query.extend(more);
        match self.get("/messages", &query) {
            Ok(page) => Ok(Some(page)),
            Err(e) if e.is::<Missing>() => {
                self.forget_chat(account, jid)?;
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }

    /// Reads the messages again that changed.
    fn read_changed(&self, account: &mut Account, jid: &str) -> Result<()> {
        let changed = match account.work.get(jid) {
            Some(p) if !p.changed.is_empty() => p.changed.clone(),
            _ => return Ok(()),
        };
        let ids: Vec<&String> = changed.iter().filter(|id| !id.is_empty()).collect();
        let chat = account.chat(jid);
        let mut parts: Vec<&[&String]> = ids.chunks(100).collect();
        if parts.is_empty() {
            // Only the chat itself is different.
            parts.push(&[]);
        }
        for part in parts {
            let wanted: Vec<&str> = part.iter().map(|s| s.as_str()).collect();
            let Some(page) = self.chat(account, jid, &[("ids", &wanted.join(","))])? else {
                return Ok(());
            };
            account.set_thread(&page["thread"]);
            let found = page["messages"].as_array().context("no messages")?;
            if !part.is_empty() {
                private(&chat.folder)?;
                let months = chat.put(found, None)?;
                let gone = part
                    .iter()
                    .filter(|id| !found.iter().any(|m| text(m, "messageId") == id.as_str()));
                chat.remove(&gone.map(|s| (*s).clone()).collect())?;
                if let Some(p) = account.work.get_mut(jid) {
                    p.months.extend(months);
                }
            }
        }
        if let Some(p) = account.work.get_mut(jid) {
            p.changed.clear();
        }
        account.save_threads()?;
        account.save_work()
    }

    /// Reads the next older messages of a chat.
    fn read_page(&self, account: &mut Account, jid: &str) -> Result<()> {
        let Some(progress) = account.work.get(jid).cloned() else {
            return Ok(());
        };
        let limit = PAGE.to_string();
        let mut query = vec![("limit", limit.as_str())];
        if let Some(before) = &progress.before {
            query.push(("before", before));
        }
        let Some(page) = self.chat(account, jid, &query)? else {
            return Ok(());
        };
        let messages = page["messages"].as_array().context("no messages")?;
        let before = page["before"].as_str().map(str::to_owned);
        let oldest = messages.first().and_then(|m| m["at"].as_f64());
        let chat = account.chat(jid);
        private(&chat.folder)?;
        // Where Dar has nothing older, whatever is older here is gone too.
        let from = oldest.filter(|_| before.is_some());
        let months = chat.put(messages, Some((from, progress.oldest)))?;
        if let Some(p) = account.work.get_mut(jid) {
            p.is_whole = before.is_none();
            p.before = before;
            p.oldest = oldest.or(p.oldest).or(Some(0.0));
            p.months.extend(months);
        }
        account.save_work()
    }

    /// Copies the files of a chat that Dar has, and removes those that are not wanted any more;
    /// `false` when the time is over. What Dar itself has not loaded from WhatsApp or Discord yet
    /// is left there: copying would make it load everything.
    fn read_files(
        &self,
        account: &mut Account,
        jid: &str,
        is_daily: bool,
        is_late: &dyn Fn() -> bool,
    ) -> Result<bool> {
        let (_, files, largest) = self.settings.of(&account.id);
        let since = match files {
            Files::All => 0.0,
            Files::None => f64::INFINITY,
            Files::Days(days) => now() - f64::from(days) * DAY,
        };
        let chat = account.chat(jid);
        let thread = format!("{}/{jid}", account.id);
        let mut months = match account.work.get(jid) {
            Some(p) => p.months.clone(),
            None => return Ok(true),
        };
        if is_daily && matches!(files, Files::Days(_)) {
            // The files that got too old since the last time.
            let old = [month(since), month(since - 31.0 * DAY)];
            months.extend(old.into_iter().filter(|m| chat.path(m).exists()));
        }
        for name in months.into_iter().rev() {
            for (id, m) in chat.read(&name)?.into_iter().rev() {
                let at = m["at"].as_f64().unwrap_or(0.0);
                let list = m["files"].as_array().into_iter().flatten();
                for (index, file) in list.enumerate() {
                    let size = file["size"].as_f64().unwrap_or(0.0) as u64;
                    let path = chat.file(&id, index);
                    let is_wanted = at >= since && (largest == 0 || size <= largest);
                    if !is_wanted {
                        let _ = fs::remove_file(path);
                    } else if file["state"] == "stored" && !path.exists() {
                        if is_late() {
                            return Ok(false);
                        }
                        self.read_file(&thread, &id, index, size, &path)?;
                    }
                }
            }
            if let Some(p) = account.work.get_mut(jid)
                && p.months.remove(&name)
            {
                account.save_work()?;
            }
        }
        Ok(true)
    }

    fn read_file(&self, thread: &str, id: &str, index: usize, size: u64, to: &Path) -> Result<()> {
        self.check()?;
        let folder = to.parent().context("no folder")?;
        private(folder)?;
        let disk = nix::sys::statvfs::statvfs(folder)?;
        let free = disk.blocks_available() * disk.fragment_size();
        ensure!(
            free > size.saturating_add(KEEP_FREE),
            "less than 2 GB would be free: files are not copied"
        );
        let index = index.to_string();
        let query = [
            ("threadId", thread),
            ("messageId", id),
            ("index", index.as_str()),
        ];
        let mut reply = match self.remote.send("/media", &query, true) {
            Ok(reply) => reply,
            // It went meanwhile; the next change says so.
            Err(e) if e.is::<Missing>() => return Ok(()),
            Err(e) => return Err(e),
        };
        let tmp = to.with_extension("part");
        let _ = fs::remove_file(&tmp);
        let mut out = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&tmp)?;
        let done = copy(&mut reply, &mut out, &|| self.check());
        if let Err(e) = done.and_then(|()| Ok(fs::rename(&tmp, to)?)) {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
        Ok(())
    }
}

fn copy(from: &mut impl Read, to: &mut File, check: &dyn Fn() -> Result<()>) -> Result<()> {
    let mut part = vec![0; 256 << 10];
    loop {
        check()?;
        let n = from.read(&mut part)?;
        if n == 0 {
            return Ok(());
        }
        to.write_all(&part[..n])?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let folder = env::temp_dir().join(format!("dar-chat-{name}-{}", crate::random_id()));
        private(&folder).unwrap();
        folder
    }

    fn message(id: &str, at: f64, text: &str) -> Value {
        json!({ "messageId": id, "at": at, "text": text, "files": [] })
    }

    #[test]
    fn months_and_names() {
        assert_eq!(month(0.0), "1970-01");
        assert_eq!(month(1_709_164_800_000.0), "2024-02");
        assert_eq!(month(1_709_251_199_999.0), "2024-02");
        assert_eq!(month(1_709_251_200_000.0), "2024-03");
        assert_eq!(place("966@s.whatsapp.net"), "966@s.whatsapp.net");
        assert_eq!(place("../a:1"), "%2E.%2Fa%3A1");
    }

    #[test]
    fn settings_are_for_all_or_one() {
        let mut s = Settings::default();
        assert_eq!(s.of("a"), (true, Files::All, 0));
        s.change(None, &["files=30d", "largest=50M"]).unwrap();
        s.change(Some("a"), &["files=none"]).unwrap();
        s.change(Some("b"), &["copy=off"]).unwrap();
        assert_eq!(s.of("a"), (true, Files::None, 50 << 20));
        assert_eq!(s.of("b"), (false, Files::Days(30), 50 << 20));
        assert_eq!(s.of("c"), (true, Files::Days(30), 50 << 20));
        for wrong in ["files=x", "largest=big", "copy=maybe", "x=1", "files"] {
            assert!(s.change(None, &[wrong]).is_err(), "{wrong}");
        }
    }

    #[test]
    fn messages_follow_dar() {
        let chat = Chat {
            folder: temp("messages"),
        };
        let may = 1_777_593_600_000.0;
        let june = may + 31.0 * DAY;
        let texts = |chat: &Chat| -> Vec<String> {
            let months = chat.months();
            let mut out = Vec::new();
            for m in &months {
                let raw = fs::read_to_string(chat.path(m)).unwrap();
                out.extend(raw.lines().map(|l| {
                    let m: Value = serde_json::from_str(l).unwrap();
                    text(&m, "text").to_owned()
                }));
            }
            out
        };
        let newest = [
            message("3", june, "three"),
            message("4", june + 5.0, "four"),
        ];
        let changed = chat.put(&newest, Some((Some(june), None))).unwrap();
        assert_eq!(changed.into_iter().collect::<Vec<_>>(), ["2026-06"]);
        let older = [message("1", may, "one"), message("2", may + 1.0, "two")];
        chat.put(&older, Some((None, Some(june)))).unwrap();
        assert_eq!(texts(&chat), ["one", "two", "three", "four"]);
        // The same again changes nothing.
        assert!(
            chat.put(&older, Some((None, Some(june))))
                .unwrap()
                .is_empty()
        );
        // One was edited, one is gone.
        chat.put(&[message("3", june, "drei")], None).unwrap();
        chat.remove(&BTreeSet::from(["1".to_owned()])).unwrap();
        assert_eq!(texts(&chat), ["two", "drei", "four"]);
        // A page without a message that is here means that Dar has it no more.
        let page = [message("3", june, "drei"), message("5", june + 9.0, "five")];
        chat.put(&page, Some((Some(june), None))).unwrap();
        assert_eq!(texts(&chat), ["two", "drei", "five"]);
        chat.put(&[], Some((None, Some(june)))).unwrap();
        assert_eq!(texts(&chat), ["drei", "five"]);
        fs::remove_dir_all(&chat.folder).unwrap();
    }

    #[test]
    fn files_go_with_their_messages() {
        let chat = Chat {
            folder: temp("files"),
        };
        private(&chat.folder.join("files")).unwrap();
        let mut m = message("1", 0.0, "");
        m["files"] = json!([{ "state": "stored" }, { "state": "stored" }]);
        chat.put(&[m.clone()], None).unwrap();
        for i in 0..2 {
            fs::write(chat.file("1", i), "x").unwrap();
        }
        chat.put(&[m.clone()], None).unwrap();
        assert!(chat.file("1", 1).exists());
        m["deleted"] = json!(true);
        m["files"] = json!([]);
        chat.put(&[m], None).unwrap();
        assert!(!chat.file("1", 0).exists() && !chat.file("1", 1).exists());
        fs::remove_dir_all(&chat.folder).unwrap();
    }
}
