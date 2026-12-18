# Dar

Dar is a self-hosted personal cloud for Linux. Run it on a server or your PC.
The [desktop service](docs/desktop.md) syncs selected folders, mounts Files on
demand through FUSE, and keeps Git clones separately. [Torrents](docs/torrents.md),
Agent and [installed apps](docs/apps.md) can work privately before publishing
their changes. Dar also provides OIDC sign-in and SCIM provisioning.

## Screenshots

| Files · light | Photos · dark |
| --- | --- |
| ![Files in the light theme](docs/screenshots/files.png) | ![Photos in the dark theme](docs/screenshots/photos.png) |

| Calendar · light | Contacts · dark |
| --- | --- |
| ![Calendar month view in the light theme](docs/screenshots/calendar.png) | ![Contacts with a contact open in the dark theme](docs/screenshots/contacts.png) |

| Notes · light | Tasks · dark |
| --- | --- |
| ![Notes with a note open in the light theme](docs/screenshots/notes.png) | ![Tasks in the dark theme](docs/screenshots/tasks.png) |

| Phone · Photos | Phone · Calendar |
| --- | --- |
| <img src="docs/screenshots/phone-photos.png" alt="Photos on a phone in the light theme" width="300"> | <img src="docs/screenshots/phone-calendar.png" alt="Calendar day view on a phone in the dark theme" width="300"> |

## Run locally

```sh
nix develop
npm ci
cargo xtask dev
```

Open <http://127.0.0.1:4331>. `cargo xtask dev` builds the stack, keeps its data in
`~/.local/share/dar-rust` and prints the path to the private setup key used to create the
first account. An existing instance's data folder and database are taken over in place
(see `docs/porting.md`).

## Deploy

Build the server with `nix build .#dar` or use the [NixOS module](docs/deployment.md).
For a desktop, see [installation and setup](docs/desktop.md) for `dar-desktop`
and the individual app launchers.

## Develop

Dar is written in Rust: one Cargo workspace with the SpacetimeDB module, the runtime and
the Leptos client in `crates/`, the acceptance suite in `tests/` and the build commands in
`xtask/`; the chat bridge is in Go (`bridge/`) and the installed-app SDK in JavaScript
(`sdk/`). Run all checks with `nix develop --command cargo xtask verify` ([testing](docs/testing.md)). UI work
follows the [design guide](docs/design.md); engineering rules are in `AGENTS.md`.
