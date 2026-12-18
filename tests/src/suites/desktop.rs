//! Independent desktop services in disposable homes. Only the upstream
//! connection from the fixture TLS terminator to the isolated runtime is HTTP.
use super::{
    comms_support::{make_certificates, tls_server_config},
    pim_workspace_support::app_password,
};
use dar_acceptance::{
    prelude::*,
    stack::{stack, terminate},
};
use std::{
    fs,
    io::Write,
    os::unix::fs::{FileExt, MetadataExt},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::Duration,
};
use tokio::{
    net::{TcpListener, TcpStream},
    task::JoinSet,
};

pub const SUITE: Suite = Suite {
    name: "desktop",
    cases: &[
        case!(cloud, 180),
        case!(notes, 240),
        case!(reconcile_moves_and_reset, 120),
        case!(recovery, 150),
        case!(online, 150),
        case!(projects, 150),
    ],
};

struct Host {
    instance: Instance,
    origin: String,
    socket: PathBuf,
    ca: PathBuf,
    _proxy: JoinSet<()>,
}

impl Host {
    async fn start(t: &Ctx) -> Result<Self> {
        Self::with_env(t, vec![]).await
    }
    async fn with_env(t: &Ctx, mut env: Vec<(String, String)>) -> Result<Self> {
        let dir = t.temp("host")?;
        let socket = dir.join("files");
        env.push(("DAR_DESKTOP_SOCKET".into(), socket.display().to_string()));
        let instance = Instance::isolated(
            &dir,
            "desktop",
            InstanceConfig {
                env,
                ..Default::default()
            },
            true,
        )
        .await?;
        session::setup_admin(&instance.base).await?;
        Self::proxy(dir, instance, socket).await
    }
    async fn proxy(dir: PathBuf, instance: Instance, socket: PathBuf) -> Result<Self> {
        let certs = make_certificates(&dir)?;
        let acceptor = tokio_rustls::TlsAcceptor::from(tls_server_config(&certs));
        let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
        let origin = format!("https://{}", listener.local_addr()?);
        let port = instance.port;
        let mut proxy = JoinSet::new();
        proxy.spawn(async move{
            let mut clients=JoinSet::new();
            loop {
                tokio::select!{
                    Ok((socket,_))=listener.accept()=>{
                        let tls=acceptor.clone();
                        clients.spawn(async move{
                            if let Ok(mut incoming)=tls.accept(socket).await && let Ok(mut upstream)=TcpStream::connect(("127.0.0.1",port)).await {
                                let _=tokio::io::copy_bidirectional(&mut incoming,&mut upstream).await;
                            }
                        });
                    }
                    _=clients.join_next(),if !clients.is_empty()=>{}
                }
            }
        });
        Ok(Self {
            instance,
            origin,
            socket,
            ca: certs.ca_file,
            _proxy: proxy,
        })
    }
}

struct Pc {
    home: PathBuf,
    service: Option<Child>,
}
fn command(home: &Path) -> Command {
    let mut c = Command::new(stack().artifacts.runtime.with_file_name("dar-desktop"));
    c.env("HOME", home)
        .env("XDG_RUNTIME_DIR", home.join("run"))
        .env("XDG_STATE_HOME", home.join("state"));
    c
}

impl Drop for Pc {
    fn drop(&mut self) {
        if let Some(service) = self.service.take() {
            terminate(service, Duration::from_secs(5));
        }
    }
}
impl Pc {
    async fn start(t: &Ctx) -> Result<Self> {
        Self::open(t.temp("pc")?).await
    }
    async fn open(home: PathBuf) -> Result<Self> {
        let service = command(&home)
            .arg("serve")
            .stderr(fs::File::create(home.join("log"))?)
            .spawn()?;
        let pc = Self {
            home,
            service: Some(service),
        };
        let control = pc.home.join("run/dar/control");
        for _ in 0..100 {
            if std::os::unix::net::UnixStream::connect(&control).is_ok() {
                assert_eq!(control.metadata()?.mode() & 0o777, 0o600);
                return Ok(pc);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        bail!("desktop start failed")
    }
    async fn connect(&self, host: &Host, pw: &Value, local: bool) -> Result<Value> {
        let mut args = vec![
            "connect",
            &host.origin,
            "admin",
            "--ca",
            host.ca.to_str().unwrap(),
        ];
        if local {
            args.extend(["--local", host.socket.to_str().unwrap()]);
        }
        self.call(&args, pw["secret"].as_str().context("app password")?)
            .await
    }
    async fn call(&self, args: &[&str], input: &str) -> Result<Value> {
        let mut cmd = command(&self.home);
        cmd.args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let bytes = input.as_bytes().to_vec();
        let out = tokio::task::spawn_blocking(move || -> Result<_> {
            let mut child = cmd.spawn()?;
            child.stdin.take().unwrap().write_all(&bytes)?;
            Ok(child.wait_with_output()?)
        })
        .await??;
        ensure!(
            out.status.success(),
            "{} failed: {}",
            args[0],
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(serde_json::from_slice(&out.stdout)?)
    }
}

async fn cloud(t: &Ctx) -> Result<()> {
    let host = Host::start(t).await?;
    let session = login(&host.instance.base).await?;
    let pc = Pc::start(t).await?;
    let pw = app_password(&session, "Desktop", "read").await?;
    let mixed = app_password(&session, "Mixed", "v2 files:read calendar:read").await?;
    assert!(pc.connect(&host, &mixed, false).await.is_err());
    let identity = pc.connect(&host, &pw, false).await?;
    let client = session::client();
    let request = |op: &str, mut p: Value| {
        p["accountId"] = identity["accountId"].clone();
        p["instanceId"] = identity["instanceId"].clone();
        client
            .post(host.instance.url(&format!("/api/v1/files/desktop/{op}")))
            .basic_auth("admin", pw["secret"].as_str())
            .json(&p)
    };
    let id = upload(&session, "before.txt", "unchanged").await?.file_id;
    let movie = t.temp("video")?.join("video.mp4");
    ensure!(
        Command::new("ffmpeg")
            .args([
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=1280x720:rate=24",
                "-t",
                "30",
                "-c:v",
                "mpeg4",
                "-q:v",
                "3"
            ])
            .arg(&movie)
            .status()?
            .success()
    );
    let data = fs::read(movie)?;
    assert!(data.len() > 8 * 1024 * 1024);
    upload(&session, "video.mp4", &data).await?;
    let page: Value = request("manifest", json!({"limit":1}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    let db = session.connect().await?;
    reducer(|done| {
        db.reducers
            .rename_entry_then(id.clone(), "after.txt".into(), 1, done)
    })
    .await?;
    let changes: Value = request("changes", json!({"cursor":page["cursor"]}))
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(changes["items"][0]["entry"]["name"], "after.txt");
    let rest: Value = request(
        "manifest",
        json!({"cursor":page["cursor"],"after":page["next"]}),
    )
    .send()
    .await?
    .error_for_status()?
    .json()
    .await?;
    assert_eq!(rest["cursor"], page["cursor"]);
    assert_eq!(rest["items"][0]["name"], "video.mp4");
    let stale: Value = request("changes", json!({"cursor":"old:4"}))
        .send()
        .await?
        .json()
        .await?;
    assert_eq!(stale["reset"], true);
    assert_eq!(pc.call(&["list"], "").await?[&id]["revision"], 2);
    if std::env::var_os("DAR_TEST_FUSE").is_some() {
        for local in [false, true] {
            pc.connect(&host, &pw, local).await?;
            pc.call(&["mount"], "").await?;
            let cloud = pc.home.join("Dar/Cloud");
            assert_eq!(
                tokio::task::block_in_place(|| fs::read_dir(&cloud).map(Iterator::count))?,
                2
            );
            assert_eq!(pc.call(&["status"], "").await?["bodyRequests"], 0);
            tokio::task::block_in_place(|| -> Result<()> {
                assert_eq!(fs::read(cloud.join("after.txt"))?, b"unchanged");
                let file = fs::File::open(cloud.join("video.mp4"))?;
                let mut end = [0; 128];
                file.read_exact_at(&mut end, (data.len() - 128) as u64)?;
                assert_eq!(&end[..], &data[data.len() - 128..]);
                ensure!(
                    Command::new("ffmpeg")
                        .args(["-loglevel", "error", "-ss", "25", "-i"])
                        .arg(cloud.join("video.mp4"))
                        .args(["-frames:v", "2", "-f", "null", "-"])
                        .status()?
                        .success()
                );
                drop(file);
                Ok(())
            })?;
            if !local {
                pc.call(&["unmount"], "").await?;
                assert_eq!(fs::read_dir(&cloud)?.count(), 0);
            }
        }
    }
    session
        .delete(&format!(
            "/api/v1/auth/app-passwords/{}",
            pw["id"].as_str().unwrap()
        ))
        .await?;
    assert!(pc.call(&["list"], "").await.is_err());
    let cloud = pc.home.join("Dar/Cloud");
    if std::env::var_os("DAR_TEST_FUSE").is_some() {
        assert!(tokio::task::block_in_place(|| fs::read(cloud.join("after.txt"))).is_err());
    }
    pc.call(&["logout"], "").await?;
    if cloud.exists() {
        assert_eq!(fs::read_dir(cloud)?.count(), 0);
    }
    assert!(!pc.home.join("state/dar/profile.json").exists());
    Ok(())
}

async fn notes(t: &Ctx) -> Result<()> {
    let host = Host::start(t).await?;
    let session = login(&host.instance.base).await?;
    let a = Pc::start(t).await?;
    let b = Pc::start(t).await?;
    for (pc, local) in [(&a, false), (&b, true)] {
        let pw = app_password(&session, "Notes", "v2 files:read files:write").await?;
        pc.connect(&host, &pw, local).await?;
        pc.call(&["pin", "docs/notes"], "").await?;
    }
    let dir = |pc: &Pc| pc.home.join("Dar/Synced/docs/notes");
    let saved = a
        .call(&["notes", "save", "Plan.md", "0"], "# Plan\n\n#today")
        .await?;
    let id = saved["id"].as_str().context("note id")?;
    let url = format!("/api/v1/files/{id}/content");
    assert_eq!(session.get(&url).await?.text(), "# Plan\n\n#today");
    assert_eq!(
        b.call(&["notes", "read", "Plan.md"], "").await?["tags"],
        json!(["today"])
    );
    fs::write(dir(&b).join("tmp"), "# Plan\n\nAnother editor")?;
    fs::rename(dir(&b).join("tmp"), dir(&b).join("Plan.md"))?;
    b.call(&["sync"], "").await?;
    assert_eq!(session.get(&url).await?.text(), "# Plan\n\nAnother editor");
    let browser = Browser::shared().await?;
    let context = browser
        .new_context(ContextOptions::sized(1400, 950))
        .await?;
    let page = context.new_page().await?;
    page.goto(&host.instance.url("/notes")).await?;
    page.get_by_label("Username").fill("admin").await?;
    page.get_by_label("Password").fill(PASSWORD).await?;
    page.get_by_role("button", "Sign in").click().await?;
    page.locator(".workspace-row")
        .filter_has_text("Plan")
        .first()
        .click()
        .await?;
    let editor = page.get_by_role("region", "Editor for Plan.md");
    let source = ui::note_source(&editor).await?;
    assert_eq!(ui::note_text(&source).await?, "# Plan\n\nAnother editor");
    ui::note_select(&source, Some(0), None).await?;
    page.keyboard()
        .insert_text("# Plan\n\nFrom the web")
        .await?;
    editor.get_by_text("All changes saved").wait_for().await?;
    for pc in [&a, &b] {
        pc.call(&["sync"], "").await?;
        assert_eq!(
            fs::read_to_string(dir(pc).join("Plan.md"))?,
            "# Plan\n\nFrom the web"
        );
    }
    let original = dir(&a).join("Plan.md").metadata()?.ino();
    let reads = a.call(&["status"], "").await?["bodyRequests"].clone();
    fs::create_dir(dir(&b).join("Archive"))?;
    fs::rename(dir(&b).join("Plan.md"), dir(&b).join("Archive/Plan.md"))?;
    b.call(&["sync"], "").await?;
    a.call(&["sync"], "").await?;
    assert_eq!(dir(&a).join("Archive/Plan.md").metadata()?.ino(), original);
    fs::rename(dir(&b).join("Archive/Plan.md"), dir(&b).join("Moved.md"))?;
    b.call(&["sync"], "").await?;
    a.call(&["sync"], "").await?;
    assert_eq!(dir(&a).join("Moved.md").metadata()?.ino(), original);
    assert_eq!(a.call(&["status"], "").await?["bodyRequests"], reads);
    assert_eq!(a.call(&["list"], "").await?[id]["name"], "Moved.md");
    // Synchronize independent edits with the watcher stopped between connections.
    b.call(&["logout"], "").await?;
    fs::write(dir(&b).join("Moved.md"), "private change")?;
    fs::write(dir(&a).join("Moved.md"), "published")?;
    a.call(&["sync"], "").await?;
    let pw = app_password(&session, "Reconnected", "write").await?;
    b.connect(&host, &pw, true).await?;
    assert!(b.call(&["sync"], "").await.is_err());
    b.call(&["reconcile"], "").await?;
    assert_eq!(fs::read_to_string(dir(&b).join("Moved.md"))?, "published");
    let conflict = fs::read_dir(dir(&b))?
        .filter_map(|f| f.ok())
        .find(|f| f.file_name().to_string_lossy().starts_with("conflict-"))
        .context("missing conflict")?;
    assert_eq!(fs::read_to_string(conflict.path())?, "private change");
    a.call(&["sync"], "").await?;
    let inode = dir(&a).join("Moved.md").metadata()?.ino();
    let source = host.instance.database()?;
    let temp = t.temp("move")?;
    let backup = temp.join("backup");
    support::backup(&source, host.instance.root(), &backup)?;
    host.instance.close().await;
    let port = dar_acceptance::stack::free_port()?;
    let name = format!("desktop-moved-{}", &uuid()[..8]);
    instance::publish_module(&name, &format!("http://127.0.0.1:{port}"))?;
    let new = Database::new(&source.url, &name, &source.token_file)?;
    let root = temp.join("restored");
    support::restore(&new, &backup, &root)?;
    let socket = temp.join("socket");
    let instance = Instance::start(InstanceConfig {
        root,
        port,
        database_name: name,
        env: vec![("DAR_DESKTOP_SOCKET".into(), socket.display().to_string())],
        ..Default::default()
    })
    .await?;
    let moved = Host::proxy(temp, instance, socket).await?;
    let restored = login(&moved.instance.base).await?;
    for (pc, local) in [(&a, true), (&b, false)] {
        let pw = app_password(&restored, "Moved", "write").await?;
        pc.connect(&moved, &pw, local).await?;
        pc.call(&["sync"], "").await?;
        assert_eq!(pc.call(&["status"], "").await?["bodyRequests"], 0);
        let note = pc.call(&["notes", "read", "Moved.md"], "").await?;
        assert_eq!(note["text"], "published");
        assert_eq!(note["id"], id);
    }
    assert_eq!(dir(&a).join("Moved.md").metadata()?.ino(), inode);
    fs::remove_file(dir(&a).join("Moved.md"))?;
    assert!(a.call(&["sync"], "").await.is_err());
    assert_eq!(restored.get(&url).await?.text(), "published");
    a.call(&["trash", "docs/notes", "Moved.md"], "").await?;
    assert_ne!(restored.get(&url).await?.status, 200);
    b.call(&["sync"], "").await?;
    assert!(!dir(&b).join("Moved.md").exists());
    Ok(())
}

async fn reconcile_moves_and_reset(t: &Ctx) -> Result<()> {
    let host = Host::start(t).await?;
    let session = login(&host.instance.base).await?;
    let pc = Pc::start(t).await?;
    let pw = app_password(&session, "Desktop", "write").await?;
    pc.connect(&host, &pw, false).await?;
    pc.call(&["pin", "--all"], "").await?;
    let root = pc.home.join("Dar/Synced");
    fs::create_dir(root.join("A"))?;
    fs::write(root.join("A/x.md"), vec![b'x'; 4 * 1024 * 1024])?;
    fs::write(root.join("A/y.md"), "second")?;
    pc.call(&["sync"], "").await?;
    let reads = || -> Result<u64> {
        let path = format!("/proc/{}/io", pc.service.as_ref().unwrap().id());
        Ok(fs::read_to_string(path)?
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()?)
    };
    let before = reads()?;
    pc.call(&["sync"], "").await?;
    assert!(reads()? - before < 1024 * 1024, "idle sync reread the file");
    let list = pc.call(&["list"], "").await?;
    let find = |name: &str| {
        list.as_object()
            .unwrap()
            .iter()
            .find(|(_, e)| e["name"] == name)
            .unwrap()
    };
    let (folder, f) = find("A");
    let (kid, _) = find("x.md");
    let (other, _) = find("y.md");
    pc.call(&["logout"], "").await?;
    let db = session.connect().await?;
    reducer(|done| {
        db.reducers.rename_entry_then(
            folder.clone(),
            "B".into(),
            f["revision"].as_u64().unwrap() as u32,
            done,
        )
    })
    .await?;
    reducer(|done| db.reducers.trash_entry_then(kid.clone(), 1, done)).await?;
    reducer(|done| {
        db.reducers
            .rename_entry_then(other.clone(), "z.md".into(), 1, done)
    })
    .await?;
    pc.connect(&host, &pw, false).await?;
    pc.call(&["sync"], "").await?;
    assert_eq!(fs::read_dir(root.join("B"))?.count(), 1);
    assert_eq!(fs::read_to_string(root.join("B/z.md"))?, "second");
    let list = pc.call(&["list"], "").await?;
    assert_eq!(list[other]["name"], "z.md");
    assert!(
        !list
            .as_object()
            .unwrap()
            .values()
            .any(|e| e["name"] == "x.md" || e["name"] == "y.md")
    );

    pc.call(&["logout"], "").await?;
    reducer(|done| db.reducers.trash_entry_then(other.clone(), 2, done)).await?;
    let temp = uuid();
    reducer(|done| {
        db.reducers
            .create_folder_then(temp.clone(), String::new(), "Reset".into(), done)
    })
    .await?;
    reducer(|done| db.reducers.trash_entry_then(temp.clone(), 1, done)).await?;
    reducer(|done| db.reducers.restore_entry_then(temp.clone(), 2, done)).await?;
    pc.connect(&host, &pw, false).await?;
    assert!(pc.call(&["sync"], "").await.is_err());
    assert_eq!(fs::read_to_string(root.join("B/z.md"))?, "second");
    fs::write(root.join("B/z.md"), "local changes")?;
    pc.call(&["reconcile"], "").await?;
    pc.call(&["sync"], "").await?;
    assert!(!root.join("B/z.md").exists());
    let kept = fs::read_dir(pc.home.join("state/dar"))?
        .flatten()
        .map(|e| e.path().join("B/z.md"))
        .find(|p| p.is_file())
        .context("recovered edit")?;
    assert_eq!(fs::read_to_string(kept)?, "local changes");

    fs::create_dir(root.join("Personal"))?;
    pc.call(&["sync"], "").await?;
    let prefs = "/api/v1/pim/preferences";
    let rev = session.get_json(prefs).await?["revision"].as_u64().unwrap();
    session
        .request("PUT", prefs)
        .header("if-match", format!(r#""preferences:{rev}""#))
        .json(&json!({"notesFolder":"personal/Journal","revision":rev}))
        .send()
        .await?
        .error_for_status()?;
    let note = pc
        .call(&["notes", "save", "Plan.md", "0"], "journal entry")
        .await?;
    let web = session.get_json("/api/v1/notes/library").await?;
    assert!(
        web["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["id"] == note["id"])
    );
    assert_eq!(
        fs::read_to_string(root.join("Personal/Journal/Plan.md"))?,
        "journal entry"
    );
    Ok(())
}

async fn recovery(t: &Ctx) -> Result<()> {
    let unsafe_home = t.temp("unsafe-home")?;
    let mut unsafe_daemon = tokio::process::Command::from(command(&unsafe_home));
    unsafe_daemon
        .env("XDG_STATE_HOME", unsafe_home.join("Dar/Synced"))
        .arg("serve")
        .kill_on_drop(true);
    let status = tokio::time::timeout(Duration::from_secs(5), unsafe_daemon.output())
        .await
        .context("unsafe desktop state was accepted")??;
    assert!(!status.status.success());
    assert!(!unsafe_home.join("Dar/Synced/dar").exists());
    let host = Host::start(t).await?;
    let session = login(&host.instance.base).await?;
    let mut pc = Pc::start(t).await?;
    let pw = app_password(&session, "Recovery", "write").await?;
    let identity = pc.connect(&host, &pw, true).await?;
    let client = session::client();
    let request = |op: &str| {
        client
            .post(host.instance.url(&format!("/api/v1/files/desktop/{op}")))
            .basic_auth("admin", pw["secret"].as_str())
    };
    let page: Value = request("manifest")
        .json(&identity)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let epoch = page["cursor"].as_str().unwrap().split_once(':').unwrap().0;
    let id = uuid();
    let content = "unchanged";
    let mut meta = json!({"action":"put","id":id,"retryId":uuid(),"revision":0,"name":"draft.md","parentId":"","mediaType":"text/markdown","size":content.len(),"blobId":dar_acceptance::sha256_hex(content),"epoch":epoch,"accountId":identity["accountId"],"instanceId":identity["instanceId"]});
    let write = |meta: &Value| {
        request("write")
            .header(
                "X-Dar-Write",
                dar_acceptance::base64url(meta.to_string().as_bytes()),
            )
            .body(content)
            .send()
    };
    assert_eq!(
        write(&meta)
            .await?
            .error_for_status()?
            .json::<Value>()
            .await?["revision"],
        1
    );
    assert_eq!(
        write(&meta)
            .await?
            .error_for_status()?
            .json::<Value>()
            .await?["replayed"],
        true
    );
    meta["name"] = json!("other.md");
    assert_eq!(write(&meta).await?.status(), 409);
    pc.call(&["pin", "--all"], "").await?;
    let root = pc.home.join("Dar/Synced");
    let path = root.join("draft.md");
    let url = format!("/api/v1/files/{id}/content");
    let admin = IdentityAdmin::new(&host.instance.base).await?;
    let quota = format!("/users/{}/storage", identity["accountId"].as_str().unwrap());
    admin
        .write(&quota, "PUT", Some(&json!({"quota":content.len()})), None)
        .await?
        .expect(200)?;
    fs::write(&path, "keep draft")?;
    assert!(pc.call(&["sync"], "").await.is_err());
    assert_eq!(session.get(&url).await?.text(), content);
    assert_eq!(fs::read_to_string(&path)?, "keep draft");
    admin
        .write(&quota, "PUT", Some(&json!({"quota":null})), None)
        .await?
        .expect(200)?;
    pc.call(&["reconcile"], "").await?;
    assert_eq!(session.get(&url).await?.text(), "keep draft");
    let away = pc.home.join("away");
    fs::rename(&root, &away)?;
    assert!(pc.call(&["sync"], "").await.is_err());
    fs::rename(&away, &root)?;
    fs::write(root.join("DRAFT.md"), "case collision")?;
    assert!(pc.call(&["reconcile"], "").await.is_err());
    fs::remove_file(root.join("DRAFT.md"))?;
    fs::rename(&path, root.join("A.md"))?;
    fs::write(root.join("B.md"), "keep draft")?;
    assert!(pc.call(&["reconcile"], "").await.is_err());
    fs::rename(root.join("A.md"), &path)?;
    fs::remove_file(root.join("B.md"))?;
    let manifest = fs::read_dir(pc.home.join("state/dar"))?
        .filter_map(|f| f.ok())
        .find(|e| e.file_name().to_string_lossy().starts_with("pin-"))
        .unwrap()
        .path();
    fs::rename(&manifest, &away)?;
    assert!(pc.call(&["reconcile"], "").await.is_err());
    assert_eq!(session.get(&url).await?.text(), "keep draft");
    fs::rename(&away, &manifest)?;
    let mut daemon = pc.service.take().unwrap();
    daemon.kill()?;
    daemon.wait()?;
    fs::write(&path, "raced deletion")?;
    let pc = Pc::open(pc.home.clone()).await?;
    assert!(pc.call(&["sync"], "").await.is_err());
    let db = session.connect().await?;
    reducer(|done| db.reducers.trash_entry_then(id.clone(), 2, done)).await?;
    pc.call(&["reconcile"], "").await?;
    assert!(!path.exists());
    let kept = fs::read_dir(&root)?.next().unwrap()?.path();
    assert_eq!(fs::read_to_string(kept)?, "raced deletion");
    let other = Host::start(t).await?;
    let foreign = login(&other.instance.base).await?;
    let key = app_password(&foreign, "Different instance", "write").await?;
    assert!(pc.connect(&other, &key, false).await.is_err());
    assert_eq!(
        pc.call(&["status"], "").await?["instanceId"],
        identity["instanceId"]
    );
    Ok(())
}

async fn online(t: &Ctx) -> Result<()> {
    let host = Host::start(t).await?;
    let session = login(&host.instance.base).await?;
    let pc = Pc::start(t).await?;
    let pw = app_password(&session, "Workstation", "write").await?;
    pc.connect(&host, &pw, false).await?;
    let id = upload(&session, "example.txt", "first").await?.file_id;
    let url = format!("/api/v1/files/{id}/content");
    pc.call(&["pin", "--all"], "").await?;
    let synced = pc.home.join("Dar/Synced");
    let local = synced.join("example.txt");
    assert_eq!(fs::read(&local)?, b"first");
    fs::create_dir_all(synced.join("checkout/.git"))?;
    fs::write(synced.join("checkout/private"), "uncommitted")?;
    pc.call(&["sync"], "").await?;
    assert_eq!(pc.call(&["list"], "").await?.as_object().unwrap().len(), 1);
    fs::write(&local, "keep me")?;
    pc.call(&["unpin", "--all"], "").await?;
    assert_eq!(fs::read(&local)?, b"keep me");
    assert_eq!(session.get(&url).await?.text(), "first");
    if std::env::var_os("DAR_TEST_FUSE").is_none() {
        return Ok(());
    }
    pc.call(&["mount", "--write"], "").await?;
    let cloud = pc.home.join("Dar/Cloud");
    let target = cloud.join("example.txt");
    let tmp = cloud.join("editor.tmp");
    // Filesystem calls wait on the TLS proxy running on this same runtime.
    tokio::task::block_in_place(|| -> Result<()> {
        let scratch = cloud.join("scratch");
        fs::create_dir(&scratch)?;
        fs::write(scratch.join("file"), b"scratch")?;
        assert_eq!(fs::read(scratch.join("file"))?, b"scratch");
        fs::remove_file(scratch.join("file"))?;
        fs::remove_dir(&scratch)?;
        let mut file = fs::File::create(&tmp)?;
        file.write_all(b"atomic save")?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, &target)?;
        Ok(())
    })?;
    assert_eq!(session.get(&url).await?.text(), "atomic save");
    assert_eq!(
        tokio::task::block_in_place(|| fs::read(&target))?,
        b"atomic save"
    );
    let mut draft = tokio::task::block_in_place(|| fs::File::create(&target))?;
    draft.write_all(b"racing edit")?;
    upload_with(
        &session,
        "example.txt",
        "browser won",
        session::Upload {
            file_id: Some(&id),
            expected_revision: Some(2),
            ..Default::default()
        },
    )
    .await?;
    tokio::task::block_in_place(|| {
        assert!(draft.sync_all().is_err());
        drop(draft);
    });
    assert_eq!(session.get(&url).await?.text(), "browser won");
    tokio::time::sleep(Duration::from_millis(300)).await;
    let mut draft = tokio::task::block_in_place(|| fs::File::create(&target))?;
    draft.write_all(b"connection lost")?;
    // A graceful shutdown subprocess would close the inherited descriptor
    // and flush the draft while the server is still reachable.
    host.instance.kill_now().await?;
    tokio::task::block_in_place(|| {
        assert!(draft.sync_all().is_err());
        drop(draft);
    });
    pc.call(&["unmount"], "").await?;
    host.instance.restart().await?;
    assert_eq!(session.get(&url).await?.text(), "browser won");
    let staged: Vec<_> = fs::read_dir(pc.home.join("state/dar"))?
        .filter_map(|f| f.ok())
        .filter(|f| f.file_name().to_string_lossy().starts_with("stage-"))
        .map(|f| fs::read_to_string(f.path()).unwrap())
        .collect();
    assert!(staged.contains(&"racing edit".into()) && staged.contains(&"connection lost".into()));
    Ok(())
}

async fn projects(t: &Ctx) -> Result<()> {
    let host = Host::with_env(t, vec![("DAR_TEST_NATIVE_GIT_USER".into(), "admin".into())]).await?;
    let session = login(&host.instance.base).await?;
    let db = session.connect().await?;
    let id = uuid();
    reducer(|done| {
        db.reducers
            .create_folder_then(id.clone(), String::new(), "Project".into(), done)
    })
    .await?;
    upload_with(
        &session,
        "README.md",
        "base\n",
        session::Upload {
            parent_id: &id,
            ..Default::default()
        },
    )
    .await?;
    let history = format!("/api/v1/files/history/{id}");
    session
        .post(&history, &json!({"action":"track"}))
        .await?
        .expect(200)?;
    let info = session.get_json(&history).await?;
    session
        .post(
            &format!("{history}/commits"),
            &json!({"message":"initial","token":info["status"]["token"]}),
        )
        .await?
        .expect(201)?;
    let pc = Pc::start(t).await?;
    pc.connect(&host, &app_password(&session, "Git", "write").await?, false)
        .await?;
    let path = pc.home.join("Dar/Projects").join(&id);
    pc.call(&["clone", &id], "").await?;
    pc.call(&["fetch", &id], "").await?;
    let git = |dir: &Path, args: &[&str]| -> Result<Vec<u8>> {
        let out = Command::new("git")
            .current_dir(dir)
            .env("HOME", &pc.home)
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .output()?;
        ensure!(
            out.status.success(),
            "git failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(out.stdout)
    };
    assert_eq!(fs::read(path.join("README.md"))?, b"base\n");
    git(&path, &["checkout", "-b", "topic"])?;
    fs::write(path.join("README.md"), "topic\n")?;
    git(
        &path,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.org",
            "commit",
            "-am",
            "topic",
        ],
    )?;
    pc.call(&["push", &id], "").await?;
    fs::write(path.join("README.md"), "staged\n")?;
    git(&path, &["add", "README.md"])?;
    fs::write(path.join("README.md"), "unstaged\n")?;
    fs::write(path.join("extra"), "selected")?;
    fs::write(path.join("excluded"), "not selected")?;
    let index = fs::read(path.join(".git/index"))?;
    let snap = pc.call(&["snapshot", &id, "extra"], "").await?;
    let result = pc
        .call(&["resume", &id, snap["snapshot"].as_str().unwrap()], "")
        .await?;
    let dest = Path::new(result["path"].as_str().unwrap());
    assert_ne!(dest, path);
    assert_eq!(git(dest, &["show", ":README.md"])?, b"staged\n");
    assert_eq!(fs::read(dest.join("README.md"))?, b"unstaged\n");
    assert_eq!(fs::read(dest.join("extra"))?, b"selected");
    assert!(!dest.join("excluded").exists());
    assert_eq!(git(&path, &["branch", "--show-current"])?, b"topic\n");
    assert_eq!(fs::read(path.join(".git/index"))?, index);
    assert_eq!(fs::read(path.join("README.md"))?, b"unstaged\n");
    let native = session
        .post("/api/v1/git/repositories", &json!({"name":"Native"}))
        .await?
        .expect(201)?
        .json()?;
    let native = native["id"].as_str().context("native id")?;
    pc.call(&["clone", native], "").await?;
    let project = pc.home.join("Dar/Projects").join(native);
    git(&project, &["symbolic-ref", "HEAD", "refs/heads/main"])?;
    fs::write(project.join("file"), "native")?;
    git(&project, &["add", "file"])?;
    git(
        &project,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.org",
            "commit",
            "-m",
            "first",
        ],
    )?;
    pc.call(&["push", native], "").await?;
    let other = Pc::start(t).await?;
    other
        .connect(
            &host,
            &app_password(&session, "Git reader", "read").await?,
            true,
        )
        .await?;
    other.call(&["clone", native], "").await?;
    assert_eq!(
        fs::read(other.home.join("Dar/Projects").join(native).join("file"))?,
        b"native"
    );
    assert!(other.call(&["list"], "").await?.get(native).is_none());
    Ok(())
}
