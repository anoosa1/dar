# Videos and Audio API

`/api/v1/videos/*` and `/api/v1/audio/*` for the browser client. `{app}` stands for either. Changes
need the `x-csrf-token` header (`api::send` in the client). Lists take `offset` and `limit` (default
100, at most 500) and answer `{ total, offset, items }`. A disabled app, a missing file and a file
the viewer may not see all answer 404. Errors have Dar's usual shape, `{ error: { code, message } }`.

## Shapes

An **item** is one file:

```json
{ "id": "…", "section": "series", "titleId": "…", "title": "Arrivals", "artist": "", "album": "",
  "genre": "", "year": 2016, "season": 1, "number": 1, "duration": 12, "width": 320, "height": 180,
  "container": "mp4", "video": "h264", "audio": "aac", "matched": "nfo", "error": "",
  "folder": "The Cartographers (2016)/Season 01", "addedAt": 1798045063648, "shared": false, "revision": 1,
  "state": { "position": 21.5, "duration": 40, "finished": false, "plays": 0, "playedAt": 1798045063648 },
  "art": "/api/v1/videos/items/…/art?v=…" }
```

- Sections: `movies`, `series`, `home` (Videos); `music`, `audiobooks`, `recordings`, `podcasts` (Audio).
- `library` is the account it is shared from, and empty for your own.
- `season` and `number` are season and episode, or disc and track. 0 means unknown; season 0 with an
  episode number is Specials.
- `matched`: `manual`, `online`, `nfo`, `tags`, `name`, or empty when Dar could not tell what it is.
- `error: "unreadable"`: listed, but not playable. `state` is the viewer's own, or `null`.

A **title** groups files: `kind` is `movie`, `series`, `album`, `audiobook` or `podcast`.

```json
{ "id": "…", "kind": "movie", "name": "Tidewater", "artist": "", "year": 2019, "genres": ["Drama"],
  "items": 1, "duration": 6480, "addedAt": 1798045063658, "matched": "nfo", "shared": false, "revision": 2,
  "art": "/api/v1/videos/titles/…/art?v=2", "backdrop": "/api/v1/videos/titles/…/backdrop?v=2",
  "watched": false, "state": null, "height": 1080, "fileId": "…" }
```

- `backdrop` is absent without one. `state`, `height` and `fileId` (the file to play) are for movies.
  Other kinds have `finished` (files done); series also have `seasons` (a count).
- Pictures take `size=small` (200px wide) or `size=large` (1600px); without it 480px. Add it with `&`.
  They answer 404 where there is no picture (audio): draw a placeholder.

## Reading

| Request | Answer |
| --- | --- |
| `GET {app}/overview` | `files`, `counts` by section, `titles` by kind, `unmatched`, `folders` `[{ section, path, id, preference }]` (`id` is empty while the folder does not exist), `libraries` shared with the viewer `[{ id, name, sections }]`, `lists`, `indexing`, `recent` (titles), `continue` and `next` (`[{ item, title? }]`), `online` (`{ video, music }`: whether the instance looks things up) |
| `GET {app}/titles?kind=` | Titles, plus `genres` (`{ name: count }`). Also `library`, `query`, `genre`, `filter` (`watched`, `unwatched`, `unmatched`), `sort` (`name`, `added`, `year`, `artist`, `played`) |
| `GET {app}/titles/{id}` | A title with `overview`, `tagline`, `director`, `studio`, `certification`, `rating`, `released`, `cast` `[{ name, role }]`, `narrator`, `seasonInfo`, `locked` (edited fields), `lists` (IDs of the viewer's lists with it) where known, and `files`: items with `name` (file name), `size`, `edition`, `hdr`, `overview`, `released`, `numberEnd` |
| `GET {app}/titles/{id}/seasons/{n}` | A season's poster, or the series' |
| `GET {app}/files?section=` | Items of a section without titles (`home`, `recordings`), plus `folders` (`{ path: count }`). Also `folder`, `query`, `sort` (`name`, `added`, `modified`), `filter=unmatched`, `library` |
| `GET {app}/items/{id}` | An item with `name`, `size`, `path` (in Files), `parentId`, `facts`, `identity`, `edited`, `parent` (its title), `previous` and `next` (items) |
| `GET {app}/lists` | `lists`: `[{ id, kind, name, description, count, updatedAt, revision }]`. Kinds: `watchlist` (one), `collection` (Videos), `playlist` (Audio) |
| `GET {app}/lists/{id}` | The list with `duration` and `items`: titles (Videos) or items (Audio), each with a `rowId` |
| `GET audio/tracks` | Music items. `query`, `genre`, `sort` (`name`, `artist`, `album`, `added`, `duration`, `plays`), `filter=unmatched`, `library` |
| `GET audio/artists` | `[{ name, albums, tracks, art }]`. `query`, `library` |
| `GET audio/artist?name=` | `name`, `albums` (titles), `appearsOn` (items) |
| `GET audio/genres` | `genres`: `[{ name, tracks, duration }]` |
| `GET audio/mixes` | `mixes`: `[{ id, name, tracks, duration, art: [up to 4] }]` |
| `GET audio/items/{id}/lyrics` | `{ synced, lines: [{ time, text }] }`; `time` is `null` in plain lyrics; no lines without lyrics |
| `POST audio/tags` `{ ids }` | `{ tags, edited }`; a tag is `null` where the files differ |
| `GET videos/search?kind=&query=&year=` | Online answers for Fix match: `{ items: [{ name, year, overview, art, info }] }`; send `info` back as it came |

`facts` holds `container`, `duration`, `bitrate`, `width`, `height`, `video` (`codec`, `profile`,
`bits`, `fps`, `hdr`, …), `audio` and `subtitles` (streams), `chapters` (`[{ start, end, title }]`).

## Playing

The client's `player` module does all of this: `Player` for sound, `Plan` and `VideoSource` for video.

- `GET audio/items/{id}/sound`: the file, with ranges. With `aac=1`, or for a format no browser
  plays, AAC made from it; 202 while it is being made.
- `GET audio/queue?source=` (or `POST`): `{ items }` in play order. Sources: `title:<id>`, `list:<id>`,
  `mix:<id>`, `artist:<name>`, `genre:<name>`, `tracks`, or `files` with `ids`.
- `POST videos/items/{id}/play` `{ browser, audio?, quality?, subtitle?, burn?, playback? }` answers how
  to play it: `mode` (`direct`, `remux`, `transcode`), `type` (`file`, `hls`), `url`, `base`, `segments`,
  `playback`, `duration`, `audio`, `audioIndex`, `subtitles`, `qualities`, `chapters`,
  `previews`. Ask again, with the same `playback`, for another audio track, quality or burned-in subtitle.
- `GET videos/items/{id}/markers`: `{ markers: [{ kind: "intro" | "credits", start, end }] }`, 202 while the
  server compares the sound with other episodes of the season. Ask once playback has started
  (`player::video::markers` waits for the answer).
- A text subtitle's `url` is WebVTT, 202 while it is being read. An image subtitle has `url: null`: it
  shows only when asked for with `subtitle` and `burn: true`, which converts the video.
- `GET videos/items/{id}/previews`: `{ step, width, height, columns, rows, count, sheets }`, 202 while
  they are made. Picture *n* (every `step` seconds) is in `previews/{n / (columns × rows)}.jpg`, left to
  right, then down. `sheets: 0` for short videos.
- `POST videos/playback/{playback}/stop` ends a conversion. It also ends by itself soon after the
  player stops asking.
- 503 `mediaBusy`: the server is converting as much as it may.
- `PUT {app}/items/{id}/state` `{ position, duration, startedAt, device }`: sent every 10 seconds and on
  pause, seek and page hide. Past 90% counts as finished.

## Changing

| Request | Does |
| --- | --- |
| `POST {app}/watched` `{ ids }` or `{ titleId, season? }`, and `watched` | Marks as watched or not |
| `POST videos/watchlist` `{ titleId, listed }` | Adds to the watchlist, or takes out |
| `POST {app}/lists` `{ name, description?, ids? }` | New collection or playlist; answers the list |
| `PUT {app}/lists/{id}` `{ name, description, revision }`, `DELETE` `{ revision }` | 409 when it changed meanwhile |
| `POST {app}/lists/{id}/add` `{ ids }`, `/remove` `{ rowIds }`, `/move` `{ rowId, before }` | Title IDs in Videos, file IDs in Audio; `before: null` moves to the end |
| `PATCH {app}/titles/{id}` `{ revision, fields, unlock? }` | Edits `name`, `year`, `overview`, `tagline`, `genres`, `director`, `studio`, `certification`, `released`, `narrator`, `publisher`, `poster`, `backdrop` (the last two: an image's file ID). An edited field stays as it is; `unlock` lists fields to give back. Owner only (403) |
| `POST videos/identify` `{ ids }` or `{ titleId }`, and `kind`, `name`, `year?`, `season?`, `number?`, `title?`, `info?` | Fix match. `kind` is `movie` or `series` |
| `PATCH audio/tags` `{ ids, tags }` | Corrects `title`, `artist`, `albumArtist`, `album`, `genre`, `year`, `disc`, `number` in Dar |
| `POST audio/items/{id}/writeTags` `{}` | Writes the corrected tags into the file, as a new version in Files. MP3, FLAC, Ogg, Opus and M4A; others answer 415 |
| `POST {app}/resetEdits` `{ ids }` | Drops the corrections |

Preferences (`/api/v1/pim/preferences`): the folder names in `overview.folders[].preference`,
`videosQuality` (`original`, `1080`, `720`, `480`, `360`), `videosSubtitles` (`off`, `forced`, `always`),
`videosSubtitleSize` (`sm`, `md`, `lg`), `videosAutoplay`, `videosIntros` (`button`, `skip`),
`audioLoudness` (`off`, `track`, `album`).

Addresses other parts of Dar link to: `/videos?title=<id>`, `/videos?play=<file>`, `/audio?title=<id>`,
`/audio?track=<file>`.
