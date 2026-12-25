//! A video of a preview. The pictures that Chromium gives anyway are drawn in a page of their
//! own, which makes the video: so no other program is needed.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use dar_agent_protocol::Screen;
use serde_json::json;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use super::Tab;
use super::sheet::Sheet;
use crate::host::Host;
use crate::state::{Result, fail, failure, write_private};

const MOST: u64 = 50 * 1024 * 1024;
const LONGEST: Duration = Duration::from_secs(10 * 60);
const PART: u64 = 3 * 512 * 1024;

const SCRIPT: &str = r"
(() => {
  const canvas = document.createElement('canvas');
  [canvas.width, canvas.height] = [WIDTH, HEIGHT];
  document.body.append(canvas);
  const pen = canvas.getContext('2d');
  const parts = [];
  const recorder = new MediaRecorder(canvas.captureStream(20), { mimeType: 'video/webm', videoBitsPerSecond: 1500000 });
  recorder.ondataavailable = (e) => parts.push(e.data);
  let video;
  globalThis.dar = {
    add: async (data) => {
      const bytes = Uint8Array.from(atob(data), (c) => c.charCodeAt(0));
      const picture = await createImageBitmap(new Blob([bytes], { type: 'image/jpeg' }));
      pen.drawImage(picture, 0, 0, canvas.width, canvas.height);
      if (recorder.state === 'inactive') recorder.start(1000);
    },
    end: () => new Promise((done) => {
      if (recorder.state === 'inactive') return done(0);
      recorder.onstop = () => done((video = new Blob(parts, { type: 'video/webm' })).size);
      recorder.stop();
    }),
    part: (from, size) => new Promise((done) => {
      const reader = new FileReader();
      reader.onload = () => done(reader.result.split(',')[1]);
      reader.readAsDataURL(video.slice(from, from + size));
    }),
  };
})()";

pub struct Recording {
    /// Only the newest picture waits.
    pictures: watch::Sender<String>,
    sheet: Arc<Sheet>,
    drawing: JoinHandle<()>,
}

impl Recording {
    pub fn add(&self, picture: String) {
        let _ = self.pictures.send(picture);
    }
}

impl Tab {
    pub fn records(&self) -> bool {
        self.now.lock().expect("tab").recording.is_some()
    }

    pub async fn record(&self, host: &Arc<Host>) -> Result<()> {
        if self.records() {
            return fail("conflict", "This tab is recorded already.");
        }
        let Screen {
            width,
            height,
            scale,
            ..
        } = self.state().screen;
        let even = |n: u32| (f64::from(n) * scale / 2.0).round() as u32 * 2;
        let sheet = Arc::new(Sheet::open(host.previews.chromium(host).await?).await?);
        let script = SCRIPT
            .replace("WIDTH", &even(width).to_string())
            .replace("HEIGHT", &even(height).to_string());
        sheet.run(&script).await?;
        let (pictures, mut newest) = watch::channel(String::new());
        let page = sheet.clone();
        let drawing = tokio::spawn(async move {
            let draw = async {
                while newest.changed().await.is_ok() {
                    let picture = newest.borrow_and_update().clone();
                    if page
                        .run(&format!("dar.add({})", json!(picture)))
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
            };
            let _ = tokio::time::timeout(LONGEST, draw).await;
        });
        self.now.lock().expect("tab").recording = Some(Recording {
            pictures,
            sheet,
            drawing,
        });
        // Starting again gives a picture also when nothing moves.
        self.tell("Page.stopScreencast", json!({}));
        self.cast();
        Ok(())
    }

    /// Ends the recording and puts it into a file.
    pub async fn recorded(&self, file: &Path) -> Result<u64> {
        let (recording, shown) = {
            let mut now = self.now.lock().expect("tab");
            (now.recording.take(), now.shown)
        };
        let Some(Recording {
            pictures,
            sheet,
            drawing,
        }) = recording
        else {
            return fail("conflict", "This tab is not recorded.");
        };
        if !shown {
            self.tell("Page.stopScreencast", json!({}));
        }
        // What waits is still drawn.
        drop(pictures);
        let _ = tokio::time::timeout(Duration::from_secs(5), drawing).await;
        let size = sheet.run("dar.end()").await?.as_u64().unwrap_or_default();
        if size == 0 {
            return fail("notStarted", "Nothing was recorded.");
        }
        if size > MOST {
            return fail("tooLarge", "The recording is larger than 50 MiB.");
        }
        let mut video = Vec::new();
        while (video.len() as u64) < size {
            let part = format!("dar.part({}, {PART})", video.len());
            let part = sheet.run(&part).await?;
            let part = B64
                .decode(part.as_str().unwrap_or_default())
                .unwrap_or_default();
            if part.is_empty() {
                return fail("notStarted", "The recording could not be read.");
            }
            video.extend(part);
        }
        write_private(file, &video).map_err(|e| failure("notWritable", e.to_string()))?;
        Ok(size)
    }
}
