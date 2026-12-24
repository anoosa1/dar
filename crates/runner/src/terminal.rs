//! Terminals of threads: a login shell in the workspace, kept while the runner runs.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::ffi::OsString;
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use nix::pty::{Winsize, openpty};
use serde_json::{Value, json};
use tokio::io::unix::AsyncFd;
use tokio::sync::Notify;

use crate::state::{Result, fail, failure};

/// Output kept for a page that opens the terminal again.
const KEPT: usize = 1024 * 1024;
const ANSWER: usize = 256 * 1024;
const WAIT: Duration = Duration::from_secs(20);
const TERMINALS: usize = 24;

#[derive(Default)]
struct Output {
    /// Offset of the first kept byte.
    start: u64,
    bytes: VecDeque<u8>,
    exited: bool,
    code: Option<i32>,
}

struct Terminal {
    master: AsyncFd<OwnedFd>,
    pid: u32,
    output: Mutex<Output>,
    more: Notify,
}

impl Drop for Terminal {
    fn drop(&mut self) {
        hang_up(self.pid);
    }
}

fn hang_up(pid: u32) {
    let group = nix::unistd::Pid::from_raw(pid.cast_signed());
    let _ = nix::sys::signal::killpg(group, nix::sys::signal::Signal::SIGHUP);
}

fn watch(fd: OwnedFd) -> std::io::Result<AsyncFd<OwnedFd>> {
    // SAFETY: an `OwnedFd` stays open and the same for as long as the `AsyncFd` owns it.
    Ok(unsafe { AsyncFd::register(fd) }?)
}

#[derive(Clone, Default)]
pub struct Terminals(Arc<Mutex<Open>>);

/// By thread and tab.
type Open = HashMap<(String, String), Arc<Terminal>>;

fn size(rows: u16, cols: u16) -> Winsize {
    Winsize {
        ws_row: rows,
        ws_col: cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    }
}

impl Terminals {
    fn find(&self, thread_id: &str, tab: &str) -> Option<Arc<Terminal>> {
        let key = (thread_id.to_owned(), tab.to_owned());
        self.0.lock().expect("terminals").get(&key).cloned()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn open(
        &self,
        environment: &BTreeMap<OsString, OsString>,
        work: &Path,
        thread_id: &str,
        tab: &str,
        rows: u16,
        cols: u16,
        command: Option<&str>,
    ) -> Result<Value> {
        if let Some(old) = self.find(thread_id, tab)
            && !old.output.lock().expect("output").exited
        {
            self.resize(thread_id, tab, rows, cols);
            let output = old.output.lock().expect("output");
            let end = output.start + output.bytes.len() as u64;
            return Ok(json!({ "tabId": tab, "start": output.start, "end": end }));
        }
        let mut terminals = self.0.lock().expect("terminals");
        if terminals.len() >= TERMINALS {
            terminals.retain(|_, t| !t.output.lock().expect("output").exited);
            if terminals.len() >= TERMINALS {
                return fail("quotaExceeded", "Close a terminal first.");
            }
        }
        let system = |e: nix::Error| failure("terminalFailed", e.to_string());
        let pair = openpty(Some(&size(rows, cols)), None).map_err(system)?;
        let flags = nix::fcntl::OFlag::O_NONBLOCK;
        nix::fcntl::fcntl(&pair.master, nix::fcntl::F_SETFL(flags)).map_err(system)?;
        let closing = nix::fcntl::FdFlag::FD_CLOEXEC;
        nix::fcntl::fcntl(&pair.master, nix::fcntl::F_SETFD(closing)).map_err(system)?;
        let shell = environment
            .get(&OsString::from("SHELL"))
            .cloned()
            .unwrap_or_else(|| "/bin/sh".into());
        let side = || pair.slave.try_clone().map(Stdio::from);
        let io = |e: std::io::Error| failure("terminalFailed", e.to_string());
        let mut run = tokio::process::Command::new(&shell);
        run.arg("-l")
            .current_dir(work)
            .env_clear()
            .envs(environment)
            .env("TERM", "xterm-256color")
            .env("COLORTERM", "truecolor")
            .stdin(side().map_err(io)?)
            .stdout(side().map_err(io)?)
            .stderr(side().map_err(io)?);
        if let Some(command) = command {
            run.args(["-c", command]);
        }
        // SAFETY: only calls that are allowed between fork and exec.
        unsafe {
            run.pre_exec(|| {
                if libc::setsid() < 0 || libc::ioctl(0, libc::TIOCSCTTY, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = run.spawn().map_err(io)?;
        drop(run);
        drop(pair.slave);
        let terminal = Arc::new(Terminal {
            master: watch(pair.master).map_err(io)?,
            pid: child.id().unwrap_or_default(),
            output: Mutex::default(),
            more: Notify::new(),
        });
        terminals.insert((thread_id.to_owned(), tab.to_owned()), terminal.clone());
        // The task holds it weakly, so that closing the terminal ends its programs.
        let weak = Arc::downgrade(&terminal);
        let fd = terminal.master.get_ref().try_clone().map_err(io)?;
        let reader = watch(fd).map_err(io)?;
        tokio::spawn(async move {
            let mut buffer = vec![0u8; 16 * 1024];
            // Ends with an error once no program has the terminal open.
            while let Ok(mut ready) = reader.readable().await {
                match ready.try_io(|fd| Ok(nix::unistd::read(fd.get_ref(), &mut buffer)?)) {
                    Ok(Ok(n)) if n > 0 => {
                        let Some(terminal) = weak.upgrade() else {
                            break;
                        };
                        let mut output = terminal.output.lock().expect("output");
                        output.bytes.extend(&buffer[..n]);
                        let over = output.bytes.len().saturating_sub(KEPT);
                        output.bytes.drain(..over);
                        output.start += over as u64;
                        drop(output);
                        terminal.more.notify_waiters();
                    }
                    Ok(_) => break,
                    Err(_) => {}
                }
            }
            let status = child.wait().await.ok();
            if let Some(terminal) = weak.upgrade() {
                let mut output = terminal.output.lock().expect("output");
                output.exited = true;
                output.code = status.and_then(|s| s.code());
                drop(output);
                terminal.more.notify_waiters();
            }
        });
        Ok(json!({ "tabId": tab, "start": 0, "end": 0 }))
    }

    /// Output after an offset; waits a while for some.
    pub async fn read(&self, thread_id: &str, tab: &str, after: u64) -> Value {
        let Some(terminal) = self.find(thread_id, tab) else {
            return json!({ "open": false, "tabId": tab, "start": 0, "end": 0, "data": "", "exited": true });
        };
        let more = terminal.more.notified();
        tokio::pin!(more);
        more.as_mut().enable();
        let nothing = {
            let output = terminal.output.lock().expect("output");
            after >= output.start + output.bytes.len() as u64 && !output.exited
        };
        if nothing {
            let _ = tokio::time::timeout(WAIT, more).await;
            // A program writes in small pieces; one answer takes several of them.
            tokio::time::sleep(Duration::from_millis(8)).await;
        }
        let output = terminal.output.lock().expect("output");
        let from = after.max(output.start);
        let skip = usize::try_from(from - output.start).unwrap_or(usize::MAX);
        let data: Vec<u8> = output
            .bytes
            .iter()
            .skip(skip)
            .take(ANSWER)
            .copied()
            .collect();
        // The end of this answer; the rest comes with the next one.
        let end = if data.is_empty() {
            output.start + output.bytes.len() as u64
        } else {
            from + data.len() as u64
        };
        let all = end == output.start + output.bytes.len() as u64;
        json!({
            "open": true, "tabId": tab, "start": output.start, "end": end, "data": B64.encode(&data),
            "exited": output.exited && all, "exitCode": output.code,
        })
    }

    pub async fn write(&self, thread_id: &str, tab: &str, data: &str) -> Result<Value> {
        let Some(terminal) = self.find(thread_id, tab) else {
            return fail("notFound", "This terminal is closed.");
        };
        let mut rest = data.as_bytes();
        while !rest.is_empty() {
            let mut ready = terminal
                .master
                .writable()
                .await
                .map_err(|e| failure("terminalFailed", e.to_string()))?;
            match ready.try_io(|fd| Ok(nix::unistd::write(fd.get_ref(), rest)?)) {
                Ok(Ok(n)) => rest = &rest[n..],
                Ok(Err(e)) => return fail("terminalFailed", e.to_string()),
                Err(_) => {}
            }
        }
        Ok(json!({ "ok": true }))
    }

    pub fn resize(&self, thread_id: &str, tab: &str, rows: u16, cols: u16) -> Value {
        let Some(terminal) = self.find(thread_id, tab) else {
            return json!({ "ok": false });
        };
        let size = size(rows, cols);
        // SAFETY: the descriptor is open and the size is a valid winsize.
        let set = unsafe {
            libc::ioctl(
                terminal.master.get_ref().as_raw_fd(),
                libc::TIOCSWINSZ,
                &raw const size,
            )
        };
        json!({ "ok": set == 0 })
    }

    /// Closes one terminal of a thread, or all of them.
    pub fn close(&self, thread_id: &str, tab: Option<&str>) -> Value {
        let mut terminals = self.0.lock().expect("terminals");
        terminals.retain(|(thread, t), terminal| {
            let keep = thread != thread_id || tab.is_some_and(|tab| tab != t);
            if !keep {
                hang_up(terminal.pid);
            }
            keep
        });
        json!({ "ok": true })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn until(terminals: &Terminals, after: &mut u64, wanted: &str) -> String {
        let mut all = String::new();
        while !all.contains(wanted) {
            let value = terminals.read("t", "main", *after).await;
            *after = value["end"].as_u64().unwrap();
            let data = B64.decode(value["data"].as_str().unwrap()).unwrap();
            all.push_str(&String::from_utf8_lossy(&data));
            if value["exited"] == true {
                break;
            }
        }
        all
    }

    #[tokio::test]
    async fn a_shell_runs_with_the_size_of_the_page() {
        let environment: BTreeMap<OsString, OsString> = [
            ("SHELL".into(), "/bin/sh".into()),
            ("PATH".into(), std::env::var_os("PATH").unwrap()),
        ]
        .into();
        let terminals = Terminals::default();
        let work = std::env::temp_dir();
        terminals
            .open(&environment, &work, "t", "main", 10, 40, None)
            .unwrap();
        let mut after = 0;
        let ask = "echo size $(stty size) done\n";
        terminals.write("t", "main", ask).await.unwrap();
        let out = until(&terminals, &mut after, "size 10 40 done").await;
        assert!(out.contains("size 10 40 done"), "{out}");
        terminals.resize("t", "main", 12, 50);
        terminals.write("t", "main", ask).await.unwrap();
        until(&terminals, &mut after, "size 12 50 done").await;
        terminals.write("t", "main", "exit 3\n").await.unwrap();
        loop {
            let value = terminals.read("t", "main", after).await;
            after = value["end"].as_u64().unwrap();
            if value["exited"] == true {
                assert_eq!(value["exitCode"], 3);
                break;
            }
        }
        terminals.close("t", None);
        assert_eq!(terminals.read("t", "main", 0).await["open"], false);
        assert!(terminals.write("t", "main", "x").await.is_err());
    }
}
