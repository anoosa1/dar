# Git

The Git app (`/git`, selected [mock B](spacetimedb/git-mocks.html)) shows the folders that
keep history as repositories, yours and those shared with you (a folder shared with you, or one
inside it). [Folder History](spacetimedb/folder-history.md) keeps changesets and
versions in Files and serves Git reads from a rebuildable cache. The native pilot
keeps objects and refs in a durable bare repository. Both use the folder's grants
and Dar's tracker. Disabling the app leaves Git over HTTPS available through Files.

## Isolated creation pilot

Only the named test account on a loopback development instance sees **Native Git**
in New repository. The [acceptance suite](../tests/src/suites/git_native.rs) sets
`DAR_TEST_NATIVE_GIT_USER` for its temporary root. Creation starts empty. Push to
`main` to populate Files. The other creation choices and Track history are unchanged.
There is no live rollout or conversion in this pilot.

Files shows a read-only tree at one commit, including symbolic links as text.
Refresh to see a later push. Rename, move, share, trash or restore the enclosing
folder in Files. Use Git for changes inside it. Native projects cannot be untracked
or purged. Each project charges the logical bytes of its distinct reachable Git
objects, including saved PR tips. The owner's usage also includes Files versions.

Git, the web merge and Agent publish through the same checked ref transaction.
Only Agent can write `agent/` branches. Native pull requests compare and merge
their Git commits. Removing or rewriting refs retains saved PR tips under private
`refs/dar/keep/` refs. See [operator recovery](deployment.md#native-git-recovery).

## Agent review

Select the native folder as the Agent project. Each thread starts with a
private working copy pinned to main. Review the completed run in Agent and
choose **Commit to branch** to publish `agent/<thread>`. Dar checks the
reviewed paths and bytes, access, quota and main tip. An unchanged retry
keeps the same commit. Later edits require another run and review.

**Merge** fast-forwards main and removes the branch together. **Discard**
removes only the branch. Refresh after a stale revision. If main has diverged,
compare the branch in Git before merging. A desktop clone sees published refs
on fetch. The private checkout stays on the server.

## Owner choice

Conversion is optional, per folder and coordinated with an
[operator](deployment.md#converting-one-folder). Finish or save local edits
first. The folder keeps its ID, path, grants, clone addresses and discussions.
Files becomes a read-only view of main. Edit through a clone. The owner keeps
the former Files tree, versions and history in a private archive. Its versions
continue to count toward quota alongside reachable Git objects.

Only the signed-in owner can use the following actions. Use the browser session
API at `/api/v1/git/repositories/<folderId>/conversion`. There is no new UI.

1. GET returns `revision`, `sourceGeneration`, `conversion` and archive availability.
   After reviewing the inspection, POST `action: "approve"` with that revision,
   sourceGeneration and `acceptReadOnlyFiles: true`. Keep the returned `generation`.
2. Before the switch begins, POST `action: "withdraw"` and that generation to
   withdraw consent. Have the operator cancel the attempt before approving again.
3. During read-only observation, fetch in an existing clone and check history
   and discussions in Git. If they match, POST `action: "confirm"`, `generation`
   and `cloneFetched`, `historyChecked`, `discussionsChecked` all set to true.
   The operator must also prove that an observation backup restored.
4. GET `/conversion/archive` under the same repository for the retained tree,
   versions and history. Append `?versionId=<id>` to download one version.
   Collaborators and app passwords cannot read the archive or give consent.

## Clone addresses

- **Alias:** `/dav/git/<username>/<path from the root>.git`, each part URL-encoded. It
  follows the folder's current path and works only for its owner; shared repositories show
  the permanent address.
- **Permanent:** `/dav/git/<folderId>.git`, unchanged by renames and moves.

Both sign in with the username and an app password with Files access (read to clone and
fetch, write to push). A PC with `dar-runner` gets its own password for each repository its
[agents](agent-runner.md) work on.

[Dar desktop](desktop.md#projects) uses the permanent address under
`~/Dar/Projects`. It keeps the whole checkout outside file sync. Optional
private snapshots preserve the base, staged and unstaged changes and
selected untracked files. Resume creates a separate checkout. After converting
a folder, preserve any edits in its old pin and clone by the same folder ID.

## API (`/api/v1/git`, browser sessions)

- `GET /repositories?creation` reports native creation availability. For the
  selected account, `POST /repositories` takes `name` and optional `parentId`.
  Native summaries add `storage: "native"` and `commit` (null on an unborn main).
- `GET /repositories`, `GET /repositories/<id>`: the caller's tracked folders with path,
  README description, commit/branch/tag counts, 12 weeks of activity, uncommitted file
  count, history size and both clone addresses.
- `GET /activity`: commit times over the last year, `{git, dar, agent}` commit source totals,
  and the newest commits across repositories.
- `GET /repositories/<id>/tree?ref=&path=`, `/blob?ref=&path=`: a folder at a branch, tag
  or commit with each entry's newest commit and README; a file (inline text with `view`,
  otherwise a download; sandboxed).
- `GET /repositories/<id>/commits?ref=&author=&source=&skip=&limit=`: newest first, with
  parents, refs, line counts and source (`git`, `dar` for Dar commits, `agent` for Agent
  merges). `ref` empty or `all` lists every branch; `source` filters the whole history.
- `GET /repositories/<id>/commits/<sha>`: message, parents and changed files with unified
  hunks against the first parent (large diffs are left out). For Folder History,
  commits on main also identify the history entry (`restore`) for
  `POST /api/v1/files/history/<id>/restore`.
- `GET /repositories/<id>/branches`, `/tags`, `/compare?base=&head=`: divergence from
  main, Agent branches, tags, and the commits and changed files (including inline patches for
  unified/split diff review) one branch has over another, whether it can fast-forward and whether
  Git can merge it without conflicts.
- `POST /repositories/<id>/merge` with `{base, head, baseSha, headSha, mode, message?,
  deleteBranch?}`: `mode` is `fast-forward` or `merge` (a merge commit written by Git without a
  working tree, authored by the caller as a Dar commit). The tips must still be the ones the
  caller saw. Push checks reject conflicts, stale tips and uncommitted Files edits.
  A merge into main updates the writable folder for Folder History. Native Files
  listings keep their pin until refreshed.
- `GET /repositories/<id>/archive?ref=`: a ZIP of a branch, tag or commit.
- `DELETE /repositories/<id>/refs` with `{name, old}`: deletes a branch or tag through the
  same checks as `git push --delete`. A stale `old` is a conflict. Main and Agent
  branches are protected. Unreachable native objects leave quota even if their
  physical bytes remain on disk.

## Issues and pull requests

Added November 17, following mock B's patterns (no new mock): Issues and Pull requests tabs
after Code (open counts), rows with a state icon, labels and #number, one item in the right
sheet, and New/Edit and Labels in the right editing pane.

- **Numbers:** issues and pull requests share one sequence per repository (#1, #2…). Titles,
  Markdown descriptions and comments; `#12` links an item and records "mentioned this" on it.
- **Access:** anyone who can read the folder opens issues, comments, and edits or closes their
  own issues and comments. Write access also labels, opens, closes, reopens and merges pull
  requests and deletes any comment. App passwords cannot reach them.
- **Labels:** per repository, a name, description and one of nine named colours.
- **Pull requests:** a branch into main or another branch, or an Agent branch into main. The
  sheet has Conversation, Commits and Files (with diffs) and the web merge (Agent's merge for
  Agent branches). Whatever moves a base past its head merges the pull request in the same
  transaction: the web merge or a plain `git push`; "Closes/Fixes/Resolves #n" in its
  description then closes those issues. Deleting the branch closes it; pushes to it are recorded.
  Merged and closed ones keep their tips, so their commits stay readable while Git has them.
- **Lifetime:** they go with the folder's history when it stops keeping history.
- [Operator backups](deployment.md) from v14 include issues, pull requests,
  labels and discussions with their numbers, authors, revisions, links and saved tips.
  Older snapshots omit the tracker. A clone or Git bundle alone cannot recover it.

API (browser sessions), under `/repositories/<id>`: `GET /issues?kind=issue|pull&state=open|closed&label=`,
`POST /issues` `{kind,title,body?,labels?,base?,head?}`, `GET|PATCH /issues/<n>`
(`{revision,title?,body?,state?,labels?}`), `GET /issues/<n>/changes` (a pull request's
comparison or Agent changes), `POST /issues/<n>/comments`, `PATCH|DELETE /comments/<id>`,
`GET|POST /labels`, `PATCH|DELETE /labels/<id>`. Repository summaries add `role`, `owner`,
`openIssues` and `openPulls`.

## Not included

CI, forks, reviews and web editing. Resolve conflicts locally and push with Git.
