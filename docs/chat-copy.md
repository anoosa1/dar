# Chats on a PC, for reading offline

`dar-desktop` can keep a copy of [Chat](chat.md) on a PC. It asks Dar only, with an app password for
**Chat** that may just read, and nothing ever goes back: without Dar nobody can send, and nothing is
sent later. `achat` shows the copy when there is no connection.

```sh
systemctl --user enable --now dar-desktop.service
systemd-ask-password 'Chat app password' | dar-desktop chat connect https://cloud.example.org ada
dar-desktop chat status
```

This is another password than the one for Files, and works without it. In `achat` the same is behind
the account button, **Reading offline**.

Everything is copied by default: all messages, and the files that Dar has stored. Files that Dar has
not loaded from WhatsApp or Discord yet stay there, as copying them would load everything at once.

| Command | |
| --- | --- |
| `chat set files=all`, `files=none`, `files=30d` | Which files: every one, none, or those of so many days |
| `chat set largest=50M` | Leaves larger files out; `0M` is no limit |
| `chat set --account ID copy=off` | A setting for one account only; `copy=off` leaves it out |
| `chat sync` | Asks Dar now instead of within a minute |
| `chat logout` | Forgets the password and keeps the copy |
| `chat forget` | Forgets the password and removes the copy |

Files stop when less than 2 GB of the disk would be free. The copy follows Dar: what is edited or
deleted there changes here too, also accounts and chats that are removed.

The copy is not encrypted. Its files can be read by the user only, but someone who has the disk of a
PC without disk encryption can read them.

## The files

In `$XDG_DATA_HOME/chat` (`~/.local/share/chat`). Programs may read them; only `dar-desktop` writes
them, each one whole and then in place of the old one.

- `copy.json`: `version` (1), `origin` and `username` of the account, `at` (when it was last the same
  as Dar, in milliseconds), `isWhole` (every message was copied once), `revision` (of Dar's changes).
- `overview.json`: what `GET /api/v1/chat/overview` answers.
- `accounts/<account>/threads.json` with every chat and channel, and `servers.json` with what
  `/servers` answers. `progress.json` says what is still to do.
- `accounts/<account>/chats/<chat>/2026-05.jsonl`: the messages of a month (UTC), one JSON object on
  each line as `/messages` gives them, the newest last.
- `accounts/<account>/chats/<chat>/files/<message>-<n>`: the nth file of a message.

`<account>`, `<chat>` (the `jid`) and `<message>` are the IDs, with `%` and two hex digits for
everything but letters, digits, `@`, `_`, `-`, and `.` that is not the first character.

The password is in `$XDG_STATE_HOME/dar/chat-profile.json`, the settings in `chat-settings.json`.
`cargo xtask verify --only chat-copy` tests all of it.
