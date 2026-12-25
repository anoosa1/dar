//! A page of the browser that belongs to no thread: nobody sees it, and it has no network.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::said;
use crate::cdp::{Chromium, Event};
use crate::host::Host;
use crate::state::{Result, fail};

/// The highest picture; the height that is answered may be more.
const PICTURE: u64 = 4000;
const LINES: usize = 60;

pub struct Sheet {
    browser: Arc<Chromium>,
    target: String,
    session: String,
    events: Mutex<mpsc::UnboundedReceiver<Event>>,
}

impl Sheet {
    pub async fn open(browser: Arc<Chromium>) -> Result<Self> {
        let made = json!({ "url": "about:blank" });
        let made = browser.call("", "Target.createTarget", made).await?;
        let target = made["targetId"].as_str().unwrap_or_default().to_owned();
        let attach = json!({ "targetId": target, "flatten": true });
        let attached = browser.call("", "Target.attachToTarget", attach).await?;
        let session = attached["sessionId"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let events = Mutex::new(browser.listen([&session, &target]));
        let sheet = Self {
            browser,
            target,
            session,
            events,
        };
        for method in ["Page.enable", "Runtime.enable", "Network.enable"] {
            sheet.call(method, json!({})).await?;
        }
        let offline = json!({
            "offline": true, "latency": 0, "downloadThroughput": 0, "uploadThroughput": 0,
        });
        sheet
            .call("Network.emulateNetworkConditions", offline)
            .await?;
        Ok(sheet)
    }

    pub async fn call(&self, method: &str, params: Value) -> Result<Value> {
        self.browser.call(&self.session, method, params).await
    }

    pub async fn run(&self, expression: &str) -> Result<Value> {
        let run = json!({
            "expression": expression, "awaitPromise": true, "returnByValue": true,
        });
        let mut done = self.call("Runtime.evaluate", run).await?;
        if let Some(error) = done["exceptionDetails"]["exception"]["description"].as_str() {
            return fail("notStarted", dar_agent_protocol::head(error, 500));
        }
        Ok(done["result"]["value"].take())
    }

    /// What the page wrote to its console so far.
    fn log(&self) -> Vec<String> {
        let mut lines = Vec::new();
        let mut events = self.events.lock().expect("events");
        while let Ok(event) = events.try_recv() {
            let p = &event.params;
            let line = match event.method.as_str() {
                "Runtime.consoleAPICalled" => {
                    let words: Vec<String> = crate::dialect::list(&p["args"]).map(said).collect();
                    format!(
                        "{}: {}",
                        p["type"].as_str().unwrap_or_default(),
                        words.join(" ")
                    )
                }
                "Runtime.exceptionThrown" => {
                    let e = &p["exceptionDetails"];
                    let what = e["exception"]["description"].as_str();
                    format!("error: {}", what.or(e["text"].as_str()).unwrap_or_default())
                }
                _ => continue,
            };
            if lines.len() < LINES {
                lines.push(dar_agent_protocol::head(&line, 1000).to_owned());
            }
        }
        lines
    }
}

impl Drop for Sheet {
    fn drop(&mut self) {
        let close = json!({ "targetId": self.target });
        self.browser.tell("", "Target.closeTarget", close);
        self.browser.leave([&self.session, &self.target]);
    }
}

/// How a finished page looks.
pub struct Looked {
    /// A PNG in Base64.
    pub picture: String,
    pub height: u64,
    pub log: Vec<String>,
}

pub async fn look(host: &Arc<Host>, html: &str, width: u32, dark: bool) -> Result<Looked> {
    let sheet = Sheet::open(host.previews.chromium(host).await?).await?;
    let size = json!({ "width": width, "height": 600, "deviceScaleFactor": 1, "mobile": false });
    sheet
        .call("Emulation.setDeviceMetricsOverride", size)
        .await?;
    let scheme = if dark { "dark" } else { "light" };
    let features = json!([{ "name": "prefers-color-scheme", "value": scheme }]);
    let media = json!({ "features": features });
    sheet.call("Emulation.setEmulatedMedia", media).await?;
    let content = json!({ "frameId": sheet.target, "html": html });
    sheet.call("Page.setDocumentContent", content).await?;
    tokio::time::sleep(Duration::from_millis(400)).await;
    let height = sheet.run("Math.ceil(document.documentElement.getBoundingClientRect().height)");
    let height = height.await?.as_u64().unwrap_or_default();
    let shown = height.clamp(1, PICTURE);
    let take = json!({
        "format": "png", "captureBeyondViewport": true,
        "clip": { "x": 0, "y": 0, "width": width, "height": shown, "scale": 1 },
    });
    let mut taken = sheet.call("Page.captureScreenshot", take).await?;
    let Value::String(picture) = taken["data"].take() else {
        return fail("notStarted", "The browser gave no picture.");
    };
    Ok(Looked {
        picture,
        height,
        log: sheet.log(),
    })
}
