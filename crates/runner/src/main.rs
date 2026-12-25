//! `dar-runner`: lets the user's Dar run coding agents on this PC.

mod acp;
mod app;
mod cdp;
mod claude;
mod clone;
mod codex;
mod dialect;
mod files;
mod git;
mod host;
mod instructions;
mod link;
mod outbox;
mod preview;
mod program;
mod providers;
mod state;
mod terminal;
mod thread;
mod tools;
mod watch;

use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use dar_agent_protocol::{Pairing, PairingRequest, PairingStatus};
use sha2::{Digest, Sha256};
use url::Url;

use host::Host;
use link::End;
use state::{Account, Paths, private_folder, random, read_json, write_private};

const HELP: &str = "\
dar-runner lets your Dar run coding agents on this PC, in your own folders and as you.

  dar-runner connect <address>   connect this PC to a Dar, for example https://dar.example
  dar-runner serve               run (the user service does this)
  dar-runner status              show the connection, the agents and the limits
  dar-runner disconnect          forget the Dar this PC belongs to

Limits for agents are in ~/.config/dar-runner/policy.json, which Dar cannot change:

  { \"folders\": [\"~/code\"], \"highest\": \"workspace\", \"terminal\": true, \"preview\": true }

  folders    where agents may work (default: the home folder)
  highest    supervised, edits, workspace or full (default: full)
  terminal   whether pages may open terminals (default: true)
  preview    whether web pages open in a browser here (default: true)

Previews need Chromium or Chrome. DAR_RUNNER_BROWSER names another one like them.
";

#[tokio::main]
async fn main() -> ExitCode {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let paths = Paths::from_env();
    let result = match args.as_slice() {
        ["connect", server] => connect(&paths, server).await,
        ["serve"] => serve(paths).await,
        ["status"] => status(&paths).await,
        // Started by an agent, not by people.
        ["tools", socket] => tools::pass_on(socket).await,
        ["subagent-start"] => {
            println!("{}", instructions::subagent_start());
            Ok(())
        }
        ["disconnect"] => disconnect(&paths),
        ["help" | "--help" | "-h"] => {
            print!("{HELP}");
            Ok(())
        }
        ["--version" | "-V"] => {
            println!("dar-runner {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        _ => {
            eprint!("{HELP}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("dar-runner: {e}");
            ExitCode::FAILURE
        }
    }
}

fn account(paths: &Paths) -> Result<Account, String> {
    read_json(&paths.account())
        .ok_or_else(|| "This PC is not connected. Run: dar-runner connect <address>".into())
}

/// The origin of an address the user typed.
fn origin(address: &str) -> Result<String, String> {
    let address = if address.contains("://") {
        address.to_owned()
    } else {
        format!("https://{address}")
    };
    let url = Url::parse(&address).map_err(|e| format!("{address}: {e}"))?;
    let host = url.host_str().unwrap_or_default();
    let local = matches!(host, "localhost" | "127.0.0.1" | "[::1]");
    // The token would be readable on the way.
    if url.scheme() != "https" && !(url.scheme() == "http" && local) {
        return Err("The address must start with https://".into());
    }
    Ok(url.origin().ascii_serialization())
}

async fn connect(paths: &Paths, address: &str) -> Result<(), String> {
    let server = origin(address)?;
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|e| e.to_string())?;
    let token = URL_SAFE_NO_PAD.encode(random::<32>());
    let digest: String = Sha256::digest(token.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let old = account(paths).ok().filter(|a| a.server == server);
    let request = PairingRequest {
        hostname: link::hostname(),
        digest: digest.clone(),
        runner_id: old.map(|a| a.runner_id),
    };
    let answer = http
        .post(format!("{server}/api/v1/agent/pairing"))
        .json(&request)
        .send()
        .await
        .map_err(|e| format!("{server} does not answer: {e}"))?;
    if !answer.status().is_success() {
        return Err(format!("{server} refused: {}", answer.status()));
    }
    let pairing: Pairing = answer
        .json()
        .await
        .map_err(|_| format!("{server} is not a Dar that runs agents on PCs."))?;
    let code = format!("{}-{}", &pairing.code[..4], &pairing.code[4..]);
    println!("Open this address in the browser where you use Dar:\n");
    println!("  {server}/agent?connect={}\n", pairing.code);
    println!("and check that it shows the code {code}. Waiting…");
    let until = tokio::time::Instant::now() + Duration::from_secs(pairing.seconds);
    while tokio::time::Instant::now() < until {
        tokio::time::sleep(Duration::from_secs(2)).await;
        let answer = http
            .post(format!("{server}/api/v1/agent/pairing/status"))
            .json(&serde_json::json!({ "digest": digest }))
            .send()
            .await;
        let Ok(answer) = answer else { continue };
        if answer.status().as_u16() == 404 {
            break;
        }
        let Ok(status) = answer.json::<PairingStatus>().await else {
            continue;
        };
        if let Some(runner_id) = status.runner_id {
            let account = Account {
                server,
                token,
                runner_id,
                account: status.account.unwrap_or_default(),
            };
            let bytes = serde_json::to_vec_pretty(&account).expect("account");
            write_private(&paths.account(), &bytes).map_err(|e| e.to_string())?;
            println!("Connected as {}.", account.account);
            println!("Agents run while the user service dar-runner (or dar-runner serve) runs.");
            return Ok(());
        }
    }
    Err("The code has ended. Run this again for a new one.".into())
}

fn disconnect(paths: &Paths) -> Result<(), String> {
    let account = account(paths)?;
    std::fs::remove_file(paths.account()).map_err(|e| e.to_string())?;
    println!("This PC no longer belongs to {}.", account.server);
    println!("Remove it in Dar as well, under Agent, PCs.");
    Ok(())
}

async fn host(paths: Paths, account: Account) -> Result<Host, String> {
    private_folder(&paths.state).map_err(|e| format!("{}: {e}", paths.state.display()))?;
    let environment = Arc::new(state::login_environment().await);
    let providers = providers::Providers::new(environment.clone(), paths.state.clone());
    let git = git::Git { environment };
    Ok(Host::new(paths, account, git, providers))
}

async fn status(paths: &Paths) -> Result<(), String> {
    let account = account(paths);
    match &account {
        Ok(a) => println!("Connected to {} as {}.", a.server, a.account),
        Err(e) => println!("{e}"),
    }
    let policy = paths.policy()?;
    println!("Folders: {}", policy.folders.join(", "));
    println!("Highest mode: {}", policy.highest.label());
    println!("Terminals: {}", if policy.terminal { "yes" } else { "no" });
    let previews = policy.preview;
    let account = account.unwrap_or(Account {
        server: String::new(),
        token: String::new(),
        runner_id: String::new(),
        account: String::new(),
    });
    let host = host(paths.clone(), account).await?;
    let browser = preview::browser(&host.git.environment).filter(|_| previews);
    match browser {
        Some(browser) => println!("Previews: with {}", browser.display()),
        None if previews => println!("Previews: no Chromium was found"),
        None => println!("Previews: no"),
    }
    for provider in host.providers.detect().await {
        let state = if provider.ready {
            format!("{}, {} models", provider.version, provider.models.len())
        } else {
            provider.message
        };
        println!("{}: {state}", provider.name);
    }
    Ok(())
}

async fn serve(paths: Paths) -> Result<(), String> {
    use tokio::signal::unix::{SignalKind, signal};
    // One runner per state folder; the lock ends with the process.
    private_folder(&paths.state).map_err(|e| format!("{}: {e}", paths.state.display()))?;
    let lock = std::fs::File::create(paths.state.join("lock")).map_err(|e| e.to_string())?;
    if lock.try_lock().is_err() {
        return Err("Another dar-runner is running.".into());
    }
    let mut stop = signal(SignalKind::terminate()).map_err(|e| e.to_string())?;
    let mut interrupt = signal(SignalKind::interrupt()).map_err(|e| e.to_string())?;
    let mut token = String::new();
    // Each round is one connection to one Dar: `connect` may change it while this runs.
    loop {
        let account = tokio::select! {
            account = another_account(&paths, &token) => account,
            _ = stop.recv() => break,
            _ = interrupt.recv() => break,
        };
        token.clone_from(&account.token);
        println!("Connecting to {}.", account.server);
        let host = Arc::new(host(paths.clone(), account).await?);
        if let Err(e) = tools::listen(&host) {
            eprintln!("Agents get no tools of Dar: {e}");
        }
        if let Err(e) = app::listen(&host) {
            eprintln!("Programs on this PC cannot use its threads: {e}");
        }
        let watching = tokio::spawn(watch::run(host.clone()));
        let stopped = tokio::select! {
            result = keep_connected(&host) => {
                if let Err(e) = result {
                    eprintln!("dar-runner: {e}");
                }
                false
            }
            _ = left(&paths, &token) => false,
            _ = stop.recv() => true,
            _ = interrupt.recv() => true,
        };
        watching.abort();
        // Agents end with their threads.
        for thread_id in host.threads.active() {
            host.threads.forget(&thread_id);
        }
        host.previews.end().await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        if stopped {
            break;
        }
    }
    drop(lock);
    Ok(())
}

/// Waits until this token is not the PC's any more: disconnected, or connected again.
async fn left(paths: &Paths, token: &str) {
    while account(paths).is_ok_and(|a| a.token == token) {
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

/// Waits until the PC is connected to a Dar with another token than this one.
async fn another_account(paths: &Paths, token: &str) -> Account {
    loop {
        if let Ok(account) = account(paths)
            && account.token != token
        {
            return account;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

async fn keep_connected(host: &Arc<Host>) -> Result<(), String> {
    let mut wait = Duration::from_secs(1);
    let mut said = String::new();
    loop {
        let providers = host.providers.detect().await;
        let mut opened = false;
        let end = link::connect(host, providers, || {
            println!("Connected.");
            opened = true;
        })
        .await;
        if opened {
            wait = Duration::from_secs(1);
            said.clear();
        }
        match end {
            End::Removed => {
                return Err("Dar does not know this PC any more. Connect it again.".into());
            }
            End::Protocol => {
                return Err("Dar and dar-runner have different versions. Update both.".into());
            }
            End::Lost(why) => {
                if why != said {
                    println!("Not connected: {why}");
                    said = why;
                }
            }
        }
        // Many PCs should not come back in the same moment.
        let [spread] = random::<1>();
        tokio::time::sleep(wait + Duration::from_millis(u64::from(spread) * 4)).await;
        wait = (wait * 2).min(Duration::from_secs(60));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_encrypted_or_local_addresses_are_used() {
        assert_eq!(origin("dar.example/agent").unwrap(), "https://dar.example");
        assert_eq!(
            origin("http://localhost:8443/x").unwrap(),
            "http://localhost:8443"
        );
        assert!(origin("http://dar.example").is_err());
        assert!(origin("ftp://dar.example").is_err());
    }
}
