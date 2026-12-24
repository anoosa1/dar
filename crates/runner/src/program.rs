//! An agent program: a process that reads and writes JSON lines.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dar_agent_protocol::tail;
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

/// Longest line of an agent; images in tool results make them long.
const MAX_LINE: u64 = 64 * 1024 * 1024;

pub struct Program {
    pub pid: u32,
    input: mpsc::UnboundedSender<Value>,
    pub lines: mpsc::Receiver<Value>,
    errors: Arc<Mutex<String>>,
}

impl Program {
    pub fn start(
        program: &Path,
        args: &[String],
        work: &Path,
        environment: &BTreeMap<OsString, OsString>,
    ) -> std::io::Result<Self> {
        let mut child = tokio::process::Command::new(program)
            .args(args)
            .current_dir(work)
            .env_clear()
            .envs(environment)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // Everything it starts can be ended together.
            .process_group(0)
            .spawn()?;
        let pid = child.id().unwrap_or_default();
        let (input, mut wanted) = mpsc::unbounded_channel::<Value>();
        let mut stdin = child.stdin.take().expect("piped");
        tokio::spawn(async move {
            while let Some(value) = wanted.recv().await {
                let line = format!("{value}\n");
                if stdin.write_all(line.as_bytes()).await.is_err() || stdin.flush().await.is_err() {
                    break;
                }
            }
        });
        let errors = Arc::new(Mutex::new(String::new()));
        let mut stderr = child.stderr.take().expect("piped");
        let kept = errors.clone();
        let reading = tokio::spawn(async move {
            let mut buffer = [0u8; 4096];
            while let Ok(n @ 1..) = stderr.read(&mut buffer).await {
                let mut kept = kept.lock().expect("errors");
                kept.push_str(&String::from_utf8_lossy(&buffer[..n]));
                let last = tail(&kept, 4000).to_owned();
                *kept = last;
            }
        });
        let mut stdout = BufReader::new(child.stdout.take().expect("piped"));
        let (found, lines) = mpsc::channel(256);
        tokio::spawn(async move {
            let mut line = Vec::new();
            loop {
                line.clear();
                match (&mut stdout)
                    .take(MAX_LINE)
                    .read_until(b'\n', &mut line)
                    .await
                {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                // Anything else a program prints is not for us.
                if let Ok(value) = serde_json::from_slice::<Value>(&line)
                    && found.send(value).await.is_err()
                {
                    break;
                }
            }
            // The channel closes only when the program is gone and its errors are read.
            let _ = tokio::time::timeout(Duration::from_secs(2), reading).await;
            let _ = child.wait().await;
            drop(found);
        });
        Ok(Self {
            pid,
            input,
            lines,
            errors,
        })
    }

    pub fn write(&self, value: Value) {
        let _ = self.input.send(value);
    }

    /// The end of what it printed as errors.
    pub fn errors(&self) -> String {
        self.errors.lock().expect("errors").trim().to_owned()
    }

    /// Ends the program and everything it started: politely first.
    pub fn end(&self) {
        let group = nix::unistd::Pid::from_raw(self.pid.cast_signed());
        if self.pid == 0 {
            return;
        }
        let _ = nix::sys::signal::killpg(group, nix::sys::signal::Signal::SIGTERM);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(3)).await;
            let _ = nix::sys::signal::killpg(group, nix::sys::signal::Signal::SIGKILL);
        });
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        self.end();
    }
}
