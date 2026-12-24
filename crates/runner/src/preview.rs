//! Web pages of a thread, in a browser on this PC that has no window. The user sees and uses
//! them from Dar, and the thread's agent with its tools: both have the same tab.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use dar_agent_protocol::{
    ALT, Button, CTRL, Element, FromRunner, LocalServer, META, PreviewAct, PreviewEvent,
    PreviewState, SHIFT, Screen, head,
};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::time::Instant;
use url::{Host as UrlHost, Url};

use crate::cdp::{Chromium, Event};
use crate::host::Host;
use crate::state::{Result, fail, find};

const SCRIPT: &str = include_str!("preview.js");
const TABS: usize = 8;
/// How long the browser stays without anyone who uses it.
const IDLE: Duration = Duration::from_secs(15 * 60);
/// Pictures on their way to a page. More of them would only make each one late.
const UNSEEN: usize = 2;
/// A picture this old was lost with a connection.
const LOST: Duration = Duration::from_secs(4);
const LOG: usize = 200;

#[derive(Default)]
pub struct Previews {
    browser: tokio::sync::Mutex<Option<Arc<Chromium>>>,
    tabs: Mutex<HashMap<String, Arc<Tab>>>,
    /// Threads whose preview someone looks at although nothing is open.
    awaited: Mutex<HashMap<String, Option<Screen>>>,
}

pub struct Tab {
    thread_id: String,
    browser: Arc<Chromium>,
    target: String,
    session: String,
    now: Mutex<Now>,
}

struct Now {
    state: PreviewState,
    shown: bool,
    unseen: usize,
    sent: Instant,
    /// The newest picture that still waits.
    picture: Option<String>,
    log: VecDeque<String>,
    /// Lines of the log since the agent last read it.
    fresh: usize,
    used: Instant,
}

/// The browser for previews, if this PC has one.
pub fn browser(environment: &BTreeMap<OsString, OsString>) -> Option<PathBuf> {
    if let Some(chosen) = std::env::var_os("DAR_RUNNER_BROWSER") {
        return Some(PathBuf::from(chosen)).filter(|p| p.is_file());
    }
    [
        "chromium",
        "chromium-browser",
        "google-chrome-stable",
        "google-chrome",
        "brave",
        "microsoft-edge",
        "vivaldi",
    ]
    .iter()
    .find_map(|name| find(environment, name))
}

/// The address someone typed. Only web pages open.
pub fn address(typed: &str) -> Result<Url> {
    let typed = typed.trim();
    let whole = match typed {
        _ if typed.contains("://") => typed.to_owned(),
        _ if typed.starts_with(':') => format!("http://localhost{typed}"),
        _ => {
            let host = typed.split(['/', '?', '#']).next().unwrap_or_default();
            let name = host.rsplit_once(':').map_or(host, |(name, _)| name);
            let near = name.is_empty()
                || !name.contains('.')
                || name.parse::<std::net::Ipv4Addr>().is_ok();
            format!("{}://{typed}", if near { "http" } else { "https" })
        }
    };
    match Url::parse(&whole) {
        Ok(url) if matches!(url.scheme(), "http" | "https") && url.host().is_some() => Ok(url),
        _ => fail(
            "invalidInput",
            format!("{} is not the address of a web page.", head(typed, 200)),
        ),
    }
}

/// What the user has to allow before an agent sees this page: another host, or a program on this
/// PC that does not belong to the agent's folder.
pub fn outside(url: &str, folder: Option<&Path>) -> Option<String> {
    let url = Url::parse(url).ok()?;
    let here = match url.host()? {
        UrlHost::Domain(name) => name == "localhost" || name.ends_with(".localhost"),
        UrlHost::Ipv4(ip) => ip.is_loopback() || ip.is_unspecified(),
        UrlHost::Ipv6(ip) => ip.is_loopback() || ip.is_unspecified(),
    };
    if !here {
        return Some(url.host_str().unwrap_or_default().to_owned());
    }
    let port = url.port_or_known_default()?;
    let own = |folder| servers(folder).iter().any(|s| s.port == port);
    let listens = listening().values().any(|p| *p == port);
    (listens && !folder.is_some_and(own)).then(|| format!("localhost:{port}"))
}

impl Previews {
    pub fn tab(&self, thread_id: &str) -> Option<Arc<Tab>> {
        self.tabs.lock().expect("tabs").get(thread_id).cloned()
    }

    /// The thread's tab, which starts the browser when it is the first.
    pub async fn open(&self, host: &Arc<Host>, thread_id: &str) -> Result<Arc<Tab>> {
        if !host.policy()?.preview {
            return fail("denied", "The policy on this PC does not allow previews.");
        }
        let mut browser = self.browser.lock().await;
        if let Some(tab) = self.tab(thread_id) {
            tab.now.lock().expect("tab").used = Instant::now();
            return Ok(tab);
        }
        let chromium = match browser.as_ref().filter(|b| !b.ended()) {
            Some(running) => running.clone(),
            None => {
                let environment = &host.git.environment;
                let Some(program) = self::browser(environment) else {
                    return fail(
                        "notInstalled",
                        "There is no Chromium on this PC. Install Chromium or Chrome, or name one in DAR_RUNNER_BROWSER.",
                    );
                };
                let profile = host.paths.state.join("browser");
                let started = Chromium::start(&program, &profile, environment);
                let started = match started {
                    Ok(started) => Arc::new(started),
                    Err(e) => return fail("notStarted", format!("{}: {e}", program.display())),
                };
                started
                    .call("", "Target.setDiscoverTargets", json!({ "discover": true }))
                    .await?;
                started.tell(
                    "",
                    "Browser.setDownloadBehavior",
                    json!({ "behavior": "deny" }),
                );
                tokio::spawn(rest(Arc::downgrade(host), started.clone()));
                browser.insert(started).clone()
            }
        };
        self.make_room();
        let tab = Tab::new(host, thread_id, chromium).await?;
        let mut tabs = self.tabs.lock().expect("tabs");
        tabs.insert(thread_id.to_owned(), tab.clone());
        drop(tabs);
        let awaited = self.awaited.lock().expect("awaited").remove(thread_id);
        if let Some(screen) = awaited {
            tab.act(host, PreviewAct::Show { screen });
        }
        Ok(tab)
    }

    /// Closes the tab that was not used for the longest time, when there are too many.
    fn make_room(&self) {
        let oldest = {
            let tabs = self.tabs.lock().expect("tabs");
            if tabs.len() < TABS {
                return;
            }
            tabs.values()
                .map(|t| {
                    let now = t.now.lock().expect("tab");
                    (now.shown, now.used, t.thread_id.clone())
                })
                .min()
        };
        if let Some((_, _, thread_id)) = oldest {
            self.close(&thread_id);
        }
    }

    pub fn close(&self, thread_id: &str) {
        let tab = self.tabs.lock().expect("tabs").remove(thread_id);
        if let Some(tab) = tab {
            let close = json!({ "targetId": tab.target });
            tab.browser.tell("", "Target.closeTarget", close);
            tab.browser.leave([&tab.session, &tab.target]);
        }
    }

    pub fn act(&self, host: &Arc<Host>, thread_id: &str, act: PreviewAct) {
        let awaited = || self.awaited.lock().expect("awaited");
        match (self.tab(thread_id), act) {
            (Some(_), PreviewAct::Close) => self.close(thread_id),
            (Some(tab), act) => tab.act(host, act),
            (None, PreviewAct::Show { screen }) => {
                awaited().insert(thread_id.to_owned(), screen);
                tell(host, thread_id, PreviewEvent::Closed);
            }
            (None, PreviewAct::Hide) => {
                awaited().remove(thread_id);
            }
            (None, _) => {}
        }
    }

    /// Nobody looks through a connection that ended.
    pub fn hide(&self, host: &Arc<Host>) {
        self.awaited.lock().expect("awaited").clear();
        let tabs: Vec<_> = self.tabs.lock().expect("tabs").values().cloned().collect();
        for tab in tabs {
            tab.act(host, PreviewAct::Hide);
        }
    }

    pub async fn end(&self) {
        if let Some(browser) = self.browser.lock().await.take() {
            browser.end();
        }
    }
}

/// Ends the browser when nobody has used it for a while.
async fn rest(host: Weak<Host>, browser: Arc<Chromium>) {
    loop {
        tokio::time::sleep(Duration::from_secs(60)).await;
        if browser.ended() {
            return;
        }
        let Some(host) = host.upgrade() else {
            return browser.end();
        };
        let mut running = host.previews.browser.lock().await;
        let used = {
            let tabs = host.previews.tabs.lock().expect("tabs");
            tabs.values().any(|t| {
                let now = t.now.lock().expect("tab");
                now.shown || now.used.elapsed() < IDLE
            })
        };
        if !used {
            *running = None;
            return browser.end();
        }
    }
}

fn tell(host: &Host, thread_id: &str, event: PreviewEvent) {
    host.send(FromRunner::Preview {
        thread_id: thread_id.to_owned(),
        event,
    });
}

impl Tab {
    async fn new(host: &Arc<Host>, thread_id: &str, browser: Arc<Chromium>) -> Result<Arc<Self>> {
        let made = json!({ "url": "about:blank" });
        let made = browser.call("", "Target.createTarget", made).await?;
        let target = made["targetId"].as_str().unwrap_or_default().to_owned();
        let attach = json!({ "targetId": target, "flatten": true });
        let attached = browser.call("", "Target.attachToTarget", attach).await?;
        let session = attached["sessionId"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let events = browser.listen([&session, &target]);
        let tab = Arc::new(Self {
            thread_id: thread_id.to_owned(),
            browser,
            target,
            session,
            now: Mutex::new(Now {
                state: PreviewState::default(),
                shown: false,
                unseen: 0,
                sent: Instant::now(),
                picture: None,
                log: VecDeque::new(),
                fresh: 0,
                used: Instant::now(),
            }),
        });
        for method in ["Page.enable", "Runtime.enable", "Log.enable"] {
            tab.call(method, json!({})).await?;
        }
        // A page in a tab nobody looks at behaves as in front.
        tab.tell(
            "Emulation.setFocusEmulationEnabled",
            json!({ "enabled": true }),
        );
        tab.screen(Screen::default());
        tokio::spawn(tab.clone().listen(Arc::downgrade(host), events));
        Ok(tab)
    }

    async fn call(&self, method: &str, params: Value) -> Result<Value> {
        self.browser.call(&self.session, method, params).await
    }

    fn tell(&self, method: &str, params: Value) {
        self.browser.tell(&self.session, method, params);
    }

    pub fn state(&self) -> PreviewState {
        self.now.lock().expect("tab").state.clone()
    }

    /// Changes the state, and tells who looks when it is another one now.
    fn change(&self, host: &Host, change: impl FnOnce(&mut PreviewState)) {
        let state = {
            let mut now = self.now.lock().expect("tab");
            let before = now.state.clone();
            change(&mut now.state);
            if !now.shown || now.state == before {
                return;
            }
            now.state.clone()
        };
        tell(host, &self.thread_id, PreviewEvent::State { state });
    }

    fn note(&self, line: String) {
        let mut now = self.now.lock().expect("tab");
        now.log.push_back(head(&line, 2000).to_owned());
        now.fresh += 1;
        if now.log.len() > LOG {
            now.log.pop_front();
        }
        now.fresh = now.fresh.min(LOG);
    }

    async fn listen(self: Arc<Self>, host: Weak<Host>, mut events: mpsc::UnboundedReceiver<Event>) {
        while let Some(event) = events.recv().await {
            let Some(host) = host.upgrade() else { return };
            self.hear(&host, event);
        }
        // The browser ended, or the tab was closed.
        let Some(host) = host.upgrade() else { return };
        let mut tabs = host.previews.tabs.lock().expect("tabs");
        if tabs
            .get(&self.thread_id)
            .is_some_and(|t| t.session == self.session)
        {
            tabs.remove(&self.thread_id);
        }
        let again = tabs.contains_key(&self.thread_id);
        drop(tabs);
        let (shown, screen) = {
            let now = self.now.lock().expect("tab");
            (now.shown, now.state.screen)
        };
        if shown && !again {
            host.previews.act(
                &host,
                &self.thread_id,
                PreviewAct::Show {
                    screen: Some(screen),
                },
            );
        }
    }

    fn hear(self: &Arc<Self>, host: &Arc<Host>, event: Event) {
        let p = &event.params;
        let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
        let own = p["frameId"].as_str() == Some(&self.target);
        match event.method.as_str() {
            "Page.screencastFrame" => {
                self.tell(
                    "Page.screencastFrameAck",
                    json!({ "sessionId": p["sessionId"] }),
                );
                let picture = text(&p["data"]);
                self.now.lock().expect("tab").picture = Some(picture);
                self.show_next(host);
            }
            "Page.frameStartedLoading" if own => self.change(host, |s| s.loading = true),
            "Page.frameStoppedLoading" if own => {
                self.change(host, |s| s.loading = false);
                self.history(host);
            }
            "Page.frameNavigated" if p["frame"]["parentId"].is_null() => {
                let frame = &p["frame"];
                let failed = frame["unreachableUrl"].as_str();
                let url = match failed {
                    Some(url) => url.to_owned(),
                    None => text(&frame["url"]) + frame["urlFragment"].as_str().unwrap_or_default(),
                };
                self.note(format!("--- {url}"));
                self.change(host, |s| {
                    match failed {
                        None => s.error.clear(),
                        Some(_) if s.error.is_empty() => {
                            s.error = "The page could not be loaded.".into()
                        }
                        Some(_) => {}
                    }
                    s.url = shown(&url);
                });
                self.history(host);
            }
            "Page.navigatedWithinDocument" if own => {
                self.change(host, |s| s.url = shown(&text(&p["url"])));
                self.history(host);
            }
            // The title it carries is an old one.
            "Target.targetInfoChanged" => self.history(host),
            // There is only one tab: what a page opens in a new one opens here.
            "Page.windowOpen" => {
                let url = text(&p["url"]);
                if address(&url).is_ok_and(|_| url.contains("://")) {
                    self.tell("Page.navigate", json!({ "url": url }));
                }
            }
            "Target.targetCreated"
                if p["targetInfo"]["targetId"].as_str() != Some(&self.target) =>
            {
                let close = json!({ "targetId": p["targetInfo"]["targetId"] });
                self.browser.tell("", "Target.closeTarget", close);
            }
            "Page.javascriptDialogOpening" => {
                self.note(format!("{}: {}", text(&p["type"]), text(&p["message"])));
                self.tell("Page.handleJavaScriptDialog", json!({ "accept": true }));
            }
            "Inspector.targetCrashed" => self.change(host, |s| {
                s.loading = false;
                s.error = "The page crashed. Load it again.".into();
            }),
            "Runtime.consoleAPICalled" => {
                let words: Vec<String> = p["args"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(said)
                    .collect();
                self.note(format!("{}: {}", text(&p["type"]), words.join(" ")));
            }
            "Runtime.exceptionThrown" => {
                let e = &p["exceptionDetails"];
                let what = e["exception"]["description"]
                    .as_str()
                    .or(e["text"].as_str());
                self.note(format!("error: {}", what.unwrap_or_default()));
            }
            // Browsers ask for this by themselves.
            "Log.entryAdded" if text(&p["entry"]["url"]).ends_with("/favicon.ico") => {}
            "Log.entryAdded" => {
                let e = &p["entry"];
                self.note(format!(
                    "{}: {} {}",
                    text(&e["level"]),
                    text(&e["text"]),
                    text(&e["url"])
                ));
            }
            _ => {}
        }
    }

    fn show_next(&self, host: &Host) {
        let picture = {
            let mut now = self.now.lock().expect("tab");
            if now.unseen >= UNSEEN && now.sent.elapsed() > LOST {
                now.unseen = 0;
            }
            if !now.shown || now.unseen >= UNSEEN {
                return;
            }
            let Some(picture) = now.picture.take() else {
                return;
            };
            now.unseen += 1;
            now.sent = Instant::now();
            picture
        };
        tell(
            host,
            &self.thread_id,
            PreviewEvent::Picture { data: picture },
        );
    }

    /// Reads the title, and whether there are pages before and after this one.
    fn history(self: &Arc<Self>, host: &Arc<Host>) {
        let (tab, host) = (self.clone(), host.clone());
        tokio::spawn(async move {
            if let Ok(h) = tab.call("Page.getNavigationHistory", json!({})).await {
                let at = h["currentIndex"].as_u64().unwrap_or_default();
                let all = h["entries"].as_array().map_or(0, Vec::len) as u64;
                // The empty page every tab starts with is no place to go back to.
                let first = u64::from(h["entries"][0]["url"] == "about:blank");
                let title = h["entries"][at as usize]["title"]
                    .as_str()
                    .unwrap_or_default();
                tab.change(&host, |s| {
                    s.title = head(title, 300).to_owned();
                    s.back = at > first;
                    s.forward = at + 1 < all;
                });
            }
        });
    }

    fn screen(&self, screen: Screen) {
        let screen = screen.valid();
        let Screen {
            width,
            height,
            scale,
            mobile,
            dark,
        } = screen;
        self.now.lock().expect("tab").state.screen = screen;
        self.tell(
            "Emulation.setDeviceMetricsOverride",
            json!({ "width": width, "height": height, "deviceScaleFactor": scale, "mobile": mobile }),
        );
        let touch = json!({ "enabled": mobile, "maxTouchPoints": 5 });
        self.tell("Emulation.setTouchEmulationEnabled", touch);
        let agent = if mobile {
            "Mozilla/5.0 (Linux; Android 16; Pixel 9) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/150.0.0.0 Mobile Safari/537.36"
        } else {
            ""
        };
        self.tell(
            "Emulation.setUserAgentOverride",
            json!({ "userAgent": agent }),
        );
        let scheme = if dark { "dark" } else { "light" };
        let features = json!([{ "name": "prefers-color-scheme", "value": scheme }]);
        self.tell(
            "Emulation.setEmulatedMedia",
            json!({ "features": features }),
        );
    }

    fn cast(&self) {
        let Screen {
            width,
            height,
            scale,
            ..
        } = self.state().screen;
        let size = |n: u32| (f64::from(n) * scale).round();
        self.tell(
            "Page.startScreencast",
            json!({ "format": "jpeg", "quality": 75, "maxWidth": size(width), "maxHeight": size(height) }),
        );
    }

    /// Changes the size; with none it stays as it is.
    pub fn resize(&self, host: &Host, screen: Option<Screen>) {
        let before = self.state().screen;
        let Some(screen) = screen.map(Screen::valid).filter(|s| *s != before) else {
            return;
        };
        self.screen(screen);
        let (shown, state) = {
            let now = self.now.lock().expect("tab");
            (now.shown, now.state.clone())
        };
        if shown {
            self.tell("Page.stopScreencast", json!({}));
            self.cast();
            tell(host, &self.thread_id, PreviewEvent::State { state });
        }
    }

    /// What the user does. Each act is only passed on, so all of them keep their order.
    fn act(self: &Arc<Self>, host: &Arc<Host>, act: PreviewAct) {
        self.now.lock().expect("tab").used = Instant::now();
        let mouse = |kind: &str, x: f64, y: f64, more: Value| {
            let mut event = json!({ "type": kind, "x": x, "y": y });
            for (name, value) in more.as_object().into_iter().flatten() {
                event[name] = value.clone();
            }
            self.tell("Input.dispatchMouseEvent", event);
        };
        match act {
            PreviewAct::Show { screen } => {
                {
                    let mut now = self.now.lock().expect("tab");
                    now.shown = false;
                    now.unseen = 0;
                    now.picture = None;
                }
                self.resize(host, screen);
                self.now.lock().expect("tab").shown = true;
                let state = self.state();
                tell(host, &self.thread_id, PreviewEvent::State { state });
                // Starting again gives a picture also when nothing moves.
                self.tell("Page.stopScreencast", json!({}));
                self.cast();
            }
            PreviewAct::Hide => {
                let mut now = self.now.lock().expect("tab");
                if std::mem::take(&mut now.shown) {
                    now.picture = None;
                    self.tell("Page.stopScreencast", json!({}));
                }
            }
            PreviewAct::Seen => {
                {
                    let mut now = self.now.lock().expect("tab");
                    now.unseen = now.unseen.saturating_sub(1);
                }
                self.show_next(host);
            }
            PreviewAct::Open { url } => {
                let (tab, host) = (self.clone(), host.clone());
                tokio::spawn(async move {
                    if let Err(e) = tab.go(&host, &url).await {
                        tab.change(&host, |s| s.error = e.message);
                    }
                });
            }
            PreviewAct::Close => {}
            PreviewAct::Back => self.step(-1),
            PreviewAct::Forward => self.step(1),
            PreviewAct::Reload => self.tell("Page.reload", json!({})),
            PreviewAct::Move {
                x,
                y,
                held,
                modifiers,
            } => {
                let button = if held { "left" } else { "none" };
                mouse(
                    "mouseMoved",
                    x,
                    y,
                    json!({ "button": button, "buttons": u8::from(held), "modifiers": modifiers }),
                );
            }
            PreviewAct::Press {
                x,
                y,
                button,
                down,
                clicks,
                modifiers,
            } => {
                let kind = if down {
                    "mousePressed"
                } else {
                    "mouseReleased"
                };
                let button = match button {
                    Button::Left => "left",
                    Button::Middle => "middle",
                    Button::Right => "right",
                };
                mouse(
                    kind,
                    x,
                    y,
                    json!({ "button": button, "clickCount": clicks.clamp(1, 3), "modifiers": modifiers }),
                );
            }
            PreviewAct::Wheel {
                x,
                y,
                dx,
                dy,
                modifiers,
            } => {
                mouse(
                    "mouseWheel",
                    x,
                    y,
                    json!({ "deltaX": dx, "deltaY": dy, "modifiers": modifiers }),
                );
            }
            PreviewAct::Key {
                down,
                key,
                code,
                key_code,
                text,
                modifiers,
            } => {
                self.key(down, &key, &code, key_code, &text, modifiers);
            }
            PreviewAct::Text { text } => self.tell("Input.insertText", json!({ "text": text })),
            PreviewAct::Copy => {
                let (tab, host) = (self.clone(), host.clone());
                tokio::spawn(async move {
                    if let Ok(Value::String(text)) = tab.script("dar.selection()").await
                        && !text.is_empty()
                    {
                        let text = head(&text, 200_000).to_owned();
                        tell(&host, &tab.thread_id, PreviewEvent::Copied { text });
                    }
                });
            }
            PreviewAct::Pick { x, y } => {
                let (tab, host) = (self.clone(), host.clone());
                tokio::spawn(async move {
                    let found = tab.script(&format!("dar.pick({x}, {y})")).await;
                    let element = found
                        .ok()
                        .and_then(|v| serde_json::from_value::<Option<Element>>(v).ok());
                    let element = element.flatten();
                    tell(&host, &tab.thread_id, PreviewEvent::Picked { element });
                });
            }
        }
    }

    fn step(self: &Arc<Self>, by: i64) {
        let tab = self.clone();
        tokio::spawn(async move {
            let _ = tab.back(by).await;
        });
    }

    async fn back(&self, by: i64) -> Result<()> {
        let history = self.call("Page.getNavigationHistory", json!({})).await?;
        let to = history["currentIndex"].as_i64().unwrap_or_default() + by;
        let entry = usize::try_from(to).ok().map(|to| &history["entries"][to]);
        match entry.filter(|e| e["id"].is_i64() && e["url"] != "about:blank") {
            Some(entry) => {
                let entry = json!({ "entryId": entry["id"] });
                self.call("Page.navigateToHistoryEntry", entry)
                    .await
                    .map(|_| ())
            }
            None => fail("invalidInput", "There is no page to go to."),
        }
    }

    fn key(&self, down: bool, key: &str, code: &str, key_code: u32, text: &str, modifiers: u8) {
        // With Ctrl held a letter is a command, not text.
        let typed = down && !text.is_empty() && modifiers & (CTRL | META | ALT) == 0;
        let kind = match (down, typed) {
            (true, true) => "keyDown",
            (true, false) => "rawKeyDown",
            (false, _) => "keyUp",
        };
        let mut event = json!({
            "type": kind, "key": key, "code": code, "windowsVirtualKeyCode": key_code, "modifiers": modifiers,
        });
        if typed {
            event["text"] = json!(text);
        }
        self.tell("Input.dispatchKeyEvent", event);
    }

    pub async fn go(&self, host: &Host, url: &str) -> Result<()> {
        let url = address(url)?;
        self.change(host, |s| {
            s.error.clear();
            s.loading = true;
        });
        let went = self
            .call("Page.navigate", json!({ "url": url.as_str() }))
            .await;
        let error = match &went {
            Ok(went) => went["errorText"].as_str().map(|e| match e {
                "net::ERR_CONNECTION_REFUSED" => {
                    format!("Nothing answers at {url}. Is the server running?")
                }
                "net::ERR_NAME_NOT_RESOLVED" => {
                    format!("There is no {}.", url.host_str().unwrap_or_default())
                }
                "net::ERR_ABORTED" => String::new(),
                e => format!("{url} did not load: {}.", e.trim_start_matches("net::")),
            }),
            Err(e) => Some(e.message.clone()),
        };
        match error.filter(|e| !e.is_empty()) {
            None => Ok(()),
            Some(error) => {
                self.change(host, |s| {
                    s.loading = false;
                    s.error.clone_from(&error);
                });
                fail("notLoaded", error)
            }
        }
    }

    /// Runs one of the functions in `preview.js`, which the page itself cannot see.
    async fn script(&self, act: &str) -> Result<Value> {
        let world = json!({ "frameId": self.target, "worldName": "dar" });
        let world = self.call("Page.createIsolatedWorld", world).await?;
        let run = json!({
            "contextId": world["executionContextId"], "returnByValue": true,
            "expression": format!("{SCRIPT}\n{act}"),
        });
        let mut done = self.call("Runtime.evaluate", run).await?;
        if let Some(error) = done["exceptionDetails"]["exception"]["description"].as_str() {
            return fail("notStarted", head(error, 500));
        }
        let value = &mut done["result"]["value"];
        match value["error"].as_str() {
            Some(error) => fail("invalidInput", error),
            None => Ok(value["ok"].take()),
        }
    }

    /// Waits until the page has loaded and had a moment to change.
    async fn settle(&self) {
        tokio::time::sleep(Duration::from_millis(150)).await;
        let until = Instant::now() + Duration::from_secs(10);
        while self.state().loading && Instant::now() < until {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }

    /// The page in words, as the agent reads it, after what it did.
    pub async fn look(&self) -> Result<String> {
        self.settle().await;
        let state = self.state();
        let page = self.script("dar.outline()").await?;
        let n = |name: &str| page[name].as_i64().unwrap_or_default();
        let mut text = format!(
            "{} \u{2014} {}\nWindow {}x{}, scrolled to {} of {}.{}{}\n\n{}",
            state.url,
            page["title"].as_str().unwrap_or_default(),
            n("width"),
            n("window"),
            n("top"),
            n("height"),
            if state.loading { " Still loading." } else { "" },
            if state.error.is_empty() {
                String::new()
            } else {
                format!(" {}", state.error)
            },
            page["text"].as_str().unwrap_or_default(),
        );
        let fresh = self.log(true);
        if !fresh.is_empty() {
            text.push_str("\n\nNew in the console:\n");
            text.push_str(&fresh);
        }
        Ok(text)
    }

    pub async fn picture(&self) -> Result<String> {
        let take = json!({ "format": "jpeg", "quality": 80 });
        let mut taken = self.call("Page.captureScreenshot", take).await?;
        match taken["data"].take() {
            Value::String(data) => Ok(data),
            _ => fail("notStarted", "The browser gave no picture."),
        }
    }

    /// The console, or what is new in it for the agent.
    pub fn log(&self, fresh: bool) -> String {
        let mut now = self.now.lock().expect("tab");
        let from = if fresh {
            now.log.len() - now.fresh.min(now.log.len())
        } else {
            0
        };
        now.fresh = 0;
        let lines: Vec<&str> = now.log.iter().skip(from).map(String::as_str).collect();
        // An address alone is no news.
        if fresh && lines.iter().all(|l| l.starts_with("--- ")) {
            return String::new();
        }
        lines.join("\n")
    }

    /// One act of the agent.
    pub async fn agent_act(&self, host: &Host, args: &Value) -> Result<()> {
        self.now.lock().expect("tab").used = Instant::now();
        let number = args["element"].as_u64();
        let text = args["text"].as_str().unwrap_or_default();
        let spot = async || -> Result<(f64, f64)> {
            let own = match number {
                Some(n) => self.script(&format!("dar.at({n})")).await?,
                None => args.clone(),
            };
            match (own["x"].as_f64(), own["y"].as_f64()) {
                (Some(x), Some(y)) => Ok((x, y)),
                _ => fail(
                    "invalidInput",
                    "Name the element by its number, or give x and y.",
                ),
            }
        };
        let mouse = async |kind: &str, (x, y): (f64, f64), clicks: u8| {
            let held = if kind == "mouseMoved" { "none" } else { "left" };
            let event =
                json!({ "type": kind, "x": x, "y": y, "button": held, "clickCount": clicks });
            self.call("Input.dispatchMouseEvent", event).await
        };
        match args["action"].as_str().unwrap_or_default() {
            kind @ ("click" | "double_click") => {
                let at = spot().await?;
                mouse("mouseMoved", at, 0).await?;
                for clicks in 1..=if kind == "click" { 1 } else { 2 } {
                    mouse("mousePressed", at, clicks).await?;
                    mouse("mouseReleased", at, clicks).await?;
                }
            }
            "hover" => {
                let at = spot().await?;
                mouse("mouseMoved", at, 0).await?;
            }
            "type" => {
                let done = match number {
                    Some(n) => {
                        self.script(&format!("dar.fill({n}, {})", json!(text)))
                            .await?
                            == true
                    }
                    None => false,
                };
                if !done && text.is_empty() {
                    self.press("Backspace").await?;
                } else if !done {
                    self.call("Input.insertText", json!({ "text": text }))
                        .await?;
                }
            }
            "press" => self.press(args["key"].as_str().unwrap_or_default()).await?,
            "scroll" => match number {
                Some(n) => {
                    self.script(&format!("dar.at({n})")).await?;
                }
                None => {
                    let screen = self.state().screen;
                    let by = args["by"]
                        .as_f64()
                        .unwrap_or(f64::from(screen.height) * 0.8);
                    let (x, y) = (
                        f64::from(screen.width) / 2.0,
                        f64::from(screen.height) / 2.0,
                    );
                    let event =
                        json!({ "type": "mouseWheel", "x": x, "y": y, "deltaX": 0, "deltaY": by });
                    self.call("Input.dispatchMouseEvent", event).await?;
                }
            },
            "back" => self.back(-1).await?,
            "forward" => self.back(1).await?,
            "reload" => {
                self.call("Page.reload", json!({})).await?;
            }
            "size" => {
                let now = self.state().screen;
                let side = |name: &str, now: u32| {
                    let n = args[name].as_u64().and_then(|n| u32::try_from(n).ok());
                    n.unwrap_or(now)
                };
                let screen = Screen {
                    width: side("width", now.width),
                    height: side("height", now.height),
                    mobile: args["mobile"].as_bool().unwrap_or(now.mobile),
                    dark: args["dark"].as_bool().unwrap_or(now.dark),
                    ..now
                };
                self.resize(host, Some(screen));
            }
            _ => return fail("invalidInput", "There is no such action."),
        }
        Ok(())
    }

    /// A key such as `Enter`, `a` or `Control+Shift+K`.
    async fn press(&self, chord: &str) -> Result<()> {
        let Some((modifiers, key, code, key_code, text)) = chord_of(chord) else {
            return fail(
                "invalidInput",
                format!("There is no key {}.", head(chord, 40)),
            );
        };
        self.key(true, &key, &code, key_code, &text, modifiers);
        self.key(false, &key, &code, key_code, "", modifiers);
        // An answer means that both keys were handled.
        self.call("Runtime.evaluate", json!({ "expression": "0" }))
            .await
            .map(|_| ())
    }
}

/// The empty page is no address.
fn shown(url: &str) -> String {
    if url == "about:blank" {
        String::new()
    } else {
        head(url, 4000).into()
    }
}

/// An argument of `console.log` in words.
fn said(value: &Value) -> String {
    if let Some(text) = value["value"].as_str() {
        return text.to_owned();
    }
    let fields = value["preview"]["properties"].as_array();
    if let Some(fields) = fields.filter(|_| value["subtype"] != "error") {
        let list = value["subtype"] == "array";
        let fields: Vec<String> = fields
            .iter()
            .map(|f| {
                let v = f["value"].as_str().unwrap_or_default();
                if list {
                    v.to_owned()
                } else {
                    format!("{}: {v}", f["name"].as_str().unwrap_or_default())
                }
            })
            .collect();
        let fields = fields.join(", ");
        return if list {
            format!("[{fields}]")
        } else {
            format!("{{{fields}}}")
        };
    }
    match (&value["value"], value["description"].as_str()) {
        (Value::Null, Some(text)) => text.to_owned(),
        (Value::Null, None) => value["type"].as_str().unwrap_or("null").to_owned(),
        (other, _) => other.to_string(),
    }
}

type Chord = (u8, String, String, u32, String);

fn chord_of(chord: &str) -> Option<Chord> {
    let mut modifiers = 0;
    let mut rest = chord.trim();
    // The last "+" can be the key itself.
    while let Some((name, more)) = rest
        .split_once('+')
        .filter(|(n, m)| !n.is_empty() && !m.is_empty())
    {
        modifiers |= match name.to_lowercase().as_str() {
            "ctrl" | "control" => CTRL,
            "shift" => SHIFT,
            "alt" => ALT,
            "meta" | "cmd" | "super" => META,
            _ => return None,
        };
        rest = more;
    }
    let named = [
        ("Enter", 13, "\r"),
        ("Tab", 9, ""),
        ("Escape", 27, ""),
        ("Backspace", 8, ""),
        ("Delete", 46, ""),
        ("Space", 32, " "),
        ("ArrowLeft", 37, ""),
        ("ArrowUp", 38, ""),
        ("ArrowRight", 39, ""),
        ("ArrowDown", 40, ""),
        ("Home", 36, ""),
        ("End", 35, ""),
        ("PageUp", 33, ""),
        ("PageDown", 34, ""),
    ];
    if let Some((name, key_code, text)) = named.iter().find(|(n, ..)| n.eq_ignore_ascii_case(rest))
    {
        let key = if *name == "Space" { " " } else { name };
        return Some((
            modifiers,
            key.into(),
            (*name).into(),
            *key_code,
            (*text).into(),
        ));
    }
    if let Some(n) = rest
        .strip_prefix(['F', 'f'])
        .and_then(|n| n.parse::<u32>().ok())
        && (1..=12).contains(&n)
    {
        return Some((
            modifiers,
            format!("F{n}"),
            format!("F{n}"),
            111 + n,
            String::new(),
        ));
    }
    let mut characters = rest.chars();
    let c = characters.next().filter(|_| characters.next().is_none())?;
    let c = if modifiers & SHIFT != 0 {
        c.to_ascii_uppercase()
    } else {
        c
    };
    let (code, key_code) = match c.to_ascii_uppercase() {
        up @ 'A'..='Z' => (format!("Key{up}"), up as u32),
        n @ '0'..='9' => (format!("Digit{n}"), n as u32),
        _ => (String::new(), 0),
    };
    Some((modifiers, c.to_string(), code, key_code, c.to_string()))
}

/// Ports of this PC where something answers, by socket.
fn listening() -> HashMap<String, u16> {
    let mut ports = HashMap::new();
    for file in ["/proc/net/tcp", "/proc/net/tcp6"] {
        let table = std::fs::read_to_string(file).unwrap_or_default();
        for line in table.lines().skip(1) {
            let fields: Vec<&str> = line.split_whitespace().collect();
            // 0A: it listens.
            if let [_, address, _, "0A", _, _, _, _, _, inode, ..] = fields.as_slice()
                && let Some(port) = address.rsplit(':').next()
                && let Ok(port) = u16::from_str_radix(port, 16)
            {
                ports.insert(format!("socket:[{inode}]"), port);
            }
        }
    }
    ports
}

/// Web servers that the user's programs started in this folder.
pub fn servers(folder: &Path) -> Vec<LocalServer> {
    let ports = listening();
    let mut found = Vec::new();
    let mut seen = HashSet::new();
    for process in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let path = process.path();
        // Those of other users cannot be read.
        if !std::fs::read_link(path.join("cwd")).is_ok_and(|cwd| cwd.starts_with(folder)) {
            continue;
        }
        for file in std::fs::read_dir(path.join("fd"))
            .into_iter()
            .flatten()
            .flatten()
        {
            let Ok(link) = std::fs::read_link(file.path()) else {
                continue;
            };
            if let Some(port) = ports.get(&*link.to_string_lossy())
                && seen.insert(*port)
            {
                let name = std::fs::read_to_string(path.join("comm")).unwrap_or_default();
                found.push(LocalServer {
                    port: *port,
                    name: name.trim().to_owned(),
                });
            }
        }
    }
    found.sort_by_key(|s| s.port);
    found
}

#[cfg(test)]
#[path = "preview_tests.rs"]
mod tests;
