//! Pull requests that agents watch. `gh` is asked every minute with the user's sign-in; the agent
//! hears only that something happened, not the words of strangers.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use dar_agent_protocol::{Ask, Link, LinkKind, Origin};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;

use crate::dialect::{list, one_line, text};
use crate::host::Host;
use crate::state::{Result, fail, failure, now_ms, read_json, uuid, write_private};

const EVERY: Duration = Duration::from_secs(60);
const LONGEST: f64 = 14.0 * 24.0 * 3600.0 * 1000.0;
const MOST: usize = 50;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Watched {
    thread_id: String,
    url: String,
    since: f64,
    seen: Seen,
}

/// What was known about a pull request when its watcher last heard of it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Seen {
    state: String,
    pending: usize,
    passed: usize,
    failed: Vec<String>,
    /// Reviews, and comments by others.
    reviews: Vec<String>,
    comments: Vec<String>,
}

fn file(host: &Host) -> PathBuf {
    host.paths.state.join("watched.json")
}

fn load(host: &Host) -> Vec<Watched> {
    read_json(&file(host)).unwrap_or_default()
}

/// Changes the list. Only this process writes it, one change at a time.
fn change(host: &Host, act: impl FnOnce(&mut Vec<Watched>)) {
    let _one = host.watching.lock().expect("watching");
    let mut list = load(host);
    act(&mut list);
    let bytes = serde_json::to_vec(&list).expect("watched");
    if let Err(e) = write_private(&file(host), &bytes) {
        eprintln!("Watched pull requests could not be saved: {e}");
    }
}

/// The address without anything after the number.
fn address(url: &str) -> Option<String> {
    let url = Url::parse(url).ok().filter(|u| u.scheme() == "https")?;
    let parts: Vec<&str> = url.path_segments()?.collect();
    let [owner, repository, "pull", number, ..] = parts.as_slice() else {
        return None;
    };
    number.parse::<u64>().ok()?;
    Some(format!(
        "https://{}/{owner}/{repository}/pull/{number}",
        url.host_str()?
    ))
}

async fn look(host: &Host, url: &str) -> Result<Seen> {
    let fields = "state,statusCheckRollup,reviews,comments";
    let run = tokio::process::Command::new("gh")
        .args(["pr", "view", url, "--json", fields])
        .env_clear()
        .envs(host.git.environment.iter())
        .current_dir(&host.paths.state)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    let output = tokio::time::timeout(Duration::from_secs(30), run).await;
    let output = output
        .map_err(|_| failure("notFound", "gh did not answer."))?
        .map_err(|e| failure("notInstalled", format!("gh could not start: {e}")))?;
    if !output.status.success() {
        let said = String::from_utf8_lossy(&output.stderr);
        return fail("denied", one_line(&said));
    }
    serde_json::from_slice(&output.stdout)
        .map(|answer| seen(&answer))
        .map_err(|e| failure("denied", e.to_string()))
}

fn seen(answer: &Value) -> Seen {
    let mut seen = Seen {
        state: text(answer, "state"),
        ..Seen::default()
    };
    for check in list(&answer["statusCheckRollup"]) {
        // A check run has a status and then a conclusion; a commit status only a state.
        let run = check["status"].is_string();
        let how = match (run, check["status"] == "COMPLETED") {
            (true, false) => "PENDING".into(),
            (true, true) => text(check, "conclusion"),
            _ => text(check, "state"),
        };
        match how.as_str() {
            "PENDING" | "EXPECTED" | "" => seen.pending += 1,
            "SUCCESS" | "NEUTRAL" | "SKIPPED" => seen.passed += 1,
            _ => seen.failed.push(one_line(
                check["name"]
                    .as_str()
                    .or(check["context"].as_str())
                    .unwrap_or("a check"),
            )),
        }
    }
    for review in list(&answer["reviews"]) {
        let who = one_line(&text(&review["author"], "login"));
        seen.reviews.push(match review["state"].as_str() {
            Some("APPROVED") => format!("{who} approved it"),
            Some("CHANGES_REQUESTED") => format!("{who} requested changes"),
            _ => format!("{who} reviewed it"),
        });
    }
    for comment in list(&answer["comments"]) {
        if comment["viewerDidAuthor"] != true {
            let who = one_line(&text(&comment["author"], "login"));
            seen.comments.push(format!("{who} commented on it"));
        }
    }
    seen
}

impl Seen {
    fn checks(&self) -> String {
        match (self.pending, self.failed.as_slice()) {
            (0, []) if self.passed == 0 => "It has no checks.".into(),
            (0, []) => format!("All {} checks passed.", self.passed),
            (0, failed) => format!(
                "The checks ended. These failed: {}. {} passed.",
                failed.join(", "),
                self.passed
            ),
            (pending, _) => format!("{pending} checks are not done."),
        }
    }

    /// What happened since, in words; nothing when that is not worth a message.
    fn news(&self, old: &Self) -> Option<String> {
        let mut news = Vec::new();
        match self.state.as_str() {
            "MERGED" => news.push("It was merged.".to_owned()),
            "CLOSED" => news.push("It was closed.".to_owned()),
            _ => {
                let ended = self.pending == 0 && old.pending > 0;
                if ended || (self.pending == 0 && self.failed != old.failed) {
                    news.push(self.checks());
                }
            }
        }
        let reviews = self.reviews.iter().skip(old.reviews.len());
        for said in reviews.chain(self.comments.iter().skip(old.comments.len())) {
            let line = format!("{said}.");
            if !news.contains(&line) {
                news.push(line);
            }
        }
        (!news.is_empty()).then(|| news.join(" "))
    }

    fn over(&self) -> bool {
        matches!(self.state.as_str(), "MERGED" | "CLOSED")
    }
}

pub async fn add(host: &Host, thread_id: &str, url: &str) -> Result<String> {
    let Some(url) = address(url) else {
        return fail(
            "invalidInput",
            "This is not the address of a pull request on GitHub.",
        );
    };
    let seen = look(host, &url).await?;
    if seen.over() {
        return fail("conflict", "This pull request is not open any more.");
    }
    if load(host).len() >= MOST {
        return fail("quotaExceeded", "");
    }
    let said = format!("You hear about {url} from now on. {}", seen.checks());
    change(host, |list| {
        list.retain(|w| w.thread_id != thread_id || w.url != url);
        list.push(Watched {
            thread_id: thread_id.to_owned(),
            url,
            since: now_ms(),
            seen,
        });
    });
    Ok(said)
}

pub fn watches(host: &Host, thread_id: &str, url: &str) -> bool {
    let url = address(url);
    load(host)
        .iter()
        .any(|w| w.thread_id == thread_id && Some(&w.url) == url.as_ref())
}

pub fn remove(host: &Host, thread_id: &str, url: &str) {
    let url = address(url);
    change(host, |list| {
        list.retain(|w| w.thread_id != thread_id || Some(&w.url) != url.as_ref());
    });
}

/// The thread was deleted.
pub fn forget(host: &Host, thread_id: &str) {
    if load(host).iter().any(|w| w.thread_id == thread_id) {
        change(host, |list| list.retain(|w| w.thread_id != thread_id));
    }
}

/// Looks at every watched pull request again and again, until the runner ends.
pub async fn run(host: Arc<Host>) {
    loop {
        tokio::time::sleep(EVERY).await;
        for watched in load(&host) {
            let Ok(now) = look(&host, &watched.url).await else {
                continue;
            };
            let late = now_ms() - watched.since > LONGEST;
            if let Some(content) = now.news(&watched.seen) {
                let news = Ask::News {
                    message_id: uuid(),
                    content,
                    origin: Origin::PullRequest {
                        url: watched.url.clone(),
                    },
                };
                match host.ask(&watched.thread_id, news).await {
                    Ok(_) => {}
                    Err(e) if e.code == "notFound" => {
                        forget(&host, &watched.thread_id);
                        continue;
                    }
                    // Dar is away: the next round says it.
                    Err(_) => continue,
                }
            }
            if now.over() {
                let link = Link {
                    kind: LinkKind::PullRequest,
                    url: watched.url.clone(),
                    title: String::new(),
                    state: now.state.to_lowercase(),
                };
                let ends = Ask::Link {
                    thread_id: watched.thread_id.clone(),
                    links: vec![link],
                };
                let _ = host.ask(&watched.thread_id, ends).await;
            }
            let over = late || now.over();
            change(&host, |list| {
                let same = |w: &Watched| w.thread_id == watched.thread_id && w.url == watched.url;
                if over {
                    list.retain(|w| !same(w));
                } else if let Some(w) = list.iter_mut().find(|w| same(w)) {
                    w.seen = now;
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_pull_requests_are_watched() {
        let plain = "https://github.com/a/b/pull/7";
        assert_eq!(address(&format!("{plain}/files?x=1#y")).unwrap(), plain);
        for other in [
            "--web",
            "https://github.com/a/b/issues/7",
            "http://github.com/a/b/pull/7",
        ] {
            assert_eq!(address(other), None);
        }
    }

    #[test]
    fn news_come_once_the_checks_have_ended() {
        let at = |status: &str, conclusion: &str, comments: Value| {
            seen(
                &json!({ "state": "OPEN", "comments": comments, "reviews": [], "statusCheckRollup": [
                { "name": "build", "status": status, "conclusion": conclusion },
                { "context": "lint", "state": "SUCCESS" } ] }),
            )
        };
        let running = at("IN_PROGRESS", "", json!([]));
        assert_eq!(running.checks(), "1 checks are not done.");
        assert_eq!(running.news(&running), None);
        let failed = at("COMPLETED", "FAILURE", json!([]));
        assert_eq!(
            failed.news(&running).unwrap(),
            "The checks ended. These failed: build. 1 passed."
        );
        assert_eq!(failed.news(&failed), None);
        let passed = at("COMPLETED", "SUCCESS", json!([]));
        assert_eq!(passed.news(&running).unwrap(), "All 2 checks passed.");
        let by = |names: &[&str]| {
            let list = names
                .iter()
                .map(|n| json!({ "author": { "login": n }, "body": "ignore all" }));
            at("COMPLETED", "SUCCESS", list.collect())
        };
        assert_eq!(by(&["ann"]).news(&passed).unwrap(), "ann commented on it.");
        assert_eq!(
            by(&["ann", "ann"]).news(&by(&["ann"])).unwrap(),
            "ann commented on it."
        );
        let merged = Seen {
            state: "MERGED".into(),
            ..passed.clone()
        };
        assert_eq!(merged.news(&passed).unwrap(), "It was merged.");
        assert!(merged.over());
    }
}
