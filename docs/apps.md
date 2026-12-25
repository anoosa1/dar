# Installed apps and optional apps

Dar runs trusted, administrator-installed app packages built with SDK API v1
([author guide](../sdk/README.md)). `apps/sample-app` is the bundled example.
Installed clients share Dar's browser origin and must be trusted. The Rust
runtime leaves packages that declare Node server hooks unavailable. These
packages are unrelated to OIDC "registered applications".

## Install

NixOS:

```nix
services.dar.apps = [ dar.packages.${pkgs.stdenv.hostPlatform.system}.sample-app ];
```

Build with `nix build .#dar .#sample-app`, then rebuild and restart. The
generated read-only registry is authoritative; no app is enabled by default.

Other hosts, from `nix develop` with Dar stopped:

```sh
node sdk/build.mjs apps/sample-app
dar-runtime apps-install /path/to/root apps/sample-app/dist
```

Operator commands (`dar-operator` when packaged): `apps-install <dir>`,
`apps-list`, `apps-enable|apps-disable|apps-uninstall <id>`. They update the
private registry atomically and hold the instance lock, so restart afterwards.
They do not change a host registry set with `DAR_APPS_FILE` (a JSON array of
`{path, digest?, enabled?}`). `DAR_DISABLE_APPS=1` starts without installed apps.

Packages are validated (ID, API major, file inventory, size, digest, no symlinks)
before any code runs. A broken package or failing Node hook is reported in
Administration → Apps and leaves the rest of Dar working. There is no browser
upload, marketplace, automatic update or hot reload.

## Enable and disable

Administration → Apps (also in the account menu as Manage apps) enables or
disables Notes, Tasks, Mail, Agent and host-enabled installed apps immediately for the
whole instance. Files, Contacts and Calendar are always on. A disabled app leaves
the app rail and search, its APIs stop and external hooks are disposed; its data
is kept. Calendar's DAV routes, including tasks, stay available. This setting can
only restrict what the host configuration enables.

## Data

- Records are scoped to a live account and app with exact revision checks:
  64 KiB per record, 1 MiB and 128 records per account/app, 50 per page.
  App passwords do not authorize these APIs; apps cannot add database tables.
- The optional [`files:workspace` permission](../sdk/README.md#editing-files)
  lets an installed app edit an account's eligible Files through private drafts.
  Only publication creates a Files version, charges quota and wakes sync.
  Drafts are scoped by account and installed app ID. They survive restarts
  on the same storage root and are excluded from operator backups.
- Disabling or uninstalling a package preserves its data. Reinstalling the same
  ID reconnects it. Deleting an account deletes its database records. Private
  draft directories remain on disk until removed by the operator.
- Backups since format v6 include app records and the package inventory.
  Restore never runs packages. Keep pinned packages with your backups.
- Back up and test against an isolated restore before installing a version that
  changes stored data. Code rollback does not undo data migrations.

## Agent

Optional built-in app at `/agent` with its own account-scoped storage (not the SDK
quota). A project is a repository in Dar or a folder that one of your PCs works on
([Agents on your PCs](agent-runner.md)), or a credential-free Git URL, which runs on the server with
its existing Codex or Claude Code login. Projects of a Files folder from earlier versions still work there. See [Codex setup](codex.md),
[Claude Code setup](claude-code.md) and the
[Agent workspace](spacetimedb/agent-workspace.md). Without a connected agent,
messages can still be saved.

## News

Optional built-in feed reader at `/news` with account-scoped storage, OPML
import/export and Nextcloud News API sync for mobile clients at `/dav/news`. See
[News](news.md).

## Mail

Optional built-in client at `/mail` for IMAP and SMTP, JMAP and OAuth2 (Google, Microsoft)
accounts from providers the administrator sets up (Nix or Mail settings → Providers). Every
message is mirrored as an `.eml` file in `docs/mail`, read from there, and changes made to
those files go back to the server. See [Mail](mail.md).

## Chat

Optional built-in client at `/chat` for WhatsApp and Discord: link WhatsApp as a linked
device with a QR or pairing code, or sign in to your own Discord account with its QR code
(against Discord's terms; Link Discord says so), then read and send messages and talk in
Discord voice channels from the browser; each account keeps its own chats. The Dar package includes the Go bridge
(`dar-chat-bridge`). See [Chat](chat.md).

## Photos

Optional built-in gallery at `/photos` for the pictures and videos you keep in
Files: month-grouped library, favorites, videos, archive, albums, Live Photos,
stacks, duplicates, a trash view, the Locked folder, sharing with people and
links (`/s/…`), the Immich mobile app and an Immich server connector, video conversion for the browser and uploads into `pics/YYYY/MM`.
Media tools come with the Dar package. See [Photos](photos.md).

## Prayer Times

Optional built-in app at `/prayers` (`crates/client/src/prayers/`) using
pure-Rust astronomy calculations with zero external network, IP or geocoder lookups.
Supports saved locations, an offline city catalog, explicit browser geolocation on
click, 10 calculation conventions (`MWL`, `ISNA`, `Egyptian`, `Karachi`,
`Umm al-Qura`, `Diyanet`, `MUIS`, `UOIF`, `Tehran`, `Custom`), Standard/Hanafi Asr,
high-latitude bounds, per-prayer offsets, Qibla compass with live Sun alignment cue,
Sunna/night landmarks, tabular Hijri dates, `.ics`/`.csv`/JSON export and daily
prayer status tracking (`unprayed`, `on_time`, `late`). Polar events stay unavailable;
there is no adhan audio or push notification. See [Prayer Times](prayer-times.md).
