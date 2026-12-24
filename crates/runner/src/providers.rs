//! Which agents are on this PC, and what they say about themselves.

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dar_agent_protocol::{ModelInfo, Provider, ProviderInfo};
use serde_json::{Value, json};

use crate::acp;
use crate::codex;
use crate::dialect::{one_line, some_text, text};
use crate::program::Program;
use crate::state::{Result, failure, find};

const PROBE: Duration = Duration::from_secs(25);
const COMMANDS_KEPT: Duration = Duration::from_secs(300);
const LIMITS_KEPT: Duration = Duration::from_secs(60);

type Kept<K> = Mutex<HashMap<K, (Instant, Value)>>;

pub struct Providers {
    environment: Arc<BTreeMap<OsString, OsString>>,
    /// A folder without a project, for questions that are not about one.
    home: PathBuf,
    commands: Kept<(Provider, PathBuf)>,
    limits: Kept<Provider>,
    known: Mutex<Vec<ProviderInfo>>,
}

impl Providers {
    pub fn new(environment: Arc<BTreeMap<OsString, OsString>>, home: PathBuf) -> Self {
        Self {
            environment,
            home,
            commands: Mutex::default(),
            limits: Mutex::default(),
            known: Mutex::default(),
        }
    }

    /// The agents as they were found last.
    pub fn known(&self) -> Vec<ProviderInfo> {
        self.known.lock().expect("known").clone()
    }

    pub fn program(&self, provider: Provider) -> Option<PathBuf> {
        find(&self.environment, provider.command())
    }

    pub async fn detect(&self) -> Vec<ProviderInfo> {
        let found = futures_util::future::join_all(Provider::ALL.map(|p| self.describe(p))).await;
        self.known.lock().expect("known").clone_from(&found);
        found
    }

    async fn describe(&self, provider: Provider) -> ProviderInfo {
        let mut info = ProviderInfo {
            id: provider.id().into(),
            name: provider.name().into(),
            ..ProviderInfo::default()
        };
        let Some(program) = self.program(provider) else {
            info.message = format!("{} is not installed on this PC.", provider.name());
            return info;
        };
        info.version = version(&program, &self.environment).await;
        let asked = match provider {
            Provider::Claude => self.claude(&self.home, &[]).await.map(|a| {
                let first = &a[0];
                info.models = claude_models(&first["models"]);
                let account = &first["account"];
                ["email", "apiKeySource", "tokenSource"]
                    .iter()
                    .any(|k| some_text(account, k).is_some_and(|v| v != "none"))
                    || some_text(account, "apiProvider").is_some_and(|p| p != "firstParty")
            }),
            Provider::Codex => {
                let calls = [
                    ("account/read", json!({ "refreshToken": false })),
                    ("model/list", json!({})),
                ];
                self.codex(&self.home, &calls).await.map(|a| {
                    info.models = codex_models(&a[1]["data"]);
                    !a[0]["account"].is_null() || a[0]["requiresOpenaiAuth"] == false
                })
            }
            Provider::Antigravity => self.antigravity(&self.home, false).await.map(|a| {
                info.models = acp::models(&a[0]);
                !a[0]["sessionId"].is_null()
            }),
        };
        match asked {
            Ok(true) => info.ready = true,
            Ok(false) => {
                let command = match provider {
                    Provider::Claude => "claude",
                    Provider::Codex => "codex login",
                    Provider::Antigravity => "agy login",
                };
                info.message = format!("Not signed in. Run {command} in a terminal on this PC.");
            }
            Err(e) => info.message = e.message,
        }
        info
    }

    /// Asks Claude Code without starting a conversation; the first answer describes it.
    async fn claude(&self, work: &Path, requests: &[&str]) -> Result<Vec<Value>> {
        let args = [
            "-p",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
        ];
        let lines: Vec<Value> = std::iter::once(&"initialize")
            .chain(requests)
            .enumerate()
            .map(|(i, subtype)| {
                json!({ "type": "control_request", "request_id": i.to_string(), "request": { "subtype": subtype } })
            })
            .collect();
        self.ask(Provider::Claude, &args, work, &lines, lines.len(), |line| {
            let response = &line["response"];
            let id = response["request_id"].as_str()?.parse().ok()?;
            (line["type"] == "control_response").then(|| (id, response["response"].clone()))
        })
        .await
    }

    async fn codex(&self, work: &Path, calls: &[(&str, Value)]) -> Result<Vec<Value>> {
        let mut lines = vec![
            json!({ "id": 0, "method": "initialize", "params": {
                "clientInfo": { "name": "dar", "title": "Dar", "version": env!("CARGO_PKG_VERSION") },
                "capabilities": { "experimentalApi": true } } }),
            json!({ "method": "initialized", "params": {} }),
        ];
        lines.extend(calls.iter().enumerate().map(
            |(i, (method, params))| json!({ "id": i + 1, "method": method, "params": params }),
        ));
        let mut answers = self
            .ask(
                Provider::Codex,
                &["app-server"],
                work,
                &lines,
                calls.len() + 1,
                |line| {
                    let id = line["id"].as_u64()?;
                    (line["method"].is_null())
                        .then(|| (id as usize, line.get("result").cloned().unwrap_or_default()))
                },
            )
            .await?;
        answers.remove(0);
        Ok(answers)
    }

    /// Opens an empty conversation, whose answer names the models. Its commands come a little
    /// later.
    async fn antigravity(&self, work: &Path, commands: bool) -> Result<Vec<Value>> {
        let count = if commands { 3 } else { 2 };
        let call = |id: u32, method: &str, params: Value| json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        let lines = [
            call(
                0,
                "initialize",
                json!({ "protocolVersion": 1, "clientCapabilities": {} }),
            ),
            call(1, "session/new", json!({ "cwd": work, "mcpServers": [] })),
        ];
        let mut answers = self
            .ask(
                Provider::Antigravity,
                &["acp"],
                work,
                &lines,
                count,
                |line| {
                    let update = &line["params"]["update"];
                    if update["sessionUpdate"] == "available_commands_update" {
                        return Some((2, update["availableCommands"].clone()));
                    }
                    let id = line["id"].as_u64()?;
                    (line["method"].is_null())
                        .then(|| (id as usize, line.get("result").cloned().unwrap_or_default()))
                },
            )
            .await?;
        answers.remove(0);
        Ok(answers)
    }

    /// Writes all lines and collects a number of answers.
    async fn ask(
        &self,
        provider: Provider,
        args: &[&str],
        work: &Path,
        lines: &[Value],
        count: usize,
        answer: impl Fn(&Value) -> Option<(usize, Value)>,
    ) -> Result<Vec<Value>> {
        let name = provider.name();
        let path = self
            .program(provider)
            .ok_or_else(|| failure("notInstalled", format!("{name} is not installed.")))?;
        let args: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
        let mut program = Program::start(&path, &args, work, &self.environment)
            .map_err(|e| failure("notStarted", format!("{name} could not start: {e}")))?;
        for line in lines {
            program.write(line.clone());
        }
        let mut answers: Vec<Option<Value>> = vec![None; count];
        let all = async {
            while answers.iter().any(Option::is_none) {
                let Some(line) = program.lines.recv().await else {
                    return false;
                };
                if let Some((id, value)) = answer(&line)
                    && let Some(slot) = answers.get_mut(id)
                {
                    *slot = Some(value);
                }
            }
            true
        };
        let done = tokio::time::timeout(PROBE, all).await;
        match done {
            Ok(true) => Ok(answers.into_iter().flatten().collect()),
            Ok(false) => {
                let said = program.errors();
                Err(failure(
                    "notStarted",
                    format!("{name} stopped: {}", one_line(&said)),
                ))
            }
            Err(_) => Err(failure("notStarted", format!("{name} did not answer."))),
        }
    }

    /// Slash commands and skills in a folder.
    pub async fn commands(&self, provider: Provider, work: &Path) -> Result<Value> {
        let key = (provider, work.to_owned());
        if let Some((at, value)) = self.commands.lock().expect("commands").get(&key)
            && at.elapsed() < COMMANDS_KEPT
        {
            return Ok(value.clone());
        }
        let items: Vec<Value> = match provider {
            Provider::Claude => {
                let answers = self.claude(work, &[]).await?;
                let commands = answers[0]["commands"].as_array().cloned();
                commands
                    .unwrap_or_default()
                    .iter()
                    .map(|c| {
                        json!({
                            "name": c["name"], "insert": format!("/{}", text(c, "name")),
                            "description": one_line(&text(c, "description")), "hint": text(c, "argumentHint"),
                        })
                    })
                    .collect()
            }
            Provider::Codex => {
                let calls = [("skills/list", json!({ "cwds": [work] }))];
                let answers = self.codex(work, &calls).await?;
                let folders = answers[0]["data"].as_array().cloned().unwrap_or_default();
                folders
                    .iter()
                    .flat_map(|f| f["skills"].as_array().cloned().unwrap_or_default())
                    .filter(|s| s["enabled"] != false)
                    .map(|s| {
                        let description =
                            some_text(&s, "shortDescription").unwrap_or(text(&s, "description"));
                        json!({
                            "name": s["name"], "insert": format!("${}", text(&s, "name")),
                            "description": one_line(&description), "hint": "",
                        })
                    })
                    .collect()
            }
            Provider::Antigravity => {
                let answers = self.antigravity(work, true).await?;
                let commands = answers[1].as_array().into_iter().flatten();
                commands
                    .map(|c| {
                        json!({
                            "name": c["name"], "insert": format!("/{}", text(c, "name")),
                            "description": one_line(&text(c, "description")), "hint": text(&c["input"], "hint"),
                        })
                    })
                    .collect()
            }
        };
        let value = json!({ "items": items });
        self.commands
            .lock()
            .expect("commands")
            .insert(key, (Instant::now(), value.clone()));
        Ok(value)
    }

    /// Windows an agent reported while it worked.
    pub fn note_limits(&self, provider: Provider, windows: Vec<Value>) {
        if !windows.is_empty() {
            let value = json!({ "available": true, "plan": null, "windows": windows });
            let mut limits = self.limits.lock().expect("limits");
            limits.insert(provider, (Instant::now(), value));
        }
    }

    pub async fn limits(&self) -> Value {
        let all = Provider::ALL.map(|p| async move { (p.id(), self.limits_of(p).await) });
        let all = futures_util::future::join_all(all).await;
        all.into_iter()
            .map(|(id, value)| (id.to_owned(), value))
            .collect::<serde_json::Map<_, _>>()
            .into()
    }

    async fn antigravity_limits(&self) -> Result<Value> {
        let program = self.program(Provider::Antigravity).unwrap_or_default();
        let args = ["usage", "--output-format", "json"];
        let said = output(&program, &args, &self.environment).await;
        let said: Value = serde_json::from_str(&said)
            .map_err(|_| failure("notStarted", "Antigravity did not say its limits."))?;
        Ok(antigravity_limits(&said["command"]["data"]))
    }

    async fn limits_of(&self, provider: Provider) -> Value {
        if self.program(provider).is_none() {
            return Value::Null;
        }
        let kept = self.limits.lock().expect("limits").get(&provider).cloned();
        if let Some((at, value)) = kept
            && at.elapsed() < LIMITS_KEPT
        {
            return value;
        }
        let asked = match provider {
            Provider::Claude => self
                .claude(&self.home, &["get_usage"])
                .await
                .map(|a| claude_limits(&a[1])),
            Provider::Codex => {
                let calls = [("account/rateLimits/read", json!({}))];
                self.codex(&self.home, &calls).await.map(|a| {
                    let limits = &a[0]["rateLimits"];
                    json!({ "available": !limits.is_null(), "plan": limits["planType"], "windows": codex::windows(limits) })
                })
            }
            Provider::Antigravity => self.antigravity_limits().await,
        };
        match asked {
            Ok(value) => {
                let mut limits = self.limits.lock().expect("limits");
                limits.insert(provider, (Instant::now(), value.clone()));
                value
            }
            Err(e) => {
                json!({ "available": false, "plan": null, "windows": [], "message": e.message })
            }
        }
    }
}

/// What a short command prints; nothing when it does not end in time.
async fn output(
    program: &Path,
    args: &[&str],
    environment: &BTreeMap<OsString, OsString>,
) -> String {
    let run = tokio::process::Command::new(program)
        .args(args)
        .env_clear()
        .envs(environment)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    match tokio::time::timeout(Duration::from_secs(10), run).await {
        Ok(Ok(output)) => String::from_utf8_lossy(&output.stdout).into_owned(),
        _ => String::new(),
    }
}

async fn version(program: &Path, environment: &BTreeMap<OsString, OsString>) -> String {
    let said = output(program, &["--version"], environment).await;
    let number = said
        .split_whitespace()
        .find(|w| w.starts_with(|c: char| c.is_ascii_digit()));
    number.unwrap_or_default().to_owned()
}

fn claude_models(models: &Value) -> Vec<ModelInfo> {
    models
        .as_array()
        .into_iter()
        .flatten()
        .map(|m| {
            let id = text(m, "value");
            ModelInfo {
                is_default: id == "default",
                id: format!("claude/{id}"),
                name: text(m, "displayName"),
                efforts: strings(&m["supportedEffortLevels"]),
                default_effort: None,
            }
        })
        .collect()
}

fn codex_models(models: &Value) -> Vec<ModelInfo> {
    models
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| m["hidden"] != true)
        .map(|m| {
            let efforts = m["supportedReasoningEfforts"]
                .as_array()
                .into_iter()
                .flatten();
            ModelInfo {
                id: text(m, "model"),
                name: text(m, "displayName"),
                is_default: m["isDefault"] == true,
                efforts: efforts.map(|e| text(e, "reasoningEffort")).collect(),
                default_effort: some_text(m, "defaultReasoningEffort"),
            }
        })
        .collect()
}

fn strings(value: &Value) -> Vec<String> {
    let items = value.as_array().into_iter().flatten();
    items.filter_map(Value::as_str).map(str::to_owned).collect()
}

fn antigravity_limits(usage: &Value) -> Value {
    let groups = usage["groups"].as_array().into_iter().flatten();
    let windows: Vec<Value> = groups
        .flat_map(|group| {
            let buckets = group["buckets"].as_array().into_iter().flatten();
            buckets.map(move |b| (text(group, "name"), b))
        })
        .filter(|(_, b)| b["disabled"] != true)
        .filter_map(|(group, b)| {
            let (label, minutes) = match b["window"].as_str()? {
                "weekly" => ("7 day", 10_080),
                "5h" => ("5 hour", 300),
                other => (other, 0),
            };
            let resets = b["reset_time"].as_str();
            let resets = resets.and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok());
            Some(json!({
                "label": format!("{group} · {label}"),
                "usedPercent": (100.0 - b["remaining_fraction"].as_f64()? * 100.0).clamp(0.0, 100.0),
                "windowMinutes": minutes,
                "resetsAt": resets.map(|at| at.timestamp_millis()),
            }))
        })
        .collect();
    json!({ "available": !windows.is_empty(), "plan": null, "windows": windows })
}

fn claude_limits(usage: &Value) -> Value {
    let rows = usage["rate_limits"]["limits"].as_array();
    let windows: Vec<Value> = rows
        .into_iter()
        .flatten()
        .filter_map(|row| {
            let session = row["group"] == "session";
            let model = some_text(&row["scope"]["model"], "display_name");
            let resets = row["resets_at"]
                .as_str()
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                .map(|at| at.timestamp_millis());
            Some(json!({
                "label": format!(
                    "Claude · {}{}",
                    if session { "5 hour" } else { "7 day" },
                    model.map(|m| format!(" · {m}")).unwrap_or_default()
                ),
                "usedPercent": row["percent"].as_f64()?.clamp(0.0, 100.0),
                "windowMinutes": if session { 300 } else { 10_080 },
                "resetsAt": resets,
            }))
        })
        .collect();
    json!({
        "available": usage["rate_limits_available"] != false,
        "plan": usage["subscription_type"], "windows": windows,
    })
}
