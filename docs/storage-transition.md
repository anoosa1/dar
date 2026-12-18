# Dar storage and desktop transition

Keep [Dar Git](git.md), its UI, tracker, HTTP routes and existing clones. Change where
it reads and writes repository data. Moving Dar between a PC and a server should
require reconnecting once and leave the user's local paths intact.

**Delivery order**

1. Restore the tracker and measure the Folder History Git bridge.
2. Pilot native Git with new projects on disposable instances (G1–G3).
3. Verify owner-approved conversion and rollback one repository at a time.
4. Deliver desktop browsing, two-way sync, Notes and independent app packages
   without requiring any conversion (D1–D3).
5. Check server apps and the packaged release on isolated systems.

## What owns each kind of data

| User sees | Authoritative data | Desktop access |
| --- | --- | --- |
| Notes, books, photos and ordinary files | Files entries, versions and immutable blobs | On demand through FUSE or real synced directories |
| A folder with [Folder History](spacetimedb/folder-history.md) | The current writable Files tree and explicit changesets | File sync, with the existing Git bridge available |
| A native Git project | A durable bare repository for objects and refs, SpacetimeDB for access and collaboration | A real clone outside file sync |
| An Agent job, download or installed app draft | Private staging until publication | Only published changes or completed files appear in the destination |

Use the existing folder ID for routing and permissions. An additive record keyed by
that ID selects native Git storage. Absence preserves today's behaviour. Desktop
availability is a per-device preference, independent of the server's storage choice.
Use [private staging](#5-server-apps-and-release-checks) for mutable work.
The app publishes the finished result to Files or Git. Staging directories
stay outside desktop sync and operator backups.

## 1. Establish the baseline and fix recovery first

1. **Protect the existing tracker (implemented in v14).** The [backup](../crates/module/src/backup.rs)
   now includes `git_issues` (including PRs), `git_comments` and `git_labels` alongside
   [history](../crates/module/src/history.rs). [Restore](../crates/module/src/tracker.rs)
   validates and preserves IDs, numbering, authors, revisions, links and PR tips.
   Restoring v1–v13 warns that omitted tracker data cannot be recovered. Take a
   fresh backup from the source before conversion.
2. **Prove the restore (verified in v14).** The [operator recovery case](../tests/src/suites/git_tracker.rs)
   restores a shared repository into an empty root and fresh database. A reader’s
   clone matches the original refs and files. The owner and reader see the same
   authors, permissions, labels, comments, links and revisions as before. The Git API
   compares both PRs at their original tips, including the one whose branch was deleted.
   Merging PR #3 closes issue #1 once, even on retry. The next issue is #4.
   All five isolated suites passed
   (`git-tracker`, `backup`, `git`, `git-app` and `git-interop`).
3. **Measure the current cost (complete).** The [baseline](git-baseline.md) covers
   20 rounds of eight operations over loopback HTTP with identical histories.
   Median one-file pushes took 102 ms at 100 files and 186 ms at 1,500 in Dar,
   versus 38 ms and 40 ms in bare Git. Dar updated every tree row each time.
   Bare Git also passed at 2,100 files. Repeat that workload on Dar's native
   storage in G3. The [results](git-baseline.csv) include p95, Git processes,
   pack time, row visits and writes, write bytes and flushes.

Keep existing module names and arguments. Get maintainer approval for proposed
schema additions, public API extensions and dependencies before implementing them.

## 2. Move Git storage behind the existing app

**G1–G3 implemented and verified in isolation.** The maintainer approved private
repository and pending-write records, service-only operations, v15 backups, a
root marker and additive storage and commit fields. No dependency or existing
signature changed for this section. No real repository was converted.

The [staged read test](../tests/src/suites/git_tracker.rs) selects
an independent mirror in a throwaway instance by changing only the storage kind in
the authorized service response. Refs, reachable object IDs, both clone URLs,
fetch, bundle heads, archives, trees, blobs, diffs and PR comparisons matched
Folder History. Disabling the Git app left cloning available. Missing storage,
unexpected refs and borrowed object stores returned 503 without repair.

The [listing check](git-baseline.md#g1-follow-up)
covers repeat reads at 100 and 1,500 files. A cold Folder History list still
computes dirty status and retained size. A nested edit and a move refresh status
at the same tip.

The [publication path](../crates/runtime/src/git/native.rs) shares a per-folder
gate between Git HTTP, web merges, ref deletion and Agent. Its
[database operations](../crates/module/src/native_git.rs) reserve quota and
record old and new maps, check access again before publication, and finish
usage, activity and tracker changes together. Recovery compares the complete
maps. Six process exits exercise reservation, object installation, authorization,
ref commit, directory sync and database completion. A mixed two-tag update
stays blocked until the original expected tips are restored.

The [creation pilot](git.md#isolated-creation-pilot) is restricted to a named
account on an isolated loopback development instance. The
[operator procedure](deployment.md#native-git-recovery) covers bundle verification,
interrupted backups and the v2 marker. Folder History remains the default.

All 82 runtime tests and 32 cases across 21 selected acceptance suites passed.
The [native suite](../tests/src/suites/git_native.rs) covers desktop and mobile
browser navigation, read-only pinned content, Files and DAV write denials,
quota refusal and reuse of historical objects, atomic rejection, an isolated
Agent edit and a web merge. Restart after a push that merged a PR recorded one
closure of the linked issue. Cache removal, trash and restore preserved access.
The v15 cold restore recovered a signed commit, executable and link modes, tags,
notes, a deleted branch's PR comparison, an empty repository, grants and usage.
Missing or corrupt bundles and an invalid grant failed restore. The backup and
tracker suites also exercised v13 and v14 input.

The [20-round pilot](git-baseline.md#g3-native-pilot) passed the one-file push
gate at both baseline sizes. Medians fell from 101.91 to 94.30 ms at 100 files
and from 185.79 to 104.30 ms at 1,500. The 2,100-file project completed at
103.66 ms per push. Native operations made no full Files scans, version writes
or history-tree writes. Repeat listings checked refs without walking history.
Web merges and no-op fetches were slower at both baseline sizes. The pilot
remains disabled outside throwaway development instances.

### G1. Separate routing and prove read parity

- In [the runtime](../crates/runtime/src/git.rs), resolve the caller, folder ID, role,
  storage kind and generation once per operation. Keep `<root>/git/<id>.git` disposable.
  Put authoritative repositories in `<root>/repositories/<id>.git`. Keep them outside
  cache rebuild, orphan cleanup and immediate pruning. A missing native repo stops
  access and reports a recovery error. Never initialize an empty replacement.
- Exercise the native read path on a staged copy. Compare refs, object IDs, clone,
  fetch, bundles, archive, tree, blob, diff and PR comparisons against the current path.
  Keep both clone URLs and the existing distinction between browser and Files app
  password access. Disabling the Git UI must still leave Git over HTTPS working.
- In [repository listing](../crates/module/src/git.rs) and [Git API](../crates/runtime/src/git_api.rs),
  fetch one repo directly by ID. Avoid scanning every working tree and historical
  version for a listing. Cache Git summaries by ref generation and activity window.
  Invalidate folder status on Files changes even when the Git tip stays the same.

### G2. Give every native write one recoverable path

Route pushes, web merges, branch and tag changes, and Agent publication through the
same per-repository operation. Keep quarantine, object validation, protected main,
reserved Agent refs, atomic pushes, stale-tip checks and quota enforcement.

1. Under the repository lock, validate access, generation and expected tips. Record a
   durable pending operation with its ID, actor, old/new refs and quota reservation.
   Reject or defer conflicting writes, including moves and tracker changes. Recheck
   authorization at publication and serialize it with revocation.
2. Make validated objects durable, then apply the accepted ref changes with expected
   old IDs using a [Git ref transaction](https://git-scm.com/docs/git-update-ref).
   Keep readers behind the same gate until the database catches up.
3. In one module transaction, apply the ref index, usage, activity and
   [tracker effects](../crates/module/src/tracker.rs) once, then mark complete. Only
   then acknowledge success. Git remains authoritative for refs. Derive ancestry
   from Git so PR detection works without importing every commit into Folder History.
4. On restart, reconcile pending operations before serving the repo. If all tips
   are old, cancel the reservation. If all are new, finish the transaction once.
   Freeze the repo for repair on mixed or unexpected tips. Inject crashes at each
   boundary.

The quota unit is the logical size of distinct reachable Git objects per native
repo. Charge newly reachable objects on ordinary pushes and reconcile reachability on
ref removal or rewrite. Keep existing Files charges for retained versions. Include
both in usage, reconciliation, migration previews and restore. A one-file native push
must create **zero Files versions and zero Folder History tree writes**.

### G3. Protect native repositories and pilot new projects

- Extend [operator backup and restore](../crates/runtime/src/operator.rs) with a new
  format. Drain pending writes. Block native ref changes, conversion, deletion and
  pruning across processes while capturing the database snapshot and a
  [self-contained Git bundle](https://git-scm.com/docs/git-bundle) per repo. Include
  all retained refs and record symbolic HEAD, generation and checksums. Record
  empty repos explicitly. Preserve any PR tips Dar promises to retain. Release the
  barrier after the bundles are durable. Provide recovery for interrupted backups.
- Restore into an empty root. Verify checksums, exact refs, [Git integrity](https://git-scm.com/docs/git-fsck),
  tracker links, grants and usage before serving. Test missing bundles, cache cleanup,
  restart, trash/restore and an older backup. Prevent older runtimes from opening a
  root containing authoritative repositories.
- Enable native creation for one test account first. Files opens a read-only view of
  `main` pinned to a commit per listing. Reuse Git tree/blob reads. Keep folder
  rename, move, grants and trash on the repository folder. Deny ordinary child writes
  through Files, DAV, sync and internal writers. Render Git links as data. Route history
  actions to Git and prevent “Stop tracking” from destroying native repositories.
- Before expanding, verify both storage kinds in the same Git app, including PRs,
  issues, Agent branches, signed commits, tags, notes, executable modes and the
  above-limit project. Require faster one-file pushes at both baseline sizes,
  zero full Files scans in native operations and no full history walk on a warm
  listing. Keep Track history available after native creation ships.

## 3. Convert existing repositories only by owner choice

**Implemented and verified on disposable instances.** The maintainer approved private
conversion and archive records, service operations, v16 backups, the operator
command and [owner actions](git.md#owner-choice). The [operator workflow](deployment.md#converting-one-folder)
uses the [module checks](../crates/module/src/conversion.rs) and [independent
Git export](../crates/runtime/src/git/native/conversion.rs). Existing signatures
and clone addresses stay intact. No new dependencies or live rollout.

The [conversion case](../tests/src/suites/git_native.rs) checks repeated unpinned
inspection, child grants and public links, a one-byte quota shortfall, withdrawal,
backup damage and stale verification after a tracker edit. It exits after the
durable rename, checks the write block and the browser recovery draft, resumes
and rolls back. A second switch preserves a signed commit and tag, executable
and link modes, both clone addresses, PR comparison and a reader's discussion.
An untrusted signer fails verification. The v16 cold restore recovers the private
archive and matches projected usage. After a push and an issue, rollback freezes
writes and a separate restore still has both changes. The native project case
also restores v15 input.

All 20 module and 84 runtime tests passed, along with 33 cases across 21
selected acceptance suites. The write guard rejects an in-flight upload
and ancestor changes while allowing an unrelated sibling. No real repository
was converted. See section 5 for the full release checks.

The operator resumes by folder ID. The module keeps the attempt, stage, source
generation and verification results. Inspection leaves live data intact.

| Stage | Required result |
| --- | --- |
| Inspect | Report refs, dirty paths, pending Agent work, nested repositories, app folder dependencies, shares, projected quota and temporary disk space. Block conversion on unresolved edits or dependencies that cannot be preserved. Never auto-commit. |
| Prepare | Verify a fresh backup. Use the existing Git exporter to assign and pin any pending commit IDs once. Capture the source refs and revision. Build an independent bare repo in staging. Keep the existing folder authoritative. |
| Verify | Compare every ref, reachable object, main tree and mode. Check signatures and PR tips, run `git fsck --full`, then clone and fetch from a test client. Discard stale verification if the source changes. |
| Switch | Block all writers at the module boundary, including Files reducers, DAV, uploads in flight, Git and Agent. Recheck access, revisions, dirty state and refs. Publish the durable repo, then switch its storage record in one database transaction. Keep the original folder ID, path, grants, URLs and tracker rows. |
| Observe | Open read-only first. Confirm existing clones fetch, the app shows the same history and discussions, and a fresh native backup restores. Then enable writes for that repo. |

**Conversion changes editing behaviour.** Preserve the former Files tree, versions
and history as a read-only archive accessible by the owner. Exclude archived children
from current listings, search, DAV, app scans and sync. Invalidate existing client
views and preserve local edits. A client must never interpret conversion as a mass
deletion. Keep folders with live child links or special access on Folder History
until equivalent access can be preserved. Archive removal is a separate explicit
retention decision.

**Rollback.** Before the first native write, pause access and switch back only
after confirming the original tips and archive are intact. After a native write,
freeze writes, preserve the latest refs and tracker state, and repair or restore
into a separate root with all subsequent acknowledged changes accounted for. Never
point clients at stale history. Keep the old path available for unconverted folders.

## 4. Deliver desktop access independently

**D1–D3 implemented and verified in isolation.** The targeted run passed
44 cases across 23 suites and 128 module, runtime and Notes unit tests.
The final desktop suite passed with and without the host mount tests.
All 15 desktop packages built. The NixOS VM verified all 14 launcher URLs
and saved Notes and FUSE writes by ID, revision and content over both
transports. It used the packaged desktop, release database module and fast
test runtime. Section 5 covers the packaged release server.

The maintainer approved the section 4 additions, including dependencies,
private change, epoch and retry records, service operations, the Files-only
API, optional runtime socket and independent Linux packages. See the
[desktop guide](desktop.md) for setup and recovery.

The [desktop cases](../tests/src/suites/desktop.rs) use disposable HTTPS
instances, independent homes and a real Chromium Notes session. The
[FUSE VM](../nix/desktop-vm.nix) runs the packaged service as an unprivileged
user with no access to the storage root. The [conversion case](../tests/src/suites/git_native.rs)
checks cursor resets on both switch and rollback.

### D1. A Linux desktop service and a read-only mount

The [module journal](../crates/module/src/desktop.rs) starts with the first
manifest and retains 8,192 changes per owner. The [runtime](../crates/runtime/src/desktop.rs)
authorizes each operation. Listing transferred zero bodies. Midnight Commander
listed the mounted video, FFmpeg sought into it and a full comparison matched
on both HTTPS and local handles. Logout unmounted Cloud.

Package `dar-desktop` and its CLI separately in Nix as a systemd user service. Scope
profiles to instance and immutable account ID. Use revocable Files credentials,
private local state and a user-only socket. Start with authenticated HTTPS, including
loopback. For local hosting, add authorized read-only file handles and staged writes
through the runtime. Keep the storage root private.

Add a paged Files manifest and ordered change feed under `/api/v1`. Pair the initial
scan with a starting cursor and replay changes made during paging. Record file ID,
parent, name, revision, digest, moves and deletions in the mutation transaction.
Audit [file events](../crates/module/src/files.rs) and direct table writes, including
DAV, restores, copies, Torrents and legacy Git pushes.
Reuse the [Photos sequence and reset pattern](../crates/module/src/photo_sync.rs).
Recheck visibility on every request. Reset on stale cursors, restore, storage changes
or permission changes. Live events only wake the client.

Mount `~/Dar/Cloud` using FUSE. Start with owned, unlocked files. Support listing,
stat, open and range reads. Cache by account and digest, invalidate on change and
unmount on logout. Verify with a Linux file manager and a large video. Listing must
download no file bodies. A remote rename must transfer no unchanged content.

### D2. Two-way sync and the first desktop app

The two profiles exchanged Notes, external editor and browser saves. A move
into a new directory and back retained the document ID and inode with zero
body downloads. Restoring into a new database, root and origin and switching
the two transports also preserved the bytes in place. Missing state, quota,
case and rename failures paused sync. A crash followed by a local edit and
remote trash preserved the edit for reconciliation.

- Start with `docs/notes` in a real directory under `~/Dar/Synced`. Save a durable
  per-folder manifest of the last common ID, path, revision and hash outside it.
  Watch for changes and periodically rescan. Stage and verify downloads, atomically
  replace clean files, then advance the cursor. Treat editor save-by-rename as a
  revision of the same document. Preserve IDs on moves and reuse unchanged bytes.
- Submit online changes by ID with the base revision and a retry ID. Propagate
  confirmed deletions to trash. Keep both copies on conflicting edits and preserve
  edits that race deletion. Pause on disk failure, an absent root, ambiguous
  renames, case collisions or a missing manifest. Never infer mass deletion from
  those states. Dar editors require a connection. Preserve external edits discovered
  after disconnect for explicit reconciliation.
- Ship Notes as the first separately installable app using the shared service and
  [existing Notes model](../crates/notes). Verify a save in Notes, another editor and
  the web app on two desktops against both local and remote hosting. Move the instance,
  reconnect, compare IDs and hashes and prove that unchanged files stay in place.

### D3. Expand coverage and add online writes

The [user service](../crates/desktop/src/main.rs) supports disjoint pins or
all eligible Files. Explicit trash requires a named absence and the same
server revision. Failed FUSE writes retained private drafts after a conflict
and disconnect. The [Git client](../crates/desktop/src/projects.rs) exercised
both storage kinds and resumed a private snapshot into a separate checkout
with the original branch, index bytes and working files unchanged. Notes
uses the shared model and CLI. The app launchers open the existing browser
workspaces with their own sessions.

- Pin a folder by syncing a verified native copy. Unpinning must preserve edits and
  leave server data intact. For FUSE writes, stage changes privately and report
  success on flush only after the revision-checked save. Test save-by-rename,
  disconnect and conflicts. Sync and native clones must work without FUSE.
- Offer sync for all eligible files or selected folders. Exclude Locked content,
  private app state and active Git working trees. Handle Mail separately because
  [file deletions propagate upstream](mail.md). Keep contacts, events and tasks on
  CardDAV/CalDAV. Keep reading position, albums and other structured state in their
  existing services. Roll out independent Files, Books and Photos launchers next,
  then the remaining apps. Use each app's own session for structured data. Keep
  desktop Files credentials limited to Files access.
- Put real clones under `~/Dar/Projects` using the stable clone URL. Exclude the
  [entire checkout from file sync](https://git-scm.com/docs/gitfaq). Use fetch and
  push. Later, let users opt into private snapshots of unfinished work. Record
  the base commit, staged and unstaged changes and selected untracked files. Keep
  snapshots outside shared refs. Resume into a separate checkout and verify that
  the original index, working tree and branch remain untouched.

## 5. Server apps and release checks

Server apps run independently of the [desktop service](desktop.md).

The [staging API](../crates/runtime/src/staging.rs) owns directory validation,
disk estimates, writable copies and immutable snapshots. Writers retain their
domain rules. Torrents supplies its piece lock and Agent keeps review and
branch checks. A general editor can use [file workspaces](../sdk/README.md#editing-files)
to check out one revision or create a new output. Saving a draft changes only
its private revision. Publishing checks the target and base revision again
in the Files transaction. The [installed app cases](../tests/src/suites/apps.rs)
exercise restart recovery, account and app isolation, quota changes, competing
edits and publication using the browser SDK.

For a new runtime writer, authorize the job before opening its private
directory. Use `Space::reserve` for expected growth, `checkout` for an editable
copy and `snapshot` to freeze output under the writer's lock. Pass the resulting
digest to a transaction that rechecks the account, destination, base revision
and quota. Keep the draft on failure. Only the published file enters sync.

- [Photos](photos.md) and [Books](books.md) authorize the requested content
  before serving immutable bytes or a cached response. Clients revalidate
  private media. Locked responses prohibit storage.
- [Torrents](torrents.md) snapshots selected, completed staging files before
  hashing. Publication rechecks the account, selection, destination and quota.
  The desktop journal records the published Files entries.
- [Agent](codex.md#dar-projects) uses a private checkout pinned to native main.
  The reviewed paths and digests bind publication to a completed run. Branch
  commit, fast-forward and discard use the same checked Git transaction as
  pushes. Ordinary folders keep Files Apply and Folder History branches.

The [native Agent case](../tests/src/suites/git_native.rs) checks read-only
and revoked grants, edits made after review, retries, quota exhaustion and a
stale main. A separate clone fetches the result of the browser merge. The
[download case](../tests/src/suites/torrents.rs) compares the two selected
files with journal IDs, revisions and digests. The media cases check grants
before and after revocation, including conditional requests.

**Release checks on x86_64 Linux.** With host FUSE enabled, `cargo xtask verify`
passed 255 Rust tests, the Go bridge tests and 74 of 76 acceptance suites.
The Mail and Git tracker browser journeys timed out in parallel and passed
when rerun serially. Together the runs covered 125 acceptance cases.

The [Nix checks](deployment.md#checks) built Dar, the sample app, the chat
bridge and desktop packages. Module evaluation and both NixOS VMs passed.
The server VM checked the client, operator commands and restart persistence.
The desktop VM used the release server for HTTPS and local socket transfers,
verified both Notes and FUSE saves, and checked all 14 launcher URLs.

All verification used [isolated instances](testing.md). No real repository
was converted and no live pilot was enabled.
