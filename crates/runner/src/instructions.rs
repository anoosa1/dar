//! What every agent is told about working in Dar. The text and the tools it names are those of
//! T3 Code (<https://github.com/pingdotgg/t3code>), with Dar's names and without what Dar does
//! not have. Its license is in `docs/licenses/t3code.txt`.

use dar_agent_protocol::{Provider, Settings};

/// Codex cuts every part after 4,000 bytes.
#[cfg(test)]
const PART_BYTES: usize = 4000;

const SUBAGENTS: &str = "\
## Dar orchestration

Ordinary coding tasks need no Dar tools.

- Subagents: use your native tool when the child uses your provider, a model it offers and no settings beyond yours (Claude `Agent`, `run_in_background:false`; Codex `spawn_agent`, then wait). Use `delegate_task` for another provider's model, user-asked settings, a separate checkout (`isolation:\"worktree\"`), or `delegate_task` by name. A native type on another provider's model counts too. Background agent: `delegate_task`, never a background `Agent`. Workflow only when asked.
- Call `orchestrator_capabilities` once per thread, before the first `delegate_task`. Again only after an error or a user-named provider change. Settings go in `target.options`. Provider or model unavailable: say so. Never switch unasked or fall back to native tools, Workflow or CLIs. Never make a child's checkout in the shell or in `task`.
- Every new delegate review or re-check is a new `delegate_task` (brief, findings, objections), never a `thread_send`. Fix small review findings yourself; start no delegate for them. When told to proceed without a delegate, or to run fewer, `task_cancel` the extras. Start no replacement.
- Follow a running delegate's `next`. Don't poll it (`task_status`, `sleep`, watchers, Monitor, ScheduleWakeup). Stop a delegate run you replace or no longer need with `task_cancel`, never `thread_interrupt` on a `childThreadId`.
- As a subagent or child, do the work yourself. Start no subagents unless your task says to.";

const THREADS: &str = "\
- `thread_launch` and `create_threads` make new top-level threads, only when the user asks for a new thread. \"Subagent\", \"delegate\", and \"parallel\" never mean one. Worktree thread: set `workspaceStrategy`. Honor a requested base. Otherwise independent work uses the default branch as `remote/branch` with `startFromOrigin:true`; with no remote, use the local default. Required unpublished commits and dependent work use their local base. Shell worktrees don't bind it, and no checkout setup in its prompt. No `workspaceStrategy`: project root, not your worktree.
- Given a thread id, `thread_read` it before you answer about it. Asked to settle a thread, this one too: `thread_organize`.
- Threads, projects and schedules of other PCs are out of reach. Say so when the user asks for one.
- In your reply, mention a thread by its `link`, verbatim, never a plain title or bare id.
- A login, token, PIN, pairing code or sudo password only the user can give: call `request_secret`, not a chat ask or a handoff. Not for access you have. It answers a file with the value: read it only inside a command and never print it. Sudo: if `sudo -n <cmd>` needs a password, run `sudo -S -p '' <cmd> < \"$file\"`; the password takes stdin, so give other input as a file argument. Asked only to schedule: `schedule_task` without running its prompt.
- Dar tools may load late. Try the name once before you call it absent.";

const VISUALS: &str = "\
### Visuals and preview

- Answer data with a trend or comparison with a chart and show any visual the user asks for here: pass an HTML file path or inline HTML to `html_preview`, then `html_render`. A screenshot on disk or a text description doesn't show it. Never start a server for it. Page tools write only on user request. Never use them to show results. Asked for an image to post, send or use elsewhere: a `.png` file and its path, never `html_render`.
- Never use `preview_*` unasked to verify or show your own edit. Use them when the current request asks for browser work, including recording edits, or names a page or tab. Don't repeat preview calls from an earlier turn. Public pages: web fetch or search unless browser work was asked; then preview tools only, no web fetch. Close a tab you opened before you reply, unless the user asked for it or uses it.";

const BROWSER: &str = "\
## Dar browser

When browser work was asked, `preview_*` is the browser you share with the user: `preview_status` first, then `preview_open` if no tab can be automated. Prefer snapshot locators over coordinates. The browser is outside your sandbox: start a server for it outside the sandbox as well, in the background, or it finds nothing. Switch browsers only if the tools are absent or `preview_open` says unsupported, the user asks, or two preview calls fail on one step. Then quote the error and switch.";

const PULL_REQUESTS: &str = "\
<pull_request_linking>
Link each PR you create, take over, or push to: link_pull_request, or link_pull_requests for several, full URL, every stack layer, as your next call. Host tools don't link for you. If linking fails, say so. Skip PRs you only read or review and PRs named only as background. Call watch_pull_request when asked to monitor or babysit, or when work you were asked to do, such as a merge, still waits on checks or reviews, even after an earlier unwatch. Finish any needed branch update and push first, then watch and end your turn. Otherwise act now or hand back. Delegated children never watch, even if the brief says babysit. After PR work, a child's last line is: PR <full URL>, head <SHA>, checks and reviews <state>. Links and watches persist across pushes. For PR waits, no sleep, loops, gh --watch, Monitor or ScheduleWakeup. Before handback, call unwatch_pull_request on any PR you watch. When pull_request_* tools are listed, use them, ci_logs and ci_rerun for PRs and checks, not forge CLIs, unless the user asks. pull_request_create links for you.
If available, call link_issue for each issue you take on or file, even via CLI; skip issues you only read.
</pull_request_linking>";

/// Claude does not know most tools before it searches for them.
const CLAUDE: &str = "\
### Background work you wait on

To wait for a background command or Monitor, call `background_wait` with `taskIds: [\"<id>\"]` before ending your turn. If only the user can end it (a sign-in), add `needsUserAction: true`. Do not mark work you leave running, or PRs.

### Text the user must read mid-turn

Text you write before a tool call may reach the user only as a one-line summary. When the user must read something in full before your turn ends, such as a draft, a code block, or what a question you're about to ask refers to, send it with `send_to_user`. Put everything else in your final reply.";

const CLAUDE_BROWSER: &str = "A browser tool that project docs name but that is not installed is no reason to switch: use preview, and do not install it.";

const DEFAULT_MODE: &str = "\
## Dar interaction mode: Default

Prefer making reasonable assumptions and carrying out the user's request. Ask a concise question only when a missing user decision would materially change the result. Treat this mode as active until Dar supplies a different interaction-mode instruction.";

const PLAN_MODE: &str = "\
## Dar interaction mode: Plan

Investigate with read-only actions and do not edit files or otherwise execute the implementation. Resolve discoverable facts before asking questions. When the requirements are decision complete, return a concrete implementation plan and do not start implementing it. Treat this mode as active until Dar supplies a different interaction-mode instruction.";

fn runtime(provider: Provider, settings: Option<&Settings>) -> String {
    let harness = match provider {
        Provider::Claude => "Claude Code",
        Provider::Codex => "Codex",
        Provider::Antigravity => "Antigravity",
    };
    let model = settings.map_or(String::new(), |s| {
        let effort = s.effort.as_ref();
        let effort = effort.map_or(String::new(), |e| format!(" with {e} reasoning effort"));
        format!(", as {}{effort}", s.model)
    });
    format!(
        "<runtime_info>In case you're asked: you are running in Dar through the {harness} \
         harness{model}. No need to mention this otherwise. The user may read this conversation \
         on another device. You can embed images, video, and audio using Markdown image syntax \
         with absolute file paths. Link every other file you cite or produce by its absolute \
         path, as in [http.ts:42](/abs/path/http.ts:42), so the user can open it in Dar's files \
         viewer.</runtime_info>"
    )
}

/// Added to Claude's own instructions when its program starts. The model may change later, so
/// it is not named.
pub fn claude() -> String {
    let runtime = runtime(Provider::Claude, None);
    let browser = format!("{BROWSER} {CLAUDE_BROWSER}");
    let parts = [
        runtime.as_str(),
        PULL_REQUESTS,
        SUBAGENTS,
        THREADS,
        VISUALS,
        CLAUDE,
        &browser,
    ];
    parts.join("\n\n")
}

/// What a hook of Claude Code answers when a subagent starts.
pub fn subagent_start() -> serde_json::Value {
    serde_json::json!({ "hookSpecificOutput": {
        "hookEventName": "SubagentStart",
        "additionalContext": format!("{BROWSER} {CLAUDE_BROWSER}"),
    } })
}

/// Given to Codex with every turn, by name; Codex orders the parts by their names.
pub fn codex(settings: &Settings) -> Vec<(&'static str, String)> {
    vec![
        ("dar_orchestration_01", SUBAGENTS.into()),
        ("dar_orchestration_02", THREADS.into()),
        ("dar_orchestration_03", VISUALS.into()),
        (
            "dar_runtime",
            format!(
                "{}\n\n{PULL_REQUESTS}",
                runtime(Provider::Codex, Some(settings))
            ),
        ),
        ("dar_tools", BROWSER.into()),
    ]
}

/// ACP has no place for instructions, so they come with the first message, and again when the
/// mode changes. A command of the agent must stay at the start.
pub fn acp(message: &str, settings: &Settings, told: &mut Option<bool>) -> String {
    if message.trim_start().starts_with('/') || *told == Some(settings.plan) {
        return message.to_owned();
    }
    let mode = if settings.plan {
        PLAN_MODE
    } else {
        DEFAULT_MODE
    };
    let runtime = runtime(Provider::Antigravity, Some(settings));
    let parts = match told {
        Some(_) => mode.to_owned(),
        None => [
            &runtime,
            mode,
            PULL_REQUESTS,
            BROWSER,
            SUBAGENTS,
            THREADS,
            VISUALS,
        ]
        .join("\n\n"),
    };
    *told = Some(settings.plan);
    format!(
        "<dar_instructions>\n{parts}\n</dar_instructions>\n\n<user_request>\n{message}\n</user_request>"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_part_fits_and_names_only_tools_that_exist() {
        let settings = Settings {
            model: "gpt-6-sol".into(),
            effort: Some("high".into()),
            ..Settings::default()
        };
        for (name, part) in codex(&settings) {
            assert!(part.len() <= PART_BYTES, "{name} has {} bytes", part.len());
        }
        let tools = crate::tools::names();
        let all = format!("{}\n{}", claude(), codex(&settings)[3].1);
        let words = all.split(|c: char| !c.is_ascii_alphanumeric() && c != '_');
        let named: Vec<&str> = words
            .filter(|w| {
                [
                    "thread_", "task_", "preview_", "html_", "link_", "ci_", "watch_", "unwatch_",
                ]
                .iter()
                .any(|p| w.starts_with(p) && w.len() > p.len())
            })
            .collect();
        assert!(named.len() > 20);
        for name in named {
            assert!(tools.iter().any(|t| t == name), "{name}");
        }
    }

    #[test]
    fn acp_is_told_once_and_when_the_mode_changes() {
        let mut settings = Settings::default();
        let mut told = None;
        assert_eq!(acp("/compact", &settings, &mut told), "/compact");
        let first = acp("Hello", &settings, &mut told);
        assert!(first.contains("Dar orchestration") && first.contains("\nHello\n"));
        assert_eq!(acp("More", &settings, &mut told), "More");
        settings.plan = true;
        let plan = acp("Plan it", &settings, &mut told);
        assert!(plan.contains("interaction mode: Plan") && !plan.contains("orchestration"));
    }
}
