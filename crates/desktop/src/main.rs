mod api;
mod chat;
mod mount;
mod projects;
mod sync;

use anyhow::{Context, Result, bail, ensure};
use api::{Api, Identity, Profile, Tree};
use nix::{
    sys::socket::{getsockopt, sockopt::PeerCredentials},
    unistd::Uid,
};
use serde_json::{Value, json};
use std::{
    env,
    fs::{self, File, OpenOptions},
    io::{IsTerminal, Read},
    os::unix::{
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

static STOP: AtomicBool = AtomicBool::new(false);
extern "C" fn stop(_: i32) {
    STOP.store(true, Ordering::Relaxed);
}

fn private(dir: &Path) -> Result<()> {
    ensure!(dir.is_absolute(), "expected absolute path");
    let mut path = PathBuf::new();
    for component in dir.components() {
        ensure!(
            matches!(
                component,
                std::path::Component::RootDir | std::path::Component::Normal(_)
            ),
            "unsafe directory"
        );
        path.push(component);
        if !path.try_exists()? {
            match fs::DirBuilder::new().mode(0o700).create(&path) {
                // Another process of the user was faster.
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                made => made?,
            }
        }
        ensure!(
            path.symlink_metadata()?.is_dir(),
            "unsafe directory {}",
            path.display()
        );
    }
    let m = dir.symlink_metadata()?;
    ensure!(
        m.is_dir()
            && m.uid() == Uid::current().as_raw()
            && m.mode() & 0o077 == 0
            && dir.canonicalize()? == dir,
        "unsafe directory {}",
        dir.display()
    );
    Ok(())
}

fn save(path: &Path, value: &impl serde::Serialize) -> Result<()> {
    let tmp = path.with_extension(format!("{}.tmp", random_id()));
    let mut out = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&tmp)?;
    serde_json::to_writer(&mut out, value)?;
    out.sync_all()?;
    fs::rename(&tmp, path)?;
    File::open(path.parent().unwrap())?.sync_all()?;
    Ok(())
}

fn load<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    let m = file.metadata()?;
    ensure!(
        m.is_file() && m.uid() == Uid::current().as_raw() && m.mode() & 0o077 == 0,
        "unsafe private file"
    );
    Ok(serde_json::from_reader(file)?)
}

fn random_id() -> String {
    let mut b = [0; 16];
    getrandom::fill(&mut b).expect("OS randomness");
    let n = u128::from_be_bytes(b);
    let h = format!("{n:032x}");
    format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    )
}

struct Service {
    state: PathBuf,
    dar: PathBuf,
    api: Option<Arc<Api>>,
    mount: Option<fuser::BackgroundSession>,
    pins: sync::Pins,
    chat: chat::ChatCopy,
}

impl Service {
    fn activate(&mut self, api: Api) {
        if let Err(e) = self.pins.resume(&api) {
            self.pins.paused = Some(format!("{e:#}"));
        }
        self.api = Some(Arc::new(api));
    }
    fn unmount(&mut self) -> Result<()> {
        if let Some(m) = self.mount.take() {
            m.umount_and_join()?;
        }
        Ok(())
    }

    fn run(&mut self, args: &[String], input: &str) -> Result<Value> {
        let arg = |i: usize| {
            args.get(i)
                .map(String::as_str)
                .context("missing command argument")
        };
        let cmd = arg(0)?;
        if cmd == "chat" {
            return self.chat.run(&args[1..], input);
        }
        let profile = self.state.join("profile.json");
        if cmd == "connect" {
            let identity = if self.state.join("identity.json").try_exists()? {
                load(&self.state.join("identity.json"))?
            } else {
                Identity {
                    instance_id: String::new(),
                    account_id: String::new(),
                }
            };
            let option = |flag: &str| {
                args.windows(2)
                    .find(|v| v[0] == flag)
                    .map(|v| PathBuf::from(&v[1]))
            };
            let api = Api::connect(Profile {
                origin: arg(1)?.into(),
                username: arg(2)?.into(),
                secret: input.trim().into(),
                local: option("--local"),
                ca: option("--ca"),
                identity,
            })?;
            self.unmount()?;
            self.pins.disconnect();
            save(&self.state.join("identity.json"), &api.profile.identity)?;
            save(&profile, &api.profile)?;
            self.activate(api);
        }
        if cmd == "logout" || cmd == "unmount" {
            self.unmount()?;
            if cmd == "logout" {
                self.pins.disconnect();
                self.api = None;
                if profile.try_exists()? {
                    fs::remove_file(profile)?;
                    File::open(&self.state)?.sync_all()?;
                }
            }
            return Ok(json!({"ok":true}));
        }
        if self.api.is_none() {
            self.activate(Api::connect(load(&profile).context("connect first")?)?);
        }
        let api = self.api.as_ref().unwrap().clone();
        match cmd {
            "connect" | "status" => {
                let mut result = api.call("profile", json!({}))?;
                result["paused"] = json!(self.pins.paused);
                result["bodyRequests"] = json!(api.bodies.load(Ordering::Relaxed));
                Ok(result)
            }
            "pin" | "unpin" | "sync" | "reconcile" | "trash" => {
                self.pins.run(&api, cmd, &args[1..])
            }
            "notes" => self.pins.notes(&api, &args[1..], input),
            "clone" | "fetch" | "push" | "snapshot" | "resume" => {
                projects::run(&api, &self.state, &self.dar, cmd, &args[1..])
            }
            "launch" => {
                let route = match arg(1)? {
                    "files" => "",
                    app @ ("notes" | "books" | "photos" | "videos" | "audio" | "contacts"
                    | "calendar" | "tasks" | "mail" | "git" | "news" | "agent" | "chat"
                    | "prayers" | "torrents") => app,
                    _ => bail!("unknown app"),
                };
                api.call("profile", json!({}))?;
                Ok(json!(format!("{}/{route}", api.profile.origin)))
            }
            "list" => Ok(serde_json::to_value(
                Tree::default().refresh(&api)?.entries,
            )?),
            "mount" => {
                ensure!(self.mount.is_none(), "already mounted");
                private(&self.dar)?;
                self.mount = Some(mount::start(
                    api,
                    &self.dar.join("Cloud"),
                    &self.state,
                    args.get(1).is_some_and(|s| s == "--write"),
                )?);
                Ok(json!({"mounted":true}))
            }
            _ => bail!("unknown desktop command"),
        }
    }
}

fn read(s: &UnixStream) -> Result<(Vec<String>, String)> {
    s.set_read_timeout(Some(Duration::from_secs(5)))?;
    ensure!(
        getsockopt(s, PeerCredentials)?.uid() == Uid::current().as_raw(),
        "wrong peer"
    );
    Ok(serde_json::from_reader(s.take(16 * 1024 * 1024))?)
}

fn serve(path: &Path) -> Result<()> {
    let home = PathBuf::from(env::var("HOME")?);
    let state = env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local/state"))
        .join("dar");
    let dar = home.join("Dar");
    ensure!(
        !state.starts_with(&dar) && !dar.starts_with(&state) && !path.starts_with(&dar),
        "keep the desktop service state and user socket outside ~/Dar"
    );
    private(&state)?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(state.join("lock"))?;
    lock.try_lock()
        .context("another desktop service is running")?;
    if path.try_exists()? {
        ensure!(
            UnixStream::connect(path)
                .is_err_and(|e| e.kind() == std::io::ErrorKind::ConnectionRefused),
            "desktop socket in use"
        );
        fs::remove_file(path)?;
    }
    let listener = UnixListener::bind(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    listener.set_nonblocking(true)?;
    let pins = sync::Pins::open(&state, &dar)?;
    let chat_folder = chat::default_folder(&home);
    ensure!(
        !chat_folder.starts_with(&dar),
        "keep the copy of Chat outside ~/Dar"
    );
    let chat = chat::ChatCopy::open(&state, chat_folder);
    let mut service = Service {
        chat,
        state,
        dar,
        api: None,
        mount: None,
        pins,
    };
    // Signal handlers only set the stop flag. The owning thread unmounts and joins.
    unsafe {
        libc::signal(libc::SIGTERM, stop as *const () as usize);
        libc::signal(libc::SIGINT, stop as *const () as usize);
    }
    if let Ok(profile) = load(&service.state.join("profile.json"))
        && let Ok(api) = Api::connect(profile)
    {
        service.activate(api);
    }
    while !STOP.load(Ordering::Relaxed) {
        if service.pins.due()
            && let Some(api) = service.api.as_ref()
        {
            let _ = service.pins.run(api, "sync", &[]);
        }
        match listener.accept() {
            Ok((stream, _)) => {
                stream.set_write_timeout(Some(Duration::from_secs(5)))?;
                let result = read(&stream).and_then(|(args, input)| service.run(&args, &input));
                let _ = serde_json::to_writer(stream, &result.map_err(|e| format!("{e:#}")));
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(50))
            }
            Err(e) => return Err(e.into()),
        }
    }
    fs::remove_file(path)?;
    service.unmount()
}

fn main() -> Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    let cmd = args.first().context("expected a desktop command")?;
    if cmd == "credential" {
        return projects::credential(&args[1..]);
    }
    rustls::crypto::ring::default_provider()
        .install_default()
        .ok();
    let dir = PathBuf::from(env::var("XDG_RUNTIME_DIR")?).join("dar");
    private(&dir)?;
    let path = dir.join("control");
    if cmd == "serve" {
        return serve(&path);
    }
    let launch = cmd == "launch";
    let mut input = String::new();
    let for_chat = cmd == "chat" && args.get(1).is_some_and(|s| s == "connect");
    if cmd == "connect" || for_chat {
        ensure!(
            !std::io::stdin().is_terminal(),
            "pipe the app password on standard input"
        );
        std::io::stdin().take(2048).read_to_string(&mut input)?;
    } else if cmd == "notes" && args.get(1).is_some_and(|s| s == "save") {
        std::io::stdin()
            .take(8 * 1024 * 1024 + 1)
            .read_to_string(&mut input)?;
        ensure!(input.len() <= 8 * 1024 * 1024, "note too large");
    }
    let stream = UnixStream::connect(path).context("start the dar-desktop user service")?;
    ensure!(
        getsockopt(&stream, PeerCredentials)?.uid() == Uid::current().as_raw(),
        "wrong peer"
    );
    serde_json::to_writer(&stream, &(args, input))?;
    stream.shutdown(std::net::Shutdown::Write)?;
    let result: Result<Value, String> = serde_json::from_reader(stream)?;
    let value = result.map_err(anyhow::Error::msg)?;
    if launch {
        println!("{}", value.as_str().context("invalid app URL")?);
    } else {
        println!("{value}");
    }
    Ok(())
}
