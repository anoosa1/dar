# Folder history

This page covers writable tracked folders. [Native Git](../git.md#isolated-creation-pilot)
uses the same folder ID and grants. Its authoritative directory is
`<root>/repositories/<id>.git`. Cache rebuilds and pruning never touch it.

Ordinary tracked folders remain eligible for [desktop sync](../desktop.md).
Files mutations, including a Git push, record changes in the same transaction.
Switching storage or rolling back invalidates the owner's desktop cursor.
An archived child disappearing from a listing never counts as a deletion.

Git-like history for a Files folder, built on Files' own entries, versions and
blobs (maintainer decision, November 16, 2026). Scion-shaped: the server owns
history and commits are reducers. Git clients clone, fetch and push over HTTPS
(see Git below; maintainer decision, November 16).

## Model

- **Tracked folder (repository):** any folder you can write that is not in the
  Locked folder and not inside another tracked folder. A tracked folder nested
  in another is left out of the outer one's history.
- **Working tree:** the live folder. Files, WebDAV, Notes and other apps keep
  writing it normally; nothing is committed automatically.
- **Changeset:** an atomic, ordered entry on `main` listing the paths that changed
  against its parent (added, modified, deleted, renamed), each pointing at a
  file version. Kinds: commit, snapshot (automatic message), restore and merge.
- **Head tree:** the paths and versions at `main`, kept so status and commits
  never replay history. Older trees are rebuilt by walking back from the head.
- **Branches:** `agent/<thread>` holds one pending changeset proposed by an Agent
  thread (the Agent project must be the tracked folder). Committing again
  replaces it. Merge applies it to the live folder and commits it to `main`;
  discard drops it.

## Hybrid commits

Commits are explicit. The History tab always shows the uncommitted changes with
diffs against `main`; Commit takes a message and optionally a subset of paths,
Snapshot commits everything with an automatic message. Per-file versions remain
the safety net for anything not committed.

## Storage and quota

- History references file **versions**, the existing quota unit, so a commit adds
  no bytes. Permanently deleting a file keeps the versions history references
  (still counted); they leave quota when the history goes.
- Agent branch content is uploaded as staged versions that belong to no file
  (`staged:<branch>`) and count from upload. Merge hands them to the files.
- Stop tracking deletes the history; versions of live files stay in Versions,
  the rest are released. Deleting the tracked folder permanently does the same.
- Blob reclaim already keeps any blob a version references.

## Rules

- Read access to the folder shows its history (as in Git, shared readers see past
  content). Write access commits, restores and merges; only the owner stops
  tracking.
- Commits carry a status token; a change to the folder after the dialog loaded is
  a conflict. Restore needs a clean folder and replaces changed paths in place,
  recreates missing files and moves extra files to deleted files, then commits.
  Merge checks each file still has the revision the agent started from.
- Limits: 2,000 files and depth 32 per tracked folder, 2,000 paths per changeset,
  10,000 changesets, 50 tracked folders per account, 2 KiB messages.
- Since v9, backups preserve history and the file versions kept only by history.
  Snapshots made before Git support lack Git objects and refs. From v14, backups
  also include the [Git tracker](../git.md#issues-and-pull-requests).

## Git

Each tracked folder is a Git repository at `/dav/git/<folderId>.git` (smart HTTP,
protocol v0 and v2; shallow and partial clones). It is also reachable by alias at
`/dav/git/<username>/<path from the root>.git` (each part URL-encoded), which follows
the folder's current path; only its owner can use it. The ID address never changes. Git signs in with the username and
an app password: Files read access clones and fetches, Files write access pushes.

- **Same IDs everywhere:** a Dar commit becomes a Git commit (author name and
  `<username@dar.invalid>`, UTC) the first time Git sees it, and its exact bytes are
  stored, as are pushed commits and annotated tags. Clones, bundles and rebuilt
  caches always give the same IDs.
- **Cache:** `<root>/git/<folderId>.git` is a bare repository rebuilt from the
  database when missing; maintenance removes those of folders that stopped keeping
  history. It is not backed up. Every minute, maintenance packs the caches used since
  (`git gc --auto` at a few hundred loose objects or 8 packs, with a bitmap and commit
  graph), since Dar's own commits and rebuilt caches are loose objects that make every
  clone recompress them.
- **Pushing main:** fast-forward only and never deleted, like a protected branch.
  Its new commits (first-parent line) join the history, keeping their authors,
  times and messages, and change the live folder in the same transaction: renames
  move files, deletions go to deleted files. A push is refused when a file it
  changes has uncommitted changes in Dar (commit them, pull, push again); other
  uncommitted edits stay as they are.
- **Other branches, tags and notes** (`refs/heads`, `refs/tags`, `refs/notes`) are
  kept without changing the folder; force pushes and deletions work. Their content
  belongs to no file and counts against the quota until nothing reaches it.
  `refs/heads/agent/*` belongs to Agent.
- **Browsing before main exists.** Git opens the first non-Agent branch in
  alphabetical order, or the first tag if there are no such branches. Explicit
  refs still take precedence. Only a push or commit to `main` populates the
  tracked folder from Git.
- **Large pushes and restores** use the SpacetimeDB SDK's binary connection
  for metadata that could exceed the 2 MiB HTTP limit. The runtime sends
  each operation once and waits for the same database transaction to finish.
- **Kept from Git:** executable files and symbolic links keep their Git modes in
  history; in Files a link is a regular file holding its target.
- **Refused:** submodules, names Dar cannot keep (a backslash, case-only
  differences), shallow pushes, packs over 4 GiB, commit or tag objects over
  256 KiB, and more than 5,000 commits or 50,000 changed paths in one push
  (push in parts). Pushed objects are checked with `git index-pack --strict`.
- **Uploads:** while applying a push, Dar sends a keep-alive every ten seconds when
  the client negotiates side-band status reports. For each new blob, the
  [runtime](../../crates/runtime/src/blobs.rs) flushes the temporary file, links it
  into the blob store and flushes the directory. Existing content is reused.
  Each push buffers up to 192 blobs and 8 MiB at a time. Larger blobs stream
  directly from Git. Only changed paths are written to the head tree.
  See the [Git baseline](../git-baseline.md) for the cost of importing many files.

## API

For native folders the overview identifies `storage` and the main `commit`.
`GET /api/v1/files/history/<folderId>/tree?path=…` pins that commit. Pass the
returned `commit` to subsequent subtree requests and to `/blob?path=…&commit=…`.
Each read checks the current folder access and main ancestry. The History panel
links to Git. Native folders reject changesets, restore and Stop tracking.
For an `agent/<thread>` branch the existing merge and discard routes check
the repository revision and use the [native Git transaction](../git.md#agent-review).
Ordinary folders still stage Agent changes as Files versions.

[Owner-approved conversion](../git.md#owner-choice) moves the former tree,
versions and changesets into a private, read-only archive. Archived files leave
current listings, search and app scans. DAV rejects traversal into native
storage so clients cannot interpret the switch as an empty tree. Keep local
drafts and move editing to a clone. Conversion never commits a dirty tree.

Under `/api/v1/files/history/<folderId>`: `GET` overview (repository, status,
branches, changesets in pages of 50), `POST` track or untrack, `POST /commits`,
`GET /commits/<id>`, `POST /restore`, `GET /versions/<id>/content`,
`GET /bundle` (Git bundle of every branch and tag) and `POST /branches/merge|discard` with the
branch name and repository revision. Agent: `GET|POST /api/v1/agent/threads/<id>/branch`.

## UI

Folder details replace the empty Versions tab with History: Track history, the
uncommitted changes with Commit and Snapshot, agent branches with Merge and
Discard, and the changeset list. A changeset or the commit form opens in the
right editing pane with per-file diffs (shared with Agent's review). Agent's
review offers Commit to branch for tracked folders. A Git card shows the clone
address and the pushed branches and tags; commits Git has seen show their short ID.
