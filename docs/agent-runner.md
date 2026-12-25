# Agents on your PCs (`dar-runner`)

Dar's Agent can work in the real folders of your PCs. `dar-runner` runs there as you, starts your own Claude Code,
Codex or Antigravity with your sign-in, tools and settings, and connects to Dar. Dar keeps the conversation; the PC keeps the code.
Threads on the server's isolated copies ([Claude Code](claude-code.md), [Codex](codex.md)) work as before.

## Connect a PC

1. Install the package `dar-runner` and enable its user service (`lib/systemd/user/dar-runner.service`).
2. Run `dar-runner connect https://your.dar` and open the address it prints. Check the code and type your password.
3. In Agent, add a project: a **Repository in Dar** or a **Folder on a PC**.

`dar-runner status` shows the connection, the agents it found and the limits. Sign in to an agent with its own command
(`claude`, `codex login`, `agy login`) in a terminal. `dar-runner disconnect` forgets the server; remove the PC in Agent settings too.
A new version replaces the runner when the service restarts, which ends running turns.

## Repositories in Dar

The PC clones the repository (to `~/dar-repos/<name>`, or where you say) and the clone becomes the project. It is an
ordinary clone: agents and you commit there and push to Dar. A new thread first fetches, so it starts from what Dar has.
A clone that is already in that folder is used again.

Dar makes a password for each repository and PC that opens nothing else. It is in `~/.local/state/dar-runner/repositories`,
and among the app passwords in your account settings. A new clone replaces it, and removing the PC ends it.

## What may happen on a PC

- Everything that reaches a PC needs your password once per browser session (24 hours without use).
- `~/.config/dar-runner/policy.json` sets limits that Dar cannot change. A mistake in the file allows nothing.

  ```json
  { "folders": ["~/code"], "highest": "workspace", "terminal": true, "preview": true }
  ```

- Permission modes: **Supervised** asks before every edit and command, **Auto-accept edits** before commands,
  **Auto in workspace** (the default) works freely in the thread's folder and asks for anything outside it, **Full access**
  never asks. Auto in workspace uses the agents' own sandboxes; for Claude Code the package brings bubblewrap and socat.
  Antigravity's sandbox does not start on NixOS, so there this mode edits freely and asks before each new command.
- The PC opens the connection, so it needs no open port. Dar stores only a digest of its token.

## Agents that start agents, and prompts that start by themselves

Every agent on a PC gets the instructions and the tools of [T3 Code](https://github.com/pingdotgg/t3code)
([license](licenses/t3code.txt)), through a small MCP server, `dar`. The names are T3's without `t3_`:

- **Agents and threads:** start another agent (its result comes back as a message, or the turn waits for it), read,
  search, write to, stop, rename, pin, settle, fork and merge threads, change their waiting messages, move a thread to a
  worktree, list and add projects.
- **You:** ask for passwords in private fields, show a message before the turn ends, show a page it made
  (`html_render`), and pictures and files by their path.
- **Automations:** add, change, start and remove them.
- **Pull requests, issues and checks** on GitHub, through your own `gh`. A thread shows those it is linked to, and is
  told what happens to a pull request it watches (every minute).
- **Preview:** see, click, type, drag, upload, record and run scripts in the page beside the thread.

An agent never gets more access than its own thread has, and reaches only the threads and projects of its PC. Threads
start each other at most three deep, and eight at a time. In plan mode the tools that change something refuse.
Merging, closing, commenting and the like on GitHub need your approval first, except with Full access.

Not there: T3's tools for iOS and Android devices, themes, workflows, MCP settings, uploads from the agent, guides for
reviewers, and work on another PC from here. A preview has one tab per thread.

A page made with `html_render` runs in a frame without your session, storage or network, so it shows data but reaches
nothing.

A password goes into a file under `~/.local/state/dar-runner/secrets` until the turn ends. Dar's server passes it on
without storing it, and the runner replaces it with dots wherever the agent prints it.

**Automations** (Agent → Automations) start a prompt at a time of the day, every so often, once, or when you say so:
in a new thread each time or in one that goes on. If the PC is off then, the prompt starts once when it is back.

## Preview

The panel beside a thread shows a web page that runs on the PC, in a Chromium without a window there. You can click,
scroll and type in it from any device, choose its size, and point at an element for the next message. Dar lists the web
servers that run in the thread's folder. The agent uses the same page with its tools (`preview_open`, `preview_snapshot`,
`preview_act` and others), so you see what it does. Other pages than those of servers in the thread's folder need
your approval first, except with Full access. A page the agent wrote can load anything, as in any browser.

Install Chromium, Chrome, Brave, Edge or Vivaldi, or name one in `DAR_RUNNER_BROWSER`. It has its own profile, never
yours. An agent's sandbox has a network of its own, so a server for the preview has to be started outside it: by you in
the terminal, or by the agent after it asked.

## Programs on the PC

A program that you run on the PC, such as the app `aagent`, uses the threads of that PC through the runner's private
socket `~/.local/state/dar-runner/app/socket`: one line of JSON for each request (`crates/agent-protocol/src/app.rs`).
It needs no sign-in to Dar and sees no other PC's threads. The runner refuses its own agents there, because they could
answer their own approvals, and hides the folder from their sandboxes.

## How it works

- `crates/agent-protocol`: the types that the module, runtime, runner and client share.
- `crates/runner`: one actor per thread (`thread.rs`), one `Dialect` per agent (`claude.rs`, `codex.rs`,
  `acp.rs` for the Agent Client Protocol), Git, files and
  terminals. Agents run while a thread works and some minutes after.
- `crates/runtime/src/agent/pc/`: connections of runners (`WS /api/v1/agent/runner`) and pages (`WS /api/v1/agent/live`).
- `crates/module/src/agent_pc.rs`: tables `agent_runners`, `agent_pc_threads`, `agent_entries`, `agent_schedules`.

A runner sends whole entries and states with a version and repeats them until Dar has stored that version. A message
stays in `sending` until the runner confirms its ID, and a runner acts on an ID once. So a lost connection, a restart of
Dar or a message sent while the PC is off needs no special case. If the runner itself ends, its open turns become
interrupted. Pages get text as it is written; the database gets it every 1.5 seconds.

A thread works in the project's folder or in its own Git worktree under `~/.local/state/dar-runner/worktrees`.
Before and after each turn the folder's state (without ignored files, with submodules) is saved in
`refs/dar/turns/<thread>/<turn>/`, which shows what a turn changed and undoes it. Deleting a thread removes both.

Sending with `replaces` removes an earlier message and everything after it. An agent that knew any of that starts a new
conversation and is told what was said before, as after a change of agent. A side chat is a thread with `sideOf`: it
works in the same place, asks before every change, and its first message carries what was said in the main thread.

An agent starts `dar-runner tools <socket>`, which passes lines to the runner (`tools/`; every tool is
described in `tools/list.json`). What an agent is told is in `instructions.rs`. The runner knows the thread
from the process that calls: it must descend from that thread's agent, so nothing else can speak for a thread. What
needs Dar goes there as an `Ask` (`module/src/agent_pc/ask.rs`). A message that the user did not write carries its
`origin`; a thread that an agent started has `childOf` and is found from that thread instead of the list.

The preview (`cdp.rs`, `preview.rs`) drives Chromium through two pipes, so it opens no port. Each thread has one tab.
Pictures go to the pages that look at it, over the connections that exist, and at most two are on their way: a slow
connection gets fewer, not older ones. Nobody who looks means no pictures, and after 15 minutes without use the browser
ends. `preview.js` reads the page for the agent in a world of its own, which the page cannot see.

With notifications on, each browser also gives Dar its Web Push address (`push.rs`, one private file beside Dar's other
keys). Dar sends an encrypted message there when a thread needs the user or ends, until that browser signs out.

To talk to a real agent of this PC without Dar, see the ignored test `live` in `thread_tests.rs`.

Tests: `cargo test -p dar-runner -p dar-agent-protocol`, `cargo test --lib -p dar-module` and
`cargo xtask verify --only agent-pc`, which connects the real runner with a stand-in for Claude Code, through the API
and in a browser. The pages are in `crates/client/src/agent/pc/`.
