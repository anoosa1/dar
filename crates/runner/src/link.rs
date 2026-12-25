//! The connection to Dar. The runner opens it, so the PC needs no open port.

use std::sync::Arc;
use std::time::Duration;

use dar_agent_protocol::{
    Failure, FromRunner, PROTOCOL, Provider, Request, RunnerInfo, ToRunner, is_id,
};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{Error, Message};
use url::Url;

use crate::clone;
use crate::files;
use crate::host::Host;
use crate::preview;
use crate::state::{Policy, Result, fail};
use crate::thread::{self, Order};

const CONNECT: Duration = Duration::from_secs(20);
/// Dar pings every 20 seconds.
const SILENCE: Duration = Duration::from_secs(65);
/// Growing text is sent this often.
const PACE: Duration = Duration::from_millis(60);

/// How a connection ended.
pub enum End {
    /// Dar does not know this PC any more.
    Removed,
    /// Dar and the runner have versions that do not fit.
    Protocol,
    Lost(String),
}

pub trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

fn tls() -> std::result::Result<Arc<rustls::ClientConfig>, String> {
    use rustls_platform_verifier::BuilderVerifierExt;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .and_then(rustls::ConfigBuilder::with_platform_verifier)
        .map_err(|e| e.to_string())?
        .with_no_client_auth();
    Ok(Arc::new(config))
}

async fn dial(server: &Url) -> std::result::Result<Box<dyn Stream>, String> {
    let host = server.host_str().ok_or("The address has no host.")?;
    let port = server
        .port_or_known_default()
        .ok_or("The address has no port.")?;
    // An IPv6 address is written in brackets in a URL.
    let plain = host.trim_matches(['[', ']']);
    let stream = TcpStream::connect((plain, port))
        .await
        .map_err(|e| e.to_string())?;
    let _ = stream.set_nodelay(true);
    if server.scheme() != "https" {
        return Ok(Box::new(stream));
    }
    let name =
        rustls::pki_types::ServerName::try_from(plain.to_owned()).map_err(|e| e.to_string())?;
    let stream = tokio_rustls::TlsConnector::from(tls()?)
        .connect(name, stream)
        .await
        .map_err(|e| e.to_string())?;
    Ok(Box::new(stream))
}

fn info(host: &Host, providers: Vec<dar_agent_protocol::ProviderInfo>) -> RunnerInfo {
    // With a mistake in the policy nothing is allowed until it is corrected.
    let policy = host.policy().unwrap_or(Policy {
        folders: Vec::new(),
        highest: Default::default(),
        terminal: false,
        preview: false,
    });
    RunnerInfo {
        protocol: PROTOCOL,
        version: env!("CARGO_PKG_VERSION").into(),
        hostname: hostname(),
        folders: policy.folders,
        highest: policy.highest,
        terminal: policy.terminal,
        preview: policy.preview && preview::browser(&host.git.environment).is_some(),
        repositories: true,
        providers,
    }
}

pub fn hostname() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .map_or_else(|_| "PC".into(), |s| s.trim().to_owned())
}

/// Connects once and works until the connection ends.
pub async fn connect(
    host: &Arc<Host>,
    providers: Vec<dar_agent_protocol::ProviderInfo>,
    connected: impl FnOnce(),
) -> End {
    let lost = |e: String| End::Lost(e);
    let Ok(server) = Url::parse(&host.account.server) else {
        return lost("The saved address is not valid.".into());
    };
    let address = format!("{}/api/v1/agent/runner", host.account.server);
    let address = address.replacen("http", "ws", 1);
    let opening = async {
        let mut request = address.into_client_request().map_err(|e| e.to_string())?;
        let token = format!("Bearer {}", host.account.token);
        let token = token.parse().map_err(|_| "The saved token is not valid.")?;
        request.headers_mut().insert("authorization", token);
        let stream = dial(&server).await?;
        let limits = WebSocketConfig::default()
            .max_message_size(Some(16 << 20))
            .max_frame_size(Some(16 << 20));
        let opened =
            tokio_tungstenite::client_async_with_config(request, stream, Some(limits)).await;
        match opened {
            Ok((socket, _)) => Ok(Some(socket)),
            // 401: the token is unknown.
            Err(Error::Http(response)) if response.status().as_u16() == 401 => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    };
    let mut socket = match tokio::time::timeout(CONNECT, opening).await {
        Ok(Ok(Some(socket))) => socket,
        Ok(Ok(None)) => return End::Removed,
        Ok(Err(e)) => return lost(e),
        Err(_) => return lost("Dar did not answer.".into()),
    };
    let (send, mut outgoing) = mpsc::unbounded_channel();
    let mut active = host.threads.active();
    active.extend(host.outbox.threads());
    let working = host.threads.active();
    let info = info(host, providers);
    host.apps.set_info(&info);
    let hello = FromRunner::Hello {
        info,
        active: active.into_iter().collect(),
    };
    let _ = send.send(hello);
    *host.link.lock().expect("link") = Some(send.clone());
    host.apps.tell_pc(host);
    for thread_id in working {
        host.threads.order(host, &thread_id, Order::Report);
    }
    host.outbox.again();
    connected();
    let mut heard = Instant::now();
    let mut next = Instant::now();
    let end = loop {
        tokio::select! {
            message = outgoing.recv() => {
                let Some(message) = message else { break lost(String::new()) };
                if let Err(e) = socket.send(text(&message)).await {
                    break lost(e.to_string());
                }
            }
            () = host.outbox.wait(next) => {
                let updates = host.outbox.take();
                next = Instant::now() + PACE;
                if updates.is_empty() {
                    continue;
                }
                if let Err(e) = socket.send(text(&FromRunner::Updates { updates })).await {
                    break lost(e.to_string());
                }
                // There may be more than one batch.
                host.outbox.more.notify_one();
            }
            frame = socket.next() => {
                heard = Instant::now();
                match frame {
                    Some(Ok(Message::Text(line))) => match serde_json::from_str(&line) {
                        Ok(message) => receive(host, message, &send),
                        Err(e) => eprintln!("A message from Dar was not understood: {e}"),
                    },
                    Some(Ok(Message::Close(Some(frame)))) => match u16::from(frame.code) {
                        4001 => break End::Protocol,
                        4002 => break End::Removed,
                        _ => break lost("Dar closed the connection.".into()),
                    },
                    Some(Ok(Message::Close(None))) | None => {
                        break lost("Dar closed the connection.".into());
                    }
                    Some(Ok(_)) => {}
                    Some(Err(e)) => break lost(e.to_string()),
                }
            }
            () = tokio::time::sleep_until(heard + SILENCE) => {
                break lost("Dar does not answer.".into());
            }
        }
    };
    host.disconnected();
    host.previews.hide(host);
    end
}

fn text(message: &FromRunner) -> Message {
    Message::text(serde_json::to_string(message).expect("message"))
}

fn receive(host: &Arc<Host>, message: ToRunner, answers: &mpsc::UnboundedSender<FromRunner>) {
    match message {
        ToRunner::Send { message } => {
            if thread::valid(&message) {
                let thread_id = message.thread_id.clone();
                host.threads.order(host, &thread_id, Order::Send(message));
            }
        }
        ToRunner::Reply {
            thread_id,
            entry_id,
            reply,
        } => host
            .threads
            .order(host, &thread_id, Order::Reply(entry_id, reply)),
        ToRunner::Stop { thread_id } => host.threads.order(host, &thread_id, Order::Stop),
        ToRunner::Answer { id, result, error } => host.answered(id, result, error),
        ToRunner::Stored { versions } => host.outbox.stored(&versions),
        ToRunner::Live { app, event } => host.apps.live(app, event),
        ToRunner::LiveEnd { app } => host.apps.end(app),
        ToRunner::Preview { thread_id, act } => host.previews.act(host, &thread_id, act),
        ToRunner::Request { id, request } => {
            let host = host.clone();
            let answers = answers.clone();
            tokio::spawn(async move {
                let (result, error) = match answer(&host, request).await {
                    Ok(result) => (result, None),
                    Err(error) => (Value::Null, Some(error)),
                };
                let _ = answers.send(FromRunner::Response { id, result, error });
            });
        }
    }
}

pub async fn answer(host: &Arc<Host>, request: Request) -> std::result::Result<Value, Failure> {
    let policy = host.policy()?;
    let work = |place: &dar_agent_protocol::Place| -> Result<std::path::PathBuf> {
        if !is_id(&place.thread_id) {
            return fail("invalidInput", "This is not a thread.");
        }
        files::workspace(&host.paths, &policy, place)
    };
    let terminal = || {
        if policy.terminal {
            Ok(())
        } else {
            fail("denied", "The policy on this PC does not allow terminals.")
        }
    };
    match request {
        Request::Folders { path } => files::folders(&host.paths, &policy, &path),
        Request::Inspect { path } => files::inspect(&host.paths, &policy, &host.git, &path).await,
        Request::Clone(repository) => clone::clone(host, &policy, repository).await,
        Request::Refresh {} => {
            let info = info(host, host.providers.detect().await);
            host.send(FromRunner::Info { info: info.clone() });
            host.apps.set_info(&info);
            host.apps.tell_pc(host);
            Ok(json!(info))
        }
        Request::Limits {} => Ok(host.providers.limits().await),
        Request::Commands { place, provider } => {
            let Some(provider) = Provider::from_id(&provider) else {
                return fail("invalidInput", "This agent is not known.");
            };
            host.providers.commands(provider, &work(&place)?).await
        }
        Request::Files { place, query } => {
            Ok(files::search(&host.git, &work(&place)?, &query).await)
        }
        Request::File { place, path } => {
            let captures = host.paths.captures(&place.thread_id);
            files::read(&work(&place)?, &captures, &path)
        }
        Request::GitStatus { place } => Ok(host.git.status(&work(&place)?).await),
        Request::Changes { place, scope } => {
            host.git
                .changes(&work(&place)?, &place.thread_id, &place.workspace, &scope)
                .await
        }
        Request::GitAction { place, action } => host.git.act(&work(&place)?, action).await,
        Request::Restore { place, turn_id } => {
            if !is_id(&turn_id) {
                return fail("invalidInput", "This is not a turn.");
            }
            if host.threads.active().contains(&place.thread_id) {
                return fail("conflict", "Stop the agent first.");
            }
            host.git
                .restore(&work(&place)?, &place.thread_id, &turn_id)
                .await
        }
        Request::Forget { place } => {
            let folder = work(&place)?;
            host.threads.forget(&place.thread_id);
            host.outbox.forget(&place.thread_id);
            crate::watch::forget(host, &place.thread_id);
            host.terminals.close(&place.thread_id, None);
            host.previews.close(&place.thread_id);
            let project = files::allowed(&host.paths, &policy, &place.folder)?;
            if folder != project {
                let branch = place.workspace.branch.as_deref();
                host.git.remove_worktree(&project, &folder, branch).await;
            }
            host.git.forget(&project, &place.thread_id).await;
            let _ = std::fs::remove_dir_all(host.paths.attachments(&place.thread_id));
            let _ = std::fs::remove_dir_all(host.paths.captures(&place.thread_id));
            let known = host.paths.state.join("threads");
            let _ = std::fs::remove_file(known.join(format!("{}.json", place.thread_id)));
            Ok(json!({ "ok": true }))
        }
        Request::TerminalOpen {
            place,
            tab_id,
            rows,
            cols,
            command,
        } => {
            terminal()?;
            host.terminals.open(
                &host.git.environment,
                &work(&place)?,
                &place.thread_id,
                &tab_id,
                rows,
                cols,
                command.as_deref(),
            )
        }
        Request::TerminalRead {
            thread_id,
            tab_id,
            after,
        } => Ok(host.terminals.read(&thread_id, &tab_id, after).await),
        Request::TerminalInput {
            thread_id,
            tab_id,
            data,
        } => {
            terminal()?;
            host.terminals.write(&thread_id, &tab_id, &data).await
        }
        Request::TerminalResize {
            thread_id,
            tab_id,
            rows,
            cols,
        } => Ok(host.terminals.resize(&thread_id, &tab_id, rows, cols)),
        Request::TerminalClose { thread_id, tab_id } => {
            Ok(host.terminals.close(&thread_id, tab_id.as_deref()))
        }
        Request::PreviewOpen { place, url } => {
            work(&place)?;
            let Some(url) = url else {
                let tab = host.previews.tab(&place.thread_id);
                return Ok(json!(tab.map(|tab| tab.state())));
            };
            let url = preview::address(&url)?;
            let tab = host.previews.open(host, &place.thread_id).await?;
            // Why a page did not load is part of the preview's state.
            let _ = tab.go(host, url.as_str()).await;
            Ok(json!(tab.state()))
        }
        Request::PreviewServers { place } => {
            let folder = work(&place)?;
            let found = tokio::task::spawn_blocking(move || preview::servers(&folder)).await;
            Ok(json!({ "items": found.unwrap_or_default() }))
        }
    }
}
