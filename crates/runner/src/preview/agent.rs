//! What an agent does in the preview: it reads the page in words, and names elements as in T3
//! Code, by their number in what it read, a selector, their text or their role.

use std::path::PathBuf;
use std::time::Duration;

use dar_agent_protocol::head;
use serde_json::{Value, json};
use tokio::time::Instant;

use super::{Tab, chord_of};
use crate::dialect::list;
use crate::state::{Result, fail};

/// How long a dialog waits for the agent's answer.
const DIALOG: Duration = Duration::from_secs(10);
/// For so long after its last act a tab counts as the agent's.
const BUSY: Duration = Duration::from_secs(60);
const VALUE: usize = 64 * 1024;

/// A dialog that holds the page.
#[derive(Clone, Debug, PartialEq)]
pub struct Dialog {
    pub number: u64,
    pub kind: String,
    pub message: String,
}

impl Tab {
    /// Waits until the page has loaded and had a moment to change.
    pub async fn settle(&self) {
        tokio::time::sleep(Duration::from_millis(150)).await;
        let until = Instant::now() + Duration::from_secs(10);
        while self.state().loading && self.dialog().is_none() && Instant::now() < until {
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

    /// A picture as `png` or `jpeg`, in Base64.
    pub async fn picture(&self, format: &str) -> Result<String> {
        let take = match format {
            "png" => json!({ "format": "png" }),
            _ => json!({ "format": "jpeg", "quality": 80 }),
        };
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

    /// Called for a dialog of the page. It waits only for an agent that uses the page.
    pub(super) fn ask(self: &std::sync::Arc<Self>, kind: String, message: String) {
        let number = {
            let mut now = self.now.lock().expect("tab");
            let busy = now.agent.is_some_and(|at| at.elapsed() < BUSY);
            if !busy {
                None
            } else {
                now.dialogs += 1;
                let number = now.dialogs;
                now.dialog = Some(Dialog {
                    number,
                    kind,
                    message,
                });
                Some(number)
            }
        };
        let accept = json!({ "accept": true });
        let Some(number) = number else {
            return self.tell("Page.handleJavaScriptDialog", accept);
        };
        let tab = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(DIALOG).await;
            if tab.dialog().is_some_and(|d| d.number == number) {
                tab.tell("Page.handleJavaScriptDialog", accept);
            }
        });
    }

    pub fn dialog(&self) -> Option<Dialog> {
        self.now.lock().expect("tab").dialog.clone()
    }

    /// Nothing else works while a dialog is open.
    pub fn free(&self) -> Result<()> {
        let mut now = self.now.lock().expect("tab");
        now.used = Instant::now();
        now.agent = Some(Instant::now());
        match &now.dialog {
            Some(dialog) => fail(
                "conflict",
                format!(
                    "The page shows a dialog ({}: {}). Answer it with preview_dialog.",
                    dialog.kind, dialog.message
                ),
            ),
            None => Ok(()),
        }
    }

    pub async fn answer(&self, accept: bool, text: Option<String>) -> Result<()> {
        if self.dialog().is_none() {
            return fail("notFound", "The page shows no dialog.");
        }
        let mut answer = json!({ "accept": accept });
        if let Some(text) = text {
            answer["promptText"] = json!(text);
        }
        self.call("Page.handleJavaScriptDialog", answer).await?;
        self.now.lock().expect("tab").dialog = None;
        Ok(())
    }

    /// Does something, until it is done or the page shows a dialog.
    pub async fn until_dialog<T>(&self, act: impl Future<Output = Result<T>>) -> Result<Option<T>> {
        let dialog = async {
            while self.dialog().is_none() {
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
        };
        tokio::select! {
            done = act => done.map(Some),
            () = dialog => Ok(None),
        }
    }

    /// The number of the element that a locator names.
    async fn find(&self, locator: &str) -> Result<u64> {
        let found = self
            .script(&format!("dar.find({})", json!(locator)))
            .await?;
        Ok(found.as_u64().unwrap_or_default())
    }

    async fn spot(&self, number: u64) -> Result<(f64, f64)> {
        let at = self.script(&format!("dar.at({number})")).await?;
        let side = |name: &str| at[name].as_f64().unwrap_or_default();
        Ok((side("x"), side("y")))
    }

    async fn mouse(
        &self,
        kind: &str,
        (x, y): (f64, f64),
        button: &str,
        clicks: u64,
    ) -> Result<Value> {
        let held = u8::from(kind != "mouseReleased" && button == "left");
        let event = json!({
            "type": kind, "x": x, "y": y, "button": button, "buttons": held, "clickCount": clicks,
        });
        self.call("Input.dispatchMouseEvent", event).await
    }

    /// One act of the agent. `files` are those it may upload.
    pub async fn agent_act(&self, args: &Value, files: &[PathBuf]) -> Result<()> {
        let named = |name: &str| args[name].as_str().filter(|s| !s.is_empty());
        let element = async |name: &str| -> Result<Option<u64>> {
            let selector = named("selector").filter(|_| name == "locator");
            let locator = named(name).map(str::to_owned);
            match locator.or(selector.map(|s| format!("css={s}"))) {
                Some(locator) => self.find(&locator).await.map(Some),
                None => Ok(None),
            }
        };
        let needed = async |name: &str| match element(name).await? {
            Some(number) => Ok(number),
            None => fail("invalidInput", format!("{name} is missing.")),
        };
        let spot = async || match element("locator").await? {
            Some(number) => self.spot(number).await,
            None => match (args["x"].as_f64(), args["y"].as_f64()) {
                (Some(x), Some(y)) => Ok((x, y)),
                _ => fail("invalidInput", "Give a locator, or x and y."),
            },
        };
        match args["action"].as_str().unwrap_or_default() {
            "click" => {
                let at = spot().await?;
                let other = named("button").filter(|b| ["right", "middle"].contains(b));
                let button = other.unwrap_or("left");
                self.mouse("mouseMoved", at, "none", 0).await?;
                for clicks in 1..=args["clickCount"].as_u64().unwrap_or(1).clamp(1, 3) {
                    self.mouse("mousePressed", at, button, clicks).await?;
                    self.mouse("mouseReleased", at, button, clicks).await?;
                }
            }
            "hover" => {
                let at = spot().await?;
                self.mouse("mouseMoved", at, "none", 0).await?;
            }
            "type" => self.write(element("locator").await?, args).await?,
            "select" => {
                let number = needed("locator").await?;
                let values = &args["values"];
                self.script(&format!("dar.choose({number}, {values})"))
                    .await?;
            }
            "drag" => {
                let (from, to) = (needed("source").await?, needed("target").await?);
                self.drag(from, to).await?;
            }
            "upload" => {
                let number = needed("locator").await?;
                let object = self.element(number).await?;
                let set = json!({ "files": files, "objectId": object });
                self.call("DOM.setFileInputFiles", set).await?;
            }
            "press" => {
                let mut chord: Vec<&str> =
                    list(&args["modifiers"]).filter_map(Value::as_str).collect();
                chord.push(named("key").unwrap_or_default());
                self.press(&chord.join("+")).await?;
            }
            "scroll" => {
                let (x, y) = match element("locator").await? {
                    Some(number) => self.spot(number).await?,
                    None => {
                        let screen = self.state().screen;
                        (
                            f64::from(screen.width) / 2.0,
                            f64::from(screen.height) / 2.0,
                        )
                    }
                };
                let by = |name: &str| args[name].as_f64().unwrap_or_default();
                let event = json!({
                    "type": "mouseWheel", "x": x, "y": y,
                    "deltaX": by("deltaX"), "deltaY": by("deltaY"),
                });
                self.call("Input.dispatchMouseEvent", event).await?;
            }
            _ => return fail("invalidInput", "There is no such action."),
        }
        Ok(())
    }

    async fn write(&self, number: Option<u64>, args: &Value) -> Result<()> {
        let text = args["text"].as_str().unwrap_or_default();
        let clear = args["clear"] == true;
        match number {
            Some(number) if clear => {
                let done = self
                    .script(&format!("dar.fill({number}, {})", json!(text)))
                    .await?;
                if done == true {
                    return Ok(());
                }
            }
            Some(number) => {
                self.script(&format!("dar.caret({number})")).await?;
            }
            None if clear => self.press("Control+a").await?,
            None => {}
        }
        if !text.is_empty() {
            self.call("Input.insertText", json!({ "text": text }))
                .await?;
        } else if clear {
            self.press("Backspace").await?;
        }
        Ok(())
    }

    /// Pages take dragged things in two ways: by the movements of the mouse, or as data that
    /// the browser hands over.
    async fn drag(&self, from: u64, to: u64) -> Result<()> {
        let intercept = |on: bool| json!({ "enabled": on });
        self.now.lock().expect("tab").dragged = None;
        self.call("Input.setInterceptDrags", intercept(true))
            .await?;
        let dragged = async {
            let (x, y) = self.spot(from).await?;
            self.mouse("mouseMoved", (x, y), "none", 0).await?;
            self.mouse("mousePressed", (x, y), "left", 1).await?;
            self.mouse("mouseMoved", (x + 6.0, y + 6.0), "left", 1)
                .await?;
            tokio::time::sleep(Duration::from_millis(80)).await;
            let there = self.script(&format!("dar.spot({to})")).await?;
            let side = |name: &str| there[name].as_f64().unwrap_or_default();
            let (to_x, to_y) = (side("x"), side("y"));
            let data = self.now.lock().expect("tab").dragged.take();
            if let Some(data) = data {
                for kind in ["dragEnter", "dragOver", "drop"] {
                    let event = json!({ "type": kind, "x": to_x, "y": to_y, "data": data });
                    self.call("Input.dispatchDragEvent", event).await?;
                }
            } else {
                for step in 1..=8 {
                    let part = f64::from(step) / 8.0;
                    let at = (x + (to_x - x) * part, y + (to_y - y) * part);
                    self.mouse("mouseMoved", at, "left", 1).await?;
                }
            }
            self.mouse("mouseReleased", (to_x, to_y), "left", 1).await
        };
        let done = dragged.await;
        self.tell("Input.setInterceptDrags", intercept(false));
        done.map(|_| ())
    }

    /// Runs what the agent wrote, in the page itself.
    pub async fn evaluate(&self, expression: &str, wait: bool) -> Result<Value> {
        let run = json!({
            "expression": expression, "awaitPromise": wait, "returnByValue": true,
            "userGesture": true,
        });
        let mut done = self.call("Runtime.evaluate", run).await?;
        let error = &done["exceptionDetails"];
        if !error.is_null() {
            let said = error["exception"]["description"].as_str();
            let said = said.or(error["text"].as_str()).unwrap_or("It failed.");
            return fail("notStarted", head(said, 2000));
        }
        let result = &mut done["result"];
        if let Some(plain) = result["unserializableValue"].as_str() {
            return Ok(json!({ "value": plain }));
        }
        let value = result["value"].take();
        let text = value.to_string();
        Ok(match text.len() > VALUE {
            true => json!({ "value": head(&text, VALUE), "truncated": true }),
            false => json!({ "value": value }),
        })
    }

    /// Waits until everything asked for is true of the page.
    pub async fn wait_for(&self, args: &Value, limit: Duration) -> Result<()> {
        let mut asked = Vec::new();
        for (name, start) in [("locator", ""), ("selector", "css=")] {
            if let Some(locator) = args[name].as_str() {
                asked.push(format!("dar.there({})", json!(format!("{start}{locator}"))));
            }
        }
        if let Some(text) = args["text"].as_str() {
            asked.push(format!("dar.says({})", json!(text)));
        }
        let part = args["urlIncludes"].as_str();
        if asked.is_empty() && part.is_none() {
            return fail(
                "invalidInput",
                "Give a locator, selector, text or urlIncludes.",
            );
        }
        let until = Instant::now() + limit;
        loop {
            let mut met = part.is_none_or(|part| self.state().url.contains(part));
            for one in &asked {
                // While another page loads there is nothing to ask.
                met = met && self.script(one).await.is_ok_and(|v| v == true);
            }
            if met {
                return Ok(());
            }
            if Instant::now() > until {
                return fail("timeout", "This did not happen in time.");
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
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
