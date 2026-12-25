//! Programs of the user on this PC, such as the app `aagent`: they see and use the PC's threads
//! through a private socket, without a sign-in of their own. No agent gets in: commands in a
//! sandbox do not see the socket, and whatever descends from an agent is refused, so no agent
//! can answer its own questions.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use dar_agent_protocol::{
    APP_SOCKET, AppCall, AppEvent, AppRequest, AppTo, Failure, FromRunner, LiveEvent, Request,
    RunnerInfo,
};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::mpsc;

use crate::host::Host;
use crate::link;
use crate::state::{Result, fail};
use crate::tools;

#[derive(Default)]
pub struct Apps {
    next: AtomicU64,
    open: Mutex<HashMap<u64, mpsc::UnboundedSender<AppEvent>>>,
    info: Mutex<RunnerInfo>,
}

impl Apps {
    fn say(&self, app: u64, event: AppEvent) {
        if let Some(app) = self.open.lock().expect("apps").get(&app) {
            let _ = app.send(event);
        }
    }

    pub fn live(&self, app: u64, event: Box<LiveEvent>) {
        self.say(app, AppEvent::Live { event });
    }

    /// It heard nothing for a while; it connects and loads everything again.
    pub fn end(&self, app: u64) {
        self.open.lock().expect("apps").remove(&app);
    }

    pub fn set_info(&self, info: &RunnerInfo) {
        self.info.lock().expect("info").clone_from(info);
    }

    /// Tells every program how the PC is now.
    pub fn tell_pc(&self, host: &Host) {
        let event = self.pc(host);
        for app in self.open.lock().expect("apps").values() {
            let _ = app.send(event.clone());
        }
    }

    fn pc(&self, host: &Host) -> AppEvent {
        AppEvent::Pc {
            online: host.link.lock().expect("link").is_some(),
            server: host.account.server.clone(),
            info: Box::new(self.info.lock().expect("info").clone()),
        }
    }
}

pub fn socket(host: &Host) -> PathBuf {
    host.paths.state.join(APP_SOCKET)
}

/// Opens the socket. It works until the runner ends.
pub fn listen(host: &Arc<Host>) -> std::io::Result<()> {
    tools::accept(host, &socket(host), |host, pid, stream| {
        if tools::thread_of(&host, pid).is_none() {
            tokio::spawn(serve(host, stream));
        }
    })
}

async fn serve(host: Arc<Host>, stream: UnixStream) {
    let app = host.apps.next.fetch_add(1, Ordering::Relaxed);
    let (from, mut to) = stream.into_split();
    let (send, mut events) = mpsc::unbounded_channel::<AppEvent>();
    let _ = send.send(host.apps.pc(&host));
    host.apps.open.lock().expect("apps").insert(app, send);
    let mut lines = BufReader::new(from).lines();
    let writing = async {
        while let Some(event) = events.recv().await {
            let mut line = serde_json::to_string(&event).expect("event");
            line.push('\n');
            if to.write_all(line.as_bytes()).await.is_err() {
                return;
            }
        }
    };
    let reading = async {
        while let Ok(Some(line)) = lines.next_line().await {
            // Another version; it hears that nothing comes any more.
            let Ok(AppCall { id, to }) = serde_json::from_str(&line) else {
                return;
            };
            let host = host.clone();
            // One at a time to Dar, so that what follows a change sees it.
            let mut answer = Box::pin(async move {
                let (result, error) = match answer(&host, app, to).await {
                    Ok(result) => (result, None),
                    Err(error) => (Value::Null, Some(error)),
                };
                host.apps.say(app, AppEvent::Answer { id, result, error });
            });
            // The first step puts it in line; the rest may take its time.
            if futures_util::poll!(&mut answer).is_pending() {
                tokio::spawn(answer);
            }
        }
    };
    tokio::select! {
        () = writing => {}
        () = reading => {}
    }
    host.apps.end(app);
    host.send(FromRunner::AppLeft { app });
}

async fn answer(host: &Arc<Host>, app: u64, to: AppTo) -> Result<Value> {
    match to {
        AppTo::Dar(AppRequest::NewThread { id, folder }) => {
            // Its real path, if agents may work there.
            let found = link::answer(host, Request::Inspect { path: folder }).await?;
            let folder = found["path"].as_str().unwrap_or_default().to_owned();
            let request = AppRequest::NewThread { id, folder };
            ask(host, app, request).await
        }
        AppTo::Dar(request) => ask(host, app, request).await,
        AppTo::Pc(
            request @ (Request::Folders { .. }
            | Request::Inspect { .. }
            | Request::Refresh {}
            | Request::Limits {}
            | Request::Commands { .. }
            | Request::Files { .. }
            | Request::GitStatus { .. }
            | Request::Changes { .. }
            | Request::GitAction { .. }
            | Request::Restore { .. }),
        ) => link::answer(host, request).await,
        AppTo::Pc(_) => fail("invalidInput", "This is only for pages of Dar."),
    }
}

async fn ask(host: &Host, app: u64, request: AppRequest) -> std::result::Result<Value, Failure> {
    host.ask_dar(|id| FromRunner::App { id, app, request })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::thread::tests::setup;
    use dar_agent_protocol::ThreadState;

    async fn next(lines: &mut tokio::io::Lines<BufReader<UnixStream>>) -> AppEvent {
        let line = lines.next_line().await.unwrap().expect("a line");
        serde_json::from_str(&line).unwrap()
    }

    #[tokio::test]
    async fn a_program_reaches_dar_and_the_pc() {
        let setup = setup();
        let host = setup.host.clone();
        listen(&host).unwrap();
        let (send, mut dar) = mpsc::unbounded_channel();
        *host.link.lock().unwrap() = Some(send);
        let stream = UnixStream::connect(socket(&host)).await.unwrap();
        let mut lines = BufReader::new(stream).lines();
        assert!(matches!(
            next(&mut lines).await,
            AppEvent::Pc { online: true, .. }
        ));

        let line = r#"{"id":5,"to":"dar","request":{"method":"threads","params":{}}}"#;
        let write = |line: &str| format!("{line}\n").into_bytes();
        lines.get_mut().write_all(&write(line)).await.unwrap();
        let Some(FromRunner::App { id, app, .. }) = dar.recv().await else {
            panic!("Dar was not asked");
        };
        host.answered(id, "threads".into(), None);
        let answer = |id: u64, result: &str| AppEvent::Answer {
            id,
            result: result.into(),
            error: None,
        };
        assert_eq!(next(&mut lines).await, answer(5, "threads"));
        let state = LiveEvent::State {
            thread_id: "t".into(),
            revision: 1,
            title: "T".into(),
            modified_at: 1.0,
            state: Box::new(ThreadState::default()),
        };
        host.apps.live(app, Box::new(state));
        assert!(matches!(next(&mut lines).await, AppEvent::Live { .. }));

        // Not everything pages may do.
        let line =
            r#"{"id":6,"to":"pc","request":{"method":"terminalClose","params":{"threadId":"t"}}}"#;
        lines.get_mut().write_all(&write(line)).await.unwrap();
        let AppEvent::Answer { id: 6, error, .. } = next(&mut lines).await else {
            panic!("no answer");
        };
        assert_eq!(error.unwrap().code, "invalidInput");

        // An agent and what it starts are refused.
        let own = std::process::id();
        host.programs.lock().unwrap().insert(own, "t".into());
        let stream = UnixStream::connect(socket(&host)).await.unwrap();
        let mut refused = BufReader::new(stream).lines();
        assert_eq!(refused.next_line().await.unwrap(), None);

        drop(lines);
        assert_eq!(dar.recv().await, Some(FromRunner::AppLeft { app }));
    }
}
