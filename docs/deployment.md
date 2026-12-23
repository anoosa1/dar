# Deployment

The root flake exports `packages.<system>.dar` (also `default`), `chat-bridge`,
`sample-app`, `apps.<system>.default`, `nixosModules.default` (also `dar`),
`checks.<system>.module-evaluation`, `checks.<system>.nixos-vm`,
`checks.<system>.desktop-vm` and the dev shell.
The [desktop service and app launchers](desktop.md) are separate packages.
The package ships the Rust runtime (`dar-runtime`), the Rust SpacetimeDB module
(`dar_module.wasm`), the Leptos/Wasm browser client (with the installed-app SDK
bundle, the pure-Rust PDF renderer Web Worker, and lazily loaded esbuild bundles
for the CodeMirror Notes editor and KaTeX/Mermaid Markdown renderers), the Go Chat
bridge (`dar-chat-bridge`), and SpacetimeDB
2.14.1. Everything is built offline in Nix; the server never compiles code,
installs packages or requires a Node.js runtime. Startup publishes the bundled
database module in place without discarding existing state.

## NixOS service

```nix
{
  imports = [ dar.nixosModules.default ];
  services.dar = {
    enable = true;
    origin = "https://cloud.example.com";
    configureNginx = true;
  };
  security.acme = { acceptTerms = true; defaults.email = "operator@example.com"; };
}
```

Pin the flake input to the revision you deploy and point DNS at the host before
enabling ACME. Options: `package`, `origin`, `port` (4311), `databasePort` (4310),
`databaseName` (`dar`), `stateDirectory` (`dar` under `/var/lib`),
[`desktopSocket`](#desktop-transfers) (off by default), `configureNginx`,
`openFirewall` (defaults to the nginx choice), `apps` ([installed apps](apps.md)),
`agent.*` ([Codex](codex.md), [Claude Code](claude-code.md)), `news.allowPrivateNetworks` ([News](news.md)), `mail.providers` ([Mail](mail.md)), `photos.immichAllowLocalHost` ([Photos](photos.md)), `media.*` (`cacheGigabytes`, `conversions`, `gpu`, `tmdbKeyFile`, `musicbrainzContact`; [Videos](videos.md), [Audio](audio.md)), `torrents.*` (`enable`, `listenPort`, `openFirewall`, `bindAddress`, `bindInterface`, `enableDht`, `allowPrivateTrackers`, `maxActiveDownloads`, global rate caps; [Torrents](torrents.md)) and `oidc.clients` (below). Keep origin, database
name and state directory stable across upgrades. No credentials go in Nix.
The package puts `git`, `gzip`, `curl`, `exiftool`, `libvips`, `ffmpeg` and `libarchive` on the service PATH for
Git, Books and [Photos](photos.md); Photos' regenerable thumbnails and converted videos live in `photo-cache/` under
the state directory (safe to delete; converted videos can be large). Videos and Audio keep theirs in
`media-cache/`, up to `media.cacheGigabytes`. Music apps use `/rest/`, with the app password in the
address: a reverse proxy of your own must leave it out of its access log. The Immich
mobile app uses `/.well-known/immich` and `/dav/immich/api`; a reverse proxy must pass
both through (the generated nginx does) and allow 128 GiB request bodies.

Keep the storage root private to Dar. Books, Photos, Videos and Audio use authorized blobs,
Torrents snapshots completed files into `uploads/` before publication, and
Agent uses private working copies. None needs a desktop profile or FUSE.
See [Storage](#storage) before moving an instance with unfinished edits.

### Desktop transfers

Remote and local desktops both use authenticated HTTPS. On the same host,
`services.dar.desktopSocket = true;` also enables `/run/dar-desktop/files`
for authorized read handles and staged uploads. Outside NixOS set
`DAR_DESKTOP_SOCKET` to an absolute path in a runtime-owned directory
without group or other write access. Leave it unset for HTTPS transfers.
Keep the storage root private. A socket challenge expires after ten seconds
and is redeemable only once through the Files API.

For moves, preserve issuer keys and account IDs. Reconnect the
[desktop profiles](desktop.md#reconciliation) to the new origin. Restore
starts a new journal epoch. Review any pending local edits before reconciliation.

### Upgrading from the TypeScript stack

An existing TypeScript-stack NixOS deployment switches to the Rust stack in place
when you update the flake input and rebuild: keep the same `stateDirectory`
(`/var/lib/dar`), `origin` and `databaseName`. Back up first. On restart,
`bin/dar` starts SpacetimeDB on the existing database, publishes the Rust module
over it in place, and takes over existing sessions, app passwords, uploads,
OIDC tokens/keys, blobs and installed apps without exporting or converting data.

### Proxy

- Dar and its database listen on loopback only; never expose the database API.
- `configureNginx = true` sets up HTTPS, opens 80/443 and forwards only the exact
  subscription WebSocket and the POST-only `/spacetime/v1/identity/websocket-token`
  exchange; other `/spacetime/` routes are rejected. DAV and well-known routes
  go to Dar. Bodies stream with a 128 GiB limit.
- It also maps the public hostname to `127.0.0.1` in `/etc/hosts`, because
  SpacetimeDB fetches Dar's HTTPS signing keys and the host must reach its own
  origin. With your own proxy, make sure that works.
- Any proxy must set the canonical `Host`, `X-Forwarded-Proto: https` and
  overwrite `X-Dar-Client-IP` with the client address (used for rate limits).
  Never forward client-supplied values.

### Storage

The static `dar` user owns `/var/lib/dar` (mode 0700). DynamicUser is not used
because its symlinked state conflicts with Dar's no-symlink rule. Host aliases
such as `/var/lib -> /data/lib` are fine; the state directory and managed
directories like `blobs` must not be symlinks. The unit uses a read-only system,
private temp storage, and drains runtime and database on stop.

Account storage is unlimited by default. Administrators can set a per-account
limit in Settings → Directory (or `PUT /api/v1/identity/users/{id}/storage` with
`{"quota": bytes}`, `null` for unlimited). Limits are kept in backups. A limit
below current use blocks new uploads and copies but keeps existing files.

Keep `workspaces/`, `agent-workspaces/`, `torrents/`, `uploads/` and `blobs/`
on the same filesystem. Dar estimates free space for outstanding staging
writes. Other processes can still consume that space. Only published versions
count toward Files usage. Leave room for temporary copies and Git operations.

Private working directories stay on this instance across restarts. Operator
backups omit unpublished drafts and incomplete pieces. Publish important edits
before moving an instance. Restore into a fresh root. Restored torrents start
paused and can fetch missing data when resumed.

### OIDC clients

```nix
services.dar.oidc.clients.photos = {
  name = "Photos";
  redirectUris = [ "https://photos.example.com/oauth/callback" ];
  scopes = [ "openid" "profile" "email" ];
  secretFile = "/run/secrets/dar-photos";
};
```

- The attribute name is the client ID; the issuer is `https://cloud.example.com/oidc`.
- Confidential (default) clients need a random secret of at least 32 characters.
  `secretFile` is a quoted absolute runtime path (never a Nix path or store path),
  loaded with systemd `LoadCredential`.
- Public clients set `type = "public"` and omit `secretFile`. Other options:
  `postLogoutRedirectUris` (`[]`), `enabled` (`true`), `requirePkce` (`true`;
  only confidential clients may turn it off).
- Changes apply on restart (also after changing secret contents). Listed clients
  override UI edits; omitted ones are kept. Disable with `enabled = false` or
  delete in Administration. With no clients declared, `/var/lib/dar/oidc.json` is
  read instead.

Gitea 28.2.0 does not send PKCE from an OIDC login source:

```nix
services.dar.oidc.clients.gitea = {
  name = "Gitea";
  requirePkce = false;
  redirectUris = [ "https://git.example.com/user/oauth2/dar/callback" ];
  scopes = [ "openid" "profile" "email" ];
  secretFile = "/run/secrets/dar-gitea";
};
```

In Gitea → Site Administration → Identity & Access → Authentication Sources, add an
OAuth2 source named `dar` with provider OpenID Connect, client ID `gitea`, the
secret, discovery URL `https://cloud.example.com/oidc/.well-known/openid-configuration`
and scopes `profile email`. The source name is part of the callback URL. Changing
an existing client's settings revokes its grants, so users authorize again.

## First setup and operation

```sh
systemctl status dar
journalctl -u dar -f
sudo cat /var/lib/dar/secrets/bootstrap-token
```

Enter the setup key on the HTTPS first-administrator screen. Backups and other
operator tasks use `dar-operator` as the `dar` user (`backup <dir>`, `restore <dir>`,
`export-files <username> <dir>`, `release-backup <id>`, `enable-user <username>`,
`disable-user <username>`, `recover-password <username> <password-file>`,
`configure-oidc <file> [optional]`, `deliver-reminders`, `reconcile-storage`,
`sweep-orphans`, and offline
`apps-list|apps-install|apps-enable|apps-disable|apps-uninstall`):

```sh
sudo -u dar env DAR_ROOT=/var/lib/dar DAR_DATABASE_URL=http://127.0.0.1:4310 \
  DAR_DATABASE_NAME=dar DAR_DATABASE_TOKEN_FILE=/var/lib/dar/secrets/database-token \
  /nix/store/…-dar/bin/dar-operator backup /var/backups/dar/backup-1
```

Protect backups like credentials. Back up before upgrading: rolling back the Nix
package does not roll back a schema migration. Never restore over a live root;
for a cold restore into an empty root, `dar --restore <backup-directory>` starts
SpacetimeDB, publishes the module, restores the backup and starts the runtime.

Snapshot v14 adds Git issues, pull requests, comments, timeline events and labels.
Restoring v1–v13 prints a warning and leaves the tracker empty. To keep existing
discussions, upgrade the original instance and take a fresh backup there before
moving or converting a repository.

### Native Git recovery

Since v15, snapshots include each native repository's generation, refs, symbolic HEAD,
logical usage and the SHA-256 of its self-contained `<folderId>.bundle`. Empty
repositories have an explicit record without a bundle. Keep the whole directory.
The operator drains pending writes and holds an exclusive lock through the durable
snapshot and bundles. Ordinary Files content stays pinned until copying finishes.
If interrupted, stop the failed backup, read the ID from its `pending.json`, run
`dar-operator release-backup <id>` and start a new backup in a fresh directory.
Only a verified `complete.json` marks a usable backup.

Restore into a fresh database and empty root. Restore checks digests, exact refs,
Git integrity, saved PR tips, grants and usage before the instance serves requests.
Native creation or restore upgrades `instance.json` to `dar-spacetime-v2`. Keep
that marker. Older binaries cannot open this format. Never remove files under
`repositories/` as part of clearing the disposable `git/` cache.

On restart Dar cancels a pending write if all refs are still old and completes
it if all are new. Mixed or unexpected refs block that repository and backups.
Preserve the root and database together, stop writers, and compare with a known-good
copy before repair. Recover in a separate root and account for later acknowledged
writes. Never initialize a replacement or discard a pending operation by hand.
`dar-operator reconcile-storage` also checks native repositories and recalculates
their charges from reachable objects.

### Converting one folder

Use only disposable instances during verification. Run each `git-convert` command
below through `dar-operator` or `dar-runtime`, with the same database, credentials
and root as backup. ID is the folder UUID. BEFORE, AFTER and RECOVERY each name
a new private backup directory outside the data root. Keep
the Git signature verification programs and trusted keys available. For SSH,
set `DAR_GIT_ALLOWED_SIGNERS` to the absolute path of the allowed signers file.
For OpenPGP, set `GNUPGHOME` to the verifying keyring.

1. Run `git-convert inspect ID`. Review dirty paths, grants, links, app folders,
   nested repositories, Agent work, uploads, refs, quota and disk space with
   the owner. Inspection uses temporary storage and leaves the live cache,
   pins and working tree untouched. The space estimate covers export, staging
   and the test clone. Budget separately for backups and a restored instance.
   Clear blockers or keep Folder History. Obtain [owner approval](git.md#owner-choice).
2. Run `git-convert prepare ID BEFORE` to create and read back a full backup,
   pin pending IDs once and stage an independent repository. Check
   `git-convert status ID` after an interruption. Resume a pinned operation with
   the same backup. If backup itself failed, follow the release procedure above
   and retry with a fresh directory.
3. Run `git-convert verify ID`. Check the saved refs, objects, main tree,
   signatures, pull request tips, integrity and client results. Run
   `git-convert switch ID BEFORE` with the same verified backup. This freezes
   writes, checks again and durably publishes before the database switch.
   Retry an interrupted switch with the same arguments. Use `git-convert cancel ID`
   before the database switch to abandon the attempt. Cancel stale or withdrawn attempts
   before inspecting and obtaining fresh consent.
4. Leave the repository read-only. Have the owner fetch and check Git. Run
   `git-convert observe ID AFTER` and restore AFTER into a separate empty root
   and fresh database. Check the restored repository, archive and discussions.
   With owner confirmation, run `git-convert enable ID AFTER RESTORED_ROOT`.
   This checks the restore receipt, bundle, refs, Git integrity and archived bytes.

Snapshot v16 keeps converted archives separate from current Files and tracks the
observation or recovery state. Pre-switch backups restore Folder History. Keep
all private archive data until a separate retention decision.

Before any native write, `git-convert rollback ID` pauses access, checks the
original tips, tracker and archive and restores Folder History. Keep the retired
repository under `repositories/.<generation>.rolled-back`. After a Git or tracker
write, rollback freezes writes. Run `git-convert rollback ID RECOVERY` to capture
the latest refs and tracker together. Repair or restore in a separate root,
account for every acknowledged change and keep the source frozen. Never point
clients back to stale history.

## Checks

```sh
nix build .#dar .#sample-app .#chat-bridge .#checks.x86_64-linux.module-evaluation --no-link -L
nix build .#dar-desktop .#dar-notes .#checks.x86_64-linux.nixos-vm .#checks.x86_64-linux.desktop-vm --no-link -L
nix flake check -L
nix develop --command cargo xtask verify
```

The `module-evaluation` check evaluates the NixOS module, assertions, OIDC
credential indirection, torrent firewall rules and generated nginx configuration.
`nixos-vm` boots the
NixOS module in a VM (requires KVM), verifies `/api/v1/auth/status`, client
serving, private storage permissions, `dar-operator` and service restart persistence. `desktop-vm` runs
the separately packaged user service and Notes against the release server
over HTTPS and the optional local socket. It checks app launch URLs, seeks in
a mounted video, compares bytes, verifies saved IDs and revisions, and checks
that logout unmounts the filesystem. x86_64 Linux is
exercised; ARM64 is exported but untested.

`dar` defaults to production HTTPS settings. `dar --development` is a
loopback-only development mode, never for public deployment.
