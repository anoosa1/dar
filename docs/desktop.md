# Linux desktop

Install `dar-desktop` on each PC. It contains the CLI and a systemd user unit.
The server package runs independently. On NixOS, with `dar` as a flake input,
add the package to both the command path and the unit search path.

```nix
{ pkgs, ... }:
let
  packages = dar.packages.${pkgs.stdenv.hostPlatform.system};
in {
  systemd.packages = [ packages.dar-desktop ];
  environment.systemPackages = with packages; [ dar-desktop dar-notes dar-files ];
  programs.fuse.enable = true; # only needed for Cloud
}
```

Create one revocable **Files** app password per device. Choose read access for
browsing and include write access for saving and sync. A mixed-app password is
refused. Pass it on stdin from a password manager or a hidden prompt.

```sh
systemctl --user enable --now dar-desktop.service
systemd-ask-password 'Files app password' | dar-desktop connect https://cloud.example.org ada
dar-desktop status
dar-desktop list
```

HTTPS certificate validation applies on loopback too. For a private CA add
`--ca /absolute/path/to/ca.pem`. On the server host, an operator can enable
[`desktopSocket`](deployment.md#desktop-transfers). Add
`--local /run/dar-desktop/files` to `connect` to use it. Each transfer still
requires an authenticated HTTPS decision. The runtime passes a read-only
descriptor for one revision or receives an upload into staging.

One private state directory (`$XDG_STATE_HOME/dar`, normally
`~/.local/state/dar`) binds this Linux profile to the issuer key fingerprint
and immutable account ID. Keep it outside `~/Dar`, on the same filesystem
as `~/Dar/Synced` for atomic replacement. The user socket at
`$XDG_RUNTIME_DIR/dar/control` checks the caller's UID. `logout` unmounts Cloud,
stops syncing and removes the stored password. Local copies, snapshots and the
identity binding remain. Revoke the password in Dar to end server access.

## Cloud and Synced

- `dar-desktop mount` mounts `~/Dar/Cloud` read-only. Metadata browsing fetches
  no bodies. Opening checks access. Reads use ranges and a bounded, per-mount
  digest cache. `dar-desktop unmount` closes the mount.
- `dar-desktop mount --write` opts into online writes. Check errors from both
  fsync and close. A failed flush leaves a private `stage-*` file in the state
  directory. Compare it with the current version before saving again. A
  successfully flushed temporary file renamed over a document creates a new
  version of the destination ID. A shell redirection can flush truncation
  separately from content. Read the current revision before the next save.
  Unlink and empty-directory removal use Trash.
- `dar-desktop pin docs/notes` syncs real files into `~/Dar/Synced/docs/notes`.
  Pin other existing folders by relative path or choose `pin --all` for the
  eligible tree. Use disjoint selections and start with empty directories.
  `unpin docs/notes` stops syncing and keeps both copies. Sync and Git work
  without FUSE.

Only owned, unlocked Files qualify. Mail-managed content, native repositories,
Git working trees and private service data stay outside sync. Manage Mail in
[Mail](mail.md), where deletions can affect the upstream account. Contacts,
calendar events and tasks keep CardDAV and CalDAV. Books progress and Photos
albums remain in their respective services.

Server apps run even when every desktop is offline. Photos and Books open
authorized Files content directly. Completed torrent files appear in eligible
folders on the next sync. Agent work on native repositories appears in
[Git](git.md#agent-review) after publication. Fetch it in Projects.

### Reconciliation

The service watches each pin and rescans periodically. `dar-desktop sync`
requests a pass now. Each private manifest records the last verified IDs,
paths, revisions, hashes and cursor. A changed name can reuse the same bytes.
An unchanged scan reuses a verified digest when the file's inode, size,
modification time and change time still match the manifest.
A competing edit keeps the remote version and a `conflict-*` copy of the local
edit. Conflict files inside Synced are themselves synced.

- Check `status` for a pause. Restore an unavailable directory or damaged
  manifest, resolve case collisions or ambiguous renames and free disk or
  server space as needed. Review edits made during disconnection. Then run
  `dar-desktop reconcile`. Keep the original files while recovering state.
- A missing local file alone never deletes server data. Restore the local
  file or explicitly confirm one missing path with
  `dar-desktop trash docs/notes Plan.md`. A newer server revision blocks it.
  Confirming a deletion leaves unrelated edits pending for reconciliation.
  A confirmed remote trash moves a clean local file into private `trash-*`
  storage. Review retained files before removing them.
- After an [instance move](deployment.md), reconnect once using the new
  HTTPS origin and a valid Files password. Keep the issuer keys and account
  IDs. A fresh scan compares hashes in place. A storage switch, changed
  permissions or expired journal invalidates the cursor. If previously
  synced IDs disappear without tombstones, sync pauses. Review the changes.
  `dar-desktop reconcile` moves those local paths, including unsent edits, to
  `$XDG_STATE_HOME/dar/recovered-<id>/` before continuing. When a pinned root
  itself became a native Git repository, unpin it, keep the old copy and clone
  the repository separately.

## Notes and launchers

`dar-notes` opens the existing Notes workspace and supports online Markdown
commands through the service. It follows the account's Notes folder (default
`docs/notes`) and reuses an existing pin that covers it. Use revision 0 to
create a note and the returned revision for subsequent saves.

```sh
dar-notes list
printf '# Plan\n\n#today\n' | dar-notes save Plan.md 0
dar-notes read Plan.md
```

The same commands are available as `dar-desktop notes …`. Notes uses the
shared Markdown model for tags and links. The separately installable
`dar-files`, `dar-books`, `dar-photos`, `dar-contacts`, `dar-calendar`,
`dar-tasks`, `dar-mail`, `dar-git`, `dar-news`, `dar-chat`, `dar-agent`,
`dar-prayers` and `dar-torrents` launch the existing web workspaces in the
default browser. Sign in there with the intended account. Only the app URL
is passed to the browser.

## Chats

`dar-desktop chat` keeps a copy of Chat for [reading offline](chat-copy.md), with an app password of
its own.

## Projects

Run `dar-desktop clone FOLDER_ID` for a [stable Git URL](git.md#clone-addresses).
The checkout lives at `~/Dar/Projects/FOLDER_ID`. Use `fetch FOLDER_ID` or
`push FOLDER_ID` through the CLI. Git receives credentials over a pipe scoped
to that HTTPS host and repository. Fetch and push refresh the origin after a move.

For a private, device-local snapshot, run
`dar-desktop snapshot FOLDER_ID [path/to/untracked ...]`. The service stores
the base commit bundle, staged and unstaged binary patches and only the selected
non-ignored untracked files. Save the returned snapshot ID. Run
`dar-desktop resume FOLDER_ID SNAPSHOT_ID` to apply them in a separate detached
checkout. The original checkout and shared refs stay unchanged.

## Files protocol

The service POSTs to `/api/v1/files/desktop/{profile,manifest,changes,content,write}`
with Files Basic authentication. Browser cookies and Origin headers are refused.
The first page supplies a cursor. Continue with that cursor and each `next` key
as `after`, then replay ordered changes from the starting cursor. Discard a
partial scan on reset. Each owner retains up to 8,192 changes and 8,192 write
receipts. Neither journal is restored from backup.

Content requests name an ID, revision and digest. Writes carry a base64url
JSON `X-Dar-Write` header with identity, epoch, retry ID, operation, target
and base revision. Uploads also declare size and SHA-256. The server checks
access, quota and revision before accepting data and again when publishing.
