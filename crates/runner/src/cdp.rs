//! Chromium without a window, driven through two pipes. It opens no port, so no other program
//! on the PC can reach it.

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};

use crate::state::{Result, failure, private_folder};

const ANSWER: Duration = Duration::from_secs(20);

pub struct Event {
    pub method: String,
    pub params: Value,
}

#[derive(Default)]
struct Heard {
    ended: bool,
    waiting: HashMap<u64, oneshot::Sender<Result<Value>>>,
    /// Who hears events, by session and by target.
    tabs: HashMap<String, mpsc::UnboundedSender<Event>>,
}

pub struct Chromium {
    pid: u32,
    out: mpsc::UnboundedSender<Vec<u8>>,
    next: AtomicU64,
    heard: Arc<Mutex<Heard>>,
}

fn gone() -> dar_agent_protocol::Failure {
    failure("notStarted", "The browser on this PC ended.")
}

impl Chromium {
    pub fn start(
        program: &Path,
        profile: &Path,
        environment: &BTreeMap<OsString, OsString>,
    ) -> std::io::Result<Self> {
        private_folder(profile)?;
        // The shell puts the pipes where Chromium wants them: commands on 3, answers on 4.
        let mut child = tokio::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(r#"exec "$0" "$@" 3<&0 4>&1 0</dev/null 1>&2"#)
            .arg(program)
            .args([
                "--headless=new",
                "--remote-debugging-pipe",
                "--no-first-run",
                "--no-default-browser-check",
                "--disable-background-networking",
                "--disable-breakpad",
                "--disable-component-update",
                "--disable-default-apps",
                "--disable-extensions",
                "--disable-search-engine-choice-screen",
                "--disable-sync",
                "--disable-features=Translate,MediaRouter,OptimizationHints,GlobalMediaControls",
                "--mute-audio",
                "--password-store=basic",
                "--force-device-scale-factor=2",
            ])
            .arg(format!("--user-data-dir={}", profile.display()))
            .arg("about:blank")
            .env_clear()
            .envs(environment)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .process_group(0)
            .spawn()?;
        let pid = child.id().unwrap_or_default();
        let heard = Arc::new(Mutex::new(Heard::default()));
        let (out, mut wanted) = mpsc::unbounded_channel::<Vec<u8>>();
        let mut input = child.stdin.take().expect("piped");
        tokio::spawn(async move {
            while let Some(bytes) = wanted.recv().await {
                if input.write_all(&bytes).await.is_err() || input.flush().await.is_err() {
                    break;
                }
            }
        });
        let mut output = BufReader::with_capacity(1 << 16, child.stdout.take().expect("piped"));
        let kept = heard.clone();
        tokio::spawn(async move {
            let mut bytes = Vec::new();
            while let Ok(1..) = output.read_until(0, &mut bytes).await {
                bytes.pop();
                if let Ok(message) = serde_json::from_slice(&bytes) {
                    hear(&kept, message);
                }
                bytes.clear();
            }
            {
                let mut heard = kept.lock().expect("heard");
                heard.ended = true;
                heard.waiting.clear();
                heard.tabs.clear();
            }
            let _ = child.wait().await;
        });
        Ok(Self {
            pid,
            out,
            next: AtomicU64::new(1),
            heard,
        })
    }

    pub fn ended(&self) -> bool {
        self.heard.lock().expect("heard").ended
    }

    /// Without waiting for the answer. Commands keep their order.
    pub fn tell(&self, session: &str, method: &str, params: Value) {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        self.write(id, session, method, params);
    }

    fn write(&self, id: u64, session: &str, method: &str, params: Value) {
        let mut message = json!({ "id": id, "method": method, "params": params });
        if !session.is_empty() {
            message["sessionId"] = json!(session);
        }
        let mut bytes = message.to_string().into_bytes();
        bytes.push(0);
        let _ = self.out.send(bytes);
    }

    /// `session` is empty for commands to the browser itself.
    pub async fn call(&self, session: &str, method: &str, params: Value) -> Result<Value> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (send, answer) = oneshot::channel();
        {
            let mut heard = self.heard.lock().expect("heard");
            if heard.ended {
                return Err(gone());
            }
            heard.waiting.insert(id, send);
        }
        self.write(id, session, method, params);
        match tokio::time::timeout(ANSWER, answer).await {
            Ok(Ok(answer)) => answer,
            Ok(Err(_)) => Err(gone()),
            Err(_) => {
                self.heard.lock().expect("heard").waiting.remove(&id);
                Err(failure("runnerTimeout", "The page does not answer."))
            }
        }
    }

    pub fn listen(&self, names: [&str; 2]) -> mpsc::UnboundedReceiver<Event> {
        let (send, events) = mpsc::unbounded_channel();
        let mut heard = self.heard.lock().expect("heard");
        if !heard.ended {
            for name in names {
                heard.tabs.insert(name.to_owned(), send.clone());
            }
        }
        events
    }

    pub fn leave(&self, names: [&str; 2]) {
        let mut heard = self.heard.lock().expect("heard");
        for name in names {
            heard.tabs.remove(name);
        }
    }

    /// Ends it: politely first, so that sign-ins are kept.
    pub fn end(&self) {
        if self.pid == 0 || self.ended() {
            return;
        }
        self.tell("", "Browser.close", json!({}));
        let (heard, group) = (
            self.heard.clone(),
            nix::unistd::Pid::from_raw(self.pid.cast_signed()),
        );
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(3)).await;
            if !heard.lock().expect("heard").ended {
                let _ = nix::sys::signal::killpg(group, nix::sys::signal::Signal::SIGKILL);
            }
        });
    }
}

fn hear(heard: &Mutex<Heard>, mut message: Value) {
    let mut heard = heard.lock().expect("heard");
    if let Some(id) = message["id"].as_u64() {
        if let Some(answer) = heard.waiting.remove(&id) {
            let _ = answer.send(match message["error"]["message"].as_str() {
                Some(error) => Err(failure("notStarted", format!("The browser: {error}"))),
                None => Ok(message["result"].take()),
            });
        }
        return;
    }
    let info = &message["params"]["targetInfo"];
    let of = |name: &Value| name.as_str().and_then(|name| heard.tabs.get(name)).cloned();
    // What the browser says about a target concerns its tab, or the tab that opened it.
    let tab = of(&message["sessionId"])
        .or_else(|| of(&info["targetId"]))
        .or_else(|| of(&info["openerId"]));
    if let Some(tab) = tab {
        let method = message["method"].as_str().unwrap_or_default().to_owned();
        let params = message["params"].take();
        let _ = tab.send(Event { method, params });
    }
}
