# Chat

Optional built-in app at `/chat`: a client for other platforms, not a network of its
own: WhatsApp and Discord. Layout follows the selected
[mock A with account tabs](spacetimedb/chat-mocks.html) (November 17, 2026),
[mock B, the voice dock](spacetimedb/discord-mocks.html) (November 18), and the
November 26 [redesign mock](spacetimedb/chat-redesign-mock.html); see Chat
in the [design guide](design.md). Administrators can disable it in Administration → Apps;
data is kept and every account disconnects.

## Decisions (maintainer, November 17)

- WhatsApp through [whatsmeow](https://github.com/tulir/whatsmeow) in a Go bridge. Go is
  approved for this bridge; more of Dar may move to Go later.
- No Postgres or SQLite: whatsmeow's device keys and all chat data live in
  SpacetimeDB through a custom whatsmeow store.
- On linking, import as much history as WhatsApp provides.
- Accounts never mix: each linked account is a tab with its own chats, views and counts.

## Decisions (maintainer, November 18): Discord

- Discord through the person's **own account**, not a bot: Dar is a user client in the Go
  bridge (QR sign-in, gateway, REST). Discord's terms forbid this and can lead to the
  account being limited or closed; the maintainer accepted that, and Link Discord says so.
- Voice is wanted, and Discord requires its DAVE end-to-end encryption for calls (since
  March 2026): the bridge uses [dave-go](https://github.com/thomas-vilte/dave-go) (pure Go,
  Apache-2.0, not independently audited) for it, with the browser's microphone and playback.
- Layout: mock B (a voice dock in the sidebar while text channels stay usable), with A's
  full call view when the voice channel itself is opened.

## What works

- **Linking:** Link WhatsApp opens the right editing pane with a QR code (drawn by
  `shared/qr.ts`) or, on phones, a pairing code for the phone number. Dar shows up as
  “Dar” in the phone's Linked devices. Up to 10 accounts; Link again reuses an
  unlinked account's history (a different number starts it afresh).
- **Chats:** named account tabs with status dots; Chats (`Pinned` / `Recent` sections, quick
  filter chips `All` / `Unread` / `Pinned` / `Groups`, hover pin/mute/archive triage), Unread,
  Groups and Archived; previews with sender, media label, ticks, pin, mute (`bellOff`) and unread
  counts; shortcuts `J`/`K` and `Alt+1–9`. New chat by phone number.
- **Messages:** text with safe clickable URLs and inline Markdown (`**bold**`, `*italic*` (bold on WhatsApp, as there),
  `` `code` ``, `~~strike~~`), clickable reply quotes that scroll and flash the original message,
  edits, deletions, in-chat `Find` (`Ctrl/Cmd+F`), per-thread preserved drafts and configurable
  `Enter` / `Ctrl+Enter` sending + emoji picker. Sending is stored first as pending under WhatsApp's own message ID, so a retry
  can never duplicate it; failures offer Retry and Delete. Delivered and read ticks follow
  receipts. Opening a chat, or coming back to it, sends read receipts.
- **Message actions:** hover quick-react/reply buttons and the message menu react (`👍`/`❤️` +
  six quick reactions, or any emoji; chips under the bubble show who and remove yours), reply,
  forward, copy, star, pin, edit your text or caption within 15 minutes, delete for everyone (yours) or from Dar only (local; WhatsApp and the
  phone keep it). Every change goes to WhatsApp before Dar records it.
- **Chat info & settings:** tabbed fourth sheet (`Overview`, `Media`, `Members`) with mute
  (8 hours, 1 week, always), pin and archive syncing through WhatsApp app state, recent photos and
  documents, and circular member avatars. `Chat settings` (`Accounts`, `Display`,
  `Notifications`, `Keyboard shortcuts`) saves `chatDensity` (`Comfortable`/`Compact`), `chatSendKey`,
  `chatFormatMarkdown`, `chatShowEmoji`, `chatNotify`, `chatShowOnline` and `chatShowTyping`.
- **Attachments:** photos and stickers fit naturally (no stretching in flat channels) and open in
  an in-app lightbox (`Download` and `Save to Files`); videos play on request; voice notes and
  audio render in a waveform player with seek and `1×`/`1.5×`/`2×` playback speed; documents render
  as cards. Each downloads from WhatsApp the first time it is shown (new photos, stickers and voice
  notes up to 16 MiB as they arrive), once, into the content-addressed blob store; HTML and other
  active types only download. Expired media is requested from the phone again. Saving to Files uses
  the shared folder picker (a taken name gets a number). Deleting a message for everyone removes its
  attachment.
- **Sending files:** Attach takes photos and videos, any file, or one from Dar's Files; dropping on
  the chat and pasting work too. Each file uploads at once into the blob store
  (`POST /api/v1/chat/uploads`, or `/uploads/fromFiles`) and `/send` names the uploads, so the
  message is stored with its files before anything goes out; Retry sends the same ones. An upload
  belongs to the session that made it and is forgotten after six hours. WhatsApp gets one file per
  message, the text under the first: photos as JPEG up to 4096 pixels without their metadata, GIFs as
  looping MP4, and what its apps cannot play as a document (`runtime/src/chat/outgoing.rs`). “File”
  sends a photo as it is. Up to 10 files at a time, 2 GB each.
- **More than text** (both platforms; `runtime/src/chat/compose.rs`): typing `@` in a group names a
  member; a link in a WhatsApp message shows its preview while writing and takes it along
  (Discord makes its own); Attach also sends polls and, on WhatsApp, locations and Dar contacts;
  the emoji button has stickers. Polls take votes and show who chose what, places open the map
  outside Dar, a contact offers to start a chat. What a message has besides text and files is
  JSON in its `details` column (`module/src/chat_details.rs`), cut to known parts and sizes.
- **Forwarding:** to up to five chats of any account. Between two chats of one Discord account it is
  Discord's own forward; everywhere else Dar sends the text and files again, a place or a contact
  in words where the platform has no such message.
- **Star and pin:** a star is the account's (on Discord, Dar's own), a pin the chat's, for a day, a
  week or 30 days on WhatsApp. Starred messages are in the account's and the chat's menu, pinned
  ones in the chat's.
- **Pictures from elsewhere** (previews, embeds, custom emoji, GIFs) come through Dar
  (`GET /api/v1/chat/picture`, `runtime/src/chat/pictures.rs`): the browser never asks another site,
  private addresses are refused, and a cache of 512 MB in `chat-pictures/` holds them.
- **Voice messages:** with nothing written, the send button records. The browser's recording becomes
  Opus in Ogg with its waveform, as both platforms expect.
- **Dar contacts:** a chat whose number is in any address book you can read (owned or
  shared) takes the contact's name, in the list, the conversation, group senders and
  group members. Numbers saved without a country code (a trunk 0, or a short number) take
  the country of the account's own WhatsApp number. Chat info shows the contact with Open,
  or Add to Contacts, which saves the number in a Dar address book. New chat lists Dar
  contacts with phone numbers. Contacts are only read: nothing is written to WhatsApp or
  the phone. Names follow contact changes live.
- **History:** Dar asks for a full sync with no day or size limit; the phone decides
  what it sends. Progress shows on the account card. At the start of a chat, "Get earlier messages
  from your phone" asks for 50 more before the oldest one Dar has; they arrive as history.
- **States:** connecting, reconnecting, unlinked (history stays, read-only), and lasting
  failures (another copy using the keys, a temporary ban, an outdated bridge).
- **Live:** the browser subscribes to `my_chat_changes`. When its revision moves, the page asks
  `GET /api/v1/chat/changes?after=<revision>` which accounts, chats and messages changed and loads
  only the list, the servers or the open chat again. The answer comes from `chat_recent`
  (`module/src/chat_recent.rs`), which keeps the last 20,000 changes per person; `reset` means
  that is not enough and everything loads again.

## Right now (both platforms)

- **Who is online or typing** goes through one WebSocket per page, `/api/v1/chat/live` without an
  account (`runtime/src/chat/presence.rs`). The page says whether it is in front of you and which
  chat is open (`here`), and when you write or record (`typing`); it hears `presence`, `typing`
  and `picture`. Nothing of this is stored. WhatsApp tells about the people whose chats you have
  opened, Discord about friends and people you message, with Idle and Do not disturb.
- **What others see:** your accounts are online, and typing, only while a page is in front of you;
  ten seconds after the last one goes they are not. Otherwise Dar's Discord session is invisible and
  away, so the phone keeps its notifications. Messages are marked as read only while you look, too.
  Settings turns either off.
- **Pictures** of people, groups and servers come through Dar
  (`GET /api/v1/chat/picture?accountId=&person=`), kept for a day or until the platform says that
  one changed. Without one the initials stay (204).
- **Notifications** (`runtime/src/push.rs`, shared with Agent) are Web Push, encrypted, and also
  arrive while Dar is closed. Each browser asks for them in Chat's settings. Not for muted or
  archived chats, chats in front of you, messages read elsewhere or older than twelve hours, and in
  servers only when someone mentions you. They need a secure (https) address.

## Groups, servers and people

Reading goes through `GET /api/v1/chat/look?what=`, changes through `POST /api/v1/chat/manage` with an
`action` (`runtime/src/chat/places.rs`; in the bridge `groups.go` and `discord_places.go`). Apps on a PC
use the same two.

- **WhatsApp groups:** New chat makes one or joins with an invite link. Chat info renames it, changes
  its description, shows and renews the invite link, adds and removes members and makes admins, and
  says who may write and who may edit it; what only admins can do is shown to admins alone. Leave
  group keeps the chat here.
- **Disappearing messages** are set per chat (off, a day, a week, 90 days). Dar deletes such a message
  when its time is over, also from copies on PCs.
- **Status:** what contacts share for a day is one chat of its own, outside the lists, the counts and
  the notifications. A reply goes to the person alone. A text or a photo can be shared from there.
- **Blocking:** in a person's chat info; the list of blocked people is in Chat settings.
- **Discord threads and forums:** threads you follow are chats below their channel. A message starts
  one, a forum lists its posts and takes new ones, and following ends from chat info.
- **Members:** a server's members in chat info with who is online, as many as Discord gives (a
  hundred of a large server). A member's profile has roles, servers in common, Message and Add a friend.
- **Friends:** requests in both directions are in New message. **Server settings** has what to hear
  about, muting, and a search that Discord answers, for what Dar does not have.

## Apps on a PC

`achat` in the workspace repository, and any other program, may use Chat with an app password that
has the **Chat** permission (Settings → Account → App passwords), for reading or for reading and
sending. `runtime/src/chat/app.rs` serves it:

- The addresses are the ones of the page, `/api/v1/chat/*`, with HTTP Basic sign-in instead of the
  cookie. Requests with an `Origin` or a cookie are refused, so no page can use one. Linking and
  removing accounts and Web Push stay in Dar: `/accounts` and `/push` are not found.
- `/api/v1/chat/live` is the page's WebSocket, and also says `changed` with the new revision, so that
  the app asks `/changes?after=`, and `news` with a title and text for each message that is worth a
  notification. The password is checked again every minute; removing it ends the connection.
- With a password that only reads, the person is never shown as online or typing.
- With one that sends, an app takes part in [calls](#calls): `/voice/*`, `/calls/decline` and
  `/live?accountId=` are the page's. It is then the "tab" that carries the audio.
- `/search?q=` finds messages with all of these words, in every chat or with `threadId=` in one.
- `/messages` takes `limit=` (up to 200), and `ids=` for only these messages: what `dar-desktop` needs
  for the [copy for reading offline](chat-copy.md).

Apps never talk to WhatsApp or Discord. Without Dar they can't send, and nothing is sent later.

## Discord (text)

- **Sign-in:** Link an account → Discord shows the terms notice and Discord's QR code
  (remote auth v2: an RSA key made for the sign-in; the phone approves; the token arrives
  encrypted to that key). Dar never sees the password. The token lives in the encrypted
  key store; Sign out ends the session on Discord and deletes it.
- **Servers:** the sidebar lists Direct messages, then servers (in Discord's order) that
  open to their channels by category, text before voice. Only channels the account can
  view (roles and overwrites computed in the bridge) are kept; channels and servers it
  loses go with their messages. Unread channels are bold; mentions show as counts; muted
  ones are dimmed. A channel takes the list sheet's place.
- **Messages:** flat rows with replies, up to ten attachments (several photos make a grid; sent
  files stay together in one message), stickers, embeds, polls, forwarded messages, custom emoji,
  mentions of people, roles and channels by name (`@` and `#` while writing), GIF search, reactions as counts (several per person,
  each toggled), edits without a time limit and deletions. Sent messages are stored first
  under a nonce that Discord recognises when the message is sent again; the copy moves to
  Discord's ID whichever of the answer and the gateway arrives first. Opening a channel
  fetches what was said while Dar was away; "Load earlier messages from Discord" fetches
  50 more at a time. Reading in Dar sends a read mark; reading elsewhere clears it here.
- **Other:** New message opens a DM with a friend. Mute syncs to Discord (per channel or
  DM); pin and archive are WhatsApp's. Attachment links Discord has expired are refreshed.

## Discord (voice)

- **Who is where:** people in each voice channel show under it in the tree (muted and
  deafened marked, a green ring while they speak). Opening a voice channel shows the call
  view: who is in it and Join voice (optionally muted).
- **In a call:** the dock at the bottom of the sidebar (under the list on a phone) shows the
  channel, mute, deafen and leave while you keep reading and writing; the call view shows a
  tile per person. An end-to-end encrypted call shows a lock; it opens the 30-digit call
  code to compare with others. Unmuting also undeafens, as in Discord. A blocked microphone
  still lets you listen. Stage channels are not supported.
- **One tab carries the audio:** the tab that joined sends the microphone and plays the
  call; others show "Use this tab". A call nobody hears for 15 seconds (the tab closed or
  left Chat) is left, as when Discord's app closes.
- **How:** the bridge joins through the gateway (voice state), opens the voice gateway (v8),
  finds its address over UDP, and sends and receives Opus in RTP with transport encryption
  (`aead_aes256_gcm_rtpsize`, else XChaCha20) and DAVE (`bridge/discord_voice.go`). Audio is
  held while DAVE agrees keys; a dropped voice connection reconnects up to five times. The
  browser encodes and decodes Opus with WebCodecs; the microphone runs in an AudioWorklet
  (`mic-worklet.js`) and sends only while you speak (a level threshold plus
  300 ms). Between them, `/api/v1/chat/live?accountId=` is a WebSocket (`runtime/src/chat/live.rs`)
  carrying voice states and the call as JSON and audio as
  binary; it needs the session cookie and Dar's Origin, or an app password that sends, and is
  checked again every minute. Microphone frames reach the bridge as one-way messages (no answer).

## Calls

- **Discord:** the phone button of a direct message or a group of them calls (`/voice/join` with
  `start`); if a call goes on already, its bar at the top of the conversation joins it. Audio, mute,
  the call code and "Use this tab" are those of voice channels (`bridge/calls.go`).
- **WhatsApp:** a call shows who it is and can be declined. It is answered on the phone, because
  whatsmeow carries no call audio. One that was missed is a message in the chat.
- **Ringing:** every open page and app hears `ring` with `on`, `id`, `accountId`, `threadId`, `sender`,
  `name`, `place`, `video` and `canAnswer`, also when it connects while something rings. It ends when the
  call is answered or declined anywhere (`POST /calls/decline` with `accountId` and `id`), when the
  caller gives up, or after 75 seconds (`runtime/src/chat/calls.rs`). Web Push tells about it when no
  page is in front; the push service drops it after the same 75 seconds.

- **Cameras and shared screens on Discord:** a button on whoever has one shows it, at most four at a
  time (`POST /voice/watch` with `accountId`, `userId`, `screen` and `on`); the call says what is
  shown in `watching`. The voice server sends only what is watched, as H.264, the one format Dar asks
  for. The bridge (`bridge/discord_video.go`) puts the packets in order, asks again for lost ones,
  joins them into pictures and decrypts those. When something is missing, it asks for a complete
  picture and sends nothing before it. A shared screen has a voice server and an encryption group of
  its own. The browser decodes with WebCodecs (`voice/watch.rs`). Dar can't send video.
- **Binary frames of `/live?accountId=`:** a kind, the user's ID in eight bytes, then the content.
  Kind 1 is someone's voice and 2 the sound of their screen, both Opus; 3 is a camera and 4 a screen,
  with one more byte that is 1 for a complete picture. To Dar, 2 and a packet is the microphone.
  Asking again for something that is watched brings a complete picture.

## How it is built

- **Bridge:** `bridge/` is one Go binary (`dar-chat-bridge`, built by
  `nix/chat-bridge.nix`, or by `scripts/dev.mjs` when Go is available). The runtime
  (`runtime/chat`) starts it with a minimal environment and speaks newline-delimited
  JSON over stdio (no port), restarts it with backoff and reconnects linked accounts.
- **Keys:** `bridge/store.go` implements whatsmeow's stores on a key-value layer
  (`bridge/kv.go`): keys used constantly are loaded at start, bulky ones (message
  secrets, app state MACs, event buffers, retry copies) are read on demand, and
  whatsmeow's decryption transaction is one atomic write. The runtime encrypts each
  value with the identity keyring (`keyringBox`, bound to its account and key) into
  the service-only `chat_keys` table; expiring keys are purged hourly.
- **Data:** `module/src/chat.ts` keeps accounts, chats and messages in private tables
  with newest-first range keys. Attachments are `chat_media` rows; their blob IDs keep the blobs
  through maintenance and put them in backups. The bridge keeps each attachment's download
  keys in its encrypted store and decrypts into `<root>/chat-downloads`. The first file of a message
  has the message's ID, the next ones `#1`, `#2` and so on. Files to send are prepared in
  `chat-downloads/<uuid>.out`, the only place the bridge reads them from, and removed afterwards. Incoming messages are stored before whatsmeow
  acknowledges them, so a failed write means WhatsApp delivers again.
- **Privacy:** WhatsApp is end-to-end encrypted, but Dar is a linked device, so the
  server stores messages decrypted, like the rest of Dar's data. Account deletion
  removes Chat data. Backups (v12) include accounts, chats, messages and downloaded
  attachments but not keys: a restored account is unlinked and links again, so two
  servers never share a WhatsApp device.

## Limits

- 10 accounts per person, 500,000 stored messages per account, 64 KiB per message.
- Attachments do not count toward Files quotas (a copy saved to Files does).
  View-once media is not downloaded. Passkey-protected WhatsApp accounts cannot link yet.
- A chat known first by its LID and later by its phone number may appear twice.
- A failed message says why. Lottie stickers of Discord show their name.
- Discord: messages up to 4,000 characters; no stage channels. Cameras and screens can
  be watched, not shared. Behaviour against Discord itself is verified by hand (tests use local fakes).

## Phases

1. Done: bridge, key store, link/unlink, text in and out, history, account tabs.
2. Done: attachments into blobs, download, Save to Files, backups.
3. Done: reactions, edits and deletions from Dar, chat info, mute/pin/archive, older
   history on demand.
4. Done: Dar contacts name chats (read-only towards WhatsApp); chat names and message text
   in the shared search (newest first, up to three messages per chat, 40,000 messages per
   search), and a result opens the chat at its message.
5. Done: Discord text through the person's own account (above).
6. Done: Discord voice in server voice channels (dock, call view, DAVE, browser audio over
   the live socket).
7. Done: sending files; mentions, polls, places, contacts, stickers, GIFs, forwarding and stars.
8. Done: pictures, online and typing, notifications, loading only what changed.
9. Done: app passwords for Chat, for apps on a PC.
10. Done: a [copy on a PC](chat-copy.md) for reading offline.
11. Done: groups, status, disappearing messages, blocking; threads, forums, members and friends.
12. Done: calls in Discord's direct messages, also in apps on a PC; who calls on WhatsApp; watching
    cameras and shared screens on Discord.

Verify with `nix develop -c cargo xtask verify --only chat` (Go tests with local fake
Discord servers, a fake bridge for the integration and browser tests; never a real
WhatsApp or Discord account). Link a real phone or Discord account by hand to check
pairing and sign-in.
