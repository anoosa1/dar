# Videos and Audio: plan

Status: built (December 23, 2026). How it works now is in [Videos](videos.md) and [Audio](audio.md); this
page keeps the reasons. Two optional built-in apps:

- **Videos** (`/videos`): movies, series and other video, in the spirit of Jellyfin.
- **Audio** (`/audio`): music, audiobooks, recordings and other audio.

Selected mocks: B in [videos-mocks](spacetimedb/videos-mocks.html#B/home/dark/desktop) and A in
[audio-mocks](spacetimedb/audio-mocks.html#A/home/dark/desktop).

## Approach

Both follow Photos and Books: Files owns the bytes, quotas, versions, sharing and deleted files.
The apps add an index, metadata, playback state and lists. They share one backend (`media`),
because scanning, probing, artwork, playback state and streaming are the same work. They stay two
apps in the launcher, each with its own switch in Administration.

Reused as is:

| Need | Existing code |
| --- | --- |
| Access check for owner, grants and Locked folder | `service_download` |
| Byte ranges and ETags for direct play | `runtime/src/blobs.rs` |
| Probing, posters, conversion with progress and cancel | `runtime/src/photos/media.rs` |
| Bounded background scan with a cursor | `photos_worker` "scan" in `module/src/photos.rs` |
| State per account and file that survives renames | `book_states` in `module/src/books.rs` |
| Downloads that arrive in Files by themselves | Torrents publication |
| Safe outbound requests | `safe_fetch` in `runtime/src/net.rs` |

## Problems found in the current code

These need a change before or during the work:

1. **Movies would flood Photos.** Photos indexes every video in Files, so a movie library would
   appear in All photos and Videos, sync to phones through the Immich API and be SHA-1 hashed in
   full. Photos must skip the Videos folders. Existing rows are filtered, not deleted, so moving a
   file back keeps its favorite and albums.
2. **The current conversion cannot serve movies.** `make_video` converts the whole file before
   playback, one at a time, with a four-hour limit. That suits clips. Movies need segments made
   while playing, and seeking to a part that does not exist yet.
3. **The page policy blocks segmented playback.** `media-src 'self' https:` in `http.rs` has no
   `blob:`, which Media Source Extensions need. Adding it is a security policy change.
4. **The service cannot reach a GPU.** `PrivateDevices = true` in `nix/module.nix` hides
   `/dev/dri`. The packaged ffmpeg already has VAAPI, so this needs only an opt-in NixOS option.
5. **The memory limit covers ffmpeg.** With Agent on, the unit has `MemoryMax = 2G`, shared by
   Dar, the agent and every conversion. Conversions need their own limit and a higher unit limit.
6. **Players do not know about each other.** News, Chat voice notes and Files previews each own an
   audio element. Audio needs one coordinator so that starting one pauses the others.

## Library

- **Folders**, per account, changed in each app's settings: `videos/movies`, `videos/series`,
  `videos/home`, `audio/music`, `audio/audiobooks`, `audio/recordings`. Files elsewhere are ignored.
- **Shared folders** granted by another account appear as read-only libraries. Watched state,
  progress and lists belong to the viewer, so a household can share one library.
- **Identifying video**, in order: `.nfo` file, folder and file name (`Name (Year)`, `S01E02`,
  `1x02`, date-based episodes), then the online provider if enabled. An uncertain match goes to
  Unmatched and is never guessed silently. Fix match locks the fields a person edits.
- **Versions:** several files of one movie are one title with a version menu.
- **Audio** reads embedded tags, then folder names. Album artist, disc and track number, and
  compilations are respected. Audiobooks use chapters (M4B) or one file per chapter.
- **Sidecars:** `.srt`, `.vtt`, `.ass`, `.lrc`, `poster.jpg`, `fanart.jpg`, `cover.jpg`, `folder.jpg`.
- **Editing tags** saves in Dar. "Write to file" is a separate action, because each write makes a
  new Files version that counts toward the quota.

## Playback

The browser sends what it can decode, and the server picks the cheapest route:

1. **Direct play:** the original file with byte ranges.
2. **Remux:** compatible video in the wrong container. The video is copied, and audio is converted
   if needed.
3. **Transcode:** H.264 and AAC at the chosen quality, with HDR mapped to SDR.

Remux and transcode produce one format, fragmented MP4 segments with an HLS playlist. It is played
natively where the [browser supports HLS](https://caniuse.com/http-live-streaming) (Safari, iOS,
Chrome for Android, desktop Chrome from 142) and through Media Source Extensions elsewhere
(Firefox, older Chrome), in a small Rust controller instead of a new npm package.

- Every playlist and segment request repeats the access check, so revoking a grant stops playback.
- A session starts ffmpeg at the requested position, stays a bounded distance ahead, and stops
  after inactivity or when the page closes. Limits apply per account and per instance, with a clear
  "server is busy" state.
- Remuxed segments must start on keyframes. The keyframe list is read once in the background.
- Segments, posters, previews and converted audio live in `media-cache/`, keyed by blob ID, with a
  size limit and least-recently-used removal. The cache is not backed up.
- **Subtitles:** text formats become WebVTT. Image formats (PGS, VobSub) and styled ASS are burned
  in, which forces a transcode. The menu says so.
- **Audio** plays MP3, AAC, FLAC, Opus, Vorbis and WAV directly. ALAC, WMA, APE and others are
  converted once and cached.
- **Audio player:** owned by `AppFrame`, not by the lazily loaded Audio app, so it survives moving
  between apps. It uses the Media Session API for lock-screen and media keys. Queue and position
  survive a reload. Loudness uses ReplayGain tags.
- **Progress** saves every 10 seconds and on pause, seek and page hide. The most recent playback
  wins without a prompt, unlike Books. Past 90% counts as watched.

## Online metadata

Off by default. The runtime makes the requests, never the browser, and serves the artwork itself.

- **[TMDB](https://www.themoviedb.org/api-terms-of-use)** (movies, series): the operator supplies
  a key as a credential file. Non-commercial use only. Dar shows the TMDB logo and notice, and
  refreshes or drops stored TMDB data within six months. TMDB restricts use with AI systems, so
  its text is not offered to Agent.
- **[MusicBrainz](https://musicbrainz.org/doc/MusicBrainz_API/Rate_Limiting)** (music): no key,
  about one request per second for the whole instance, and a User-Agent with a contact address
  that the operator sets. A large library takes hours, so matching runs in the background. The
  [Cover Art Archive](https://musicbrainz.org/doc/Cover_Art_Archive/API) has no rate limit now. Covers
  belong to their copyright owners, so Dar shows them only inside the library.
- **[LRCLIB](https://lrclib.net/docs)** (lyrics): no key, but its API documentation states no
  licence for the lyrics. Embedded and `.lrc` lyrics come first; this is a separate decision.

## Data and API

New tables only. Names are permanent once released, so they are agreed in phase 1.

| Table | Holds |
| --- | --- |
| `media_items` | One row per file: owner, kind, facts, title, season/episode or disc/track, index version |
| `media_titles` | Movie, series, album, artist or audiobook: names, year, overview, cast, provider IDs, locked fields, revision |
| `media_states` | Per viewer and file: position, finished, play count, last played |
| `media_lists`, `media_list_items` | Watchlist, collections, playlists and their order |

- Procedures: `service_media` and `service_media_worker`. Listings are paged, because a music
  library can hold tens of thousands of tracks.
- HTTP: `/api/v1/videos/*` and `/api/v1/audio/*`. A disabled app answers 404.
- Backups gain format v17 with titles, states and lists.
- Registration: `shell.rs`, `lazy_apps.rs`, `app_settings.rs`, `installed.rs`, `optional_app` in
  `http.rs`, `global_search.rs`, `preferences.rs`, `root.rs`, `maintenance.rs` (cache names),
  `backup.rs`, `crates/desktop`, `nix/ui.nix`, `styles/order.txt` and the launcher tints.

## Phases

Each phase ends with `cargo xtask verify` passing and a check in a real browser.

| # | Result | Main work |
| --- | --- | --- |
| 0 | A direction is selected for each app (done) | Mocks and maintainer decisions |
| 1 | Both libraries are listed and searchable | Tables, scan, probing, names and tags, artwork, sidecars, Photos exclusion, app registration, backup v17, API contract with sample responses |
| 2 | Audio is usable every day | Global player, queue, playlists, audiobooks and recordings, lyrics, tag editing |
| 3 | Videos that browsers can play work | Home, catalog, details, seasons, player, text subtitles, progress, watchlist, collections |
| 4 | Every video plays | Segmented remux and transcode, quality menu, HDR, burned-in subtitles, scrub previews, limits, GPU option |
| 5 | Libraries look complete | Online metadata, Fix match search, cast, intro detection |
| 6 | Other players work | OpenSubsonic API for phone music apps, then `dar-ui` pages |

Audio comes before Videos because it needs no segmented streaming and proves the shared backend.
Phase 4 carries the most risk. It starts with a trial of seeking in remuxed and transcoded files
in Chromium, Firefox and a real iPhone before the player interface depends on it.

## Who does what

- **Gemini Neon, frontend:** the mocks, then `crates/client/src/videos/`, `audio/` and the shared
  `player/`, with their stylesheets.
- **Main agent, backend:** module, runtime, Nix, suites, shared registration files, API contract,
  and review of the frontend.
- The contract and sample responses land first, so both sides can work at once without editing the
  same files.

## Verification

- Suites: `media-library`, `media-stream`, `videos-browser`, `audio-browser`. Fixtures are short
  clips generated by ffmpeg, so no media enters Git.
- Cases that matter most: revoked grant during playback, Locked folder, another account's state,
  seek before a segment exists, ffmpeg killed mid-stream, cache eviction during playback, two
  devices, disabled app, restore from v16 and v17, a 50,000-track library, and Photos unchanged for
  camera videos.

## Maintainer decisions (December 23, 2026)

- **Videos: mock B** (cinema stage). Section tabs sit at the top of the main sheet, and the sidebar
  holds Files folders, collections and shared libraries. Home leads with the resume banner and
  Next up. Movies and series open as full pages. Fix match and settings stay in the right pane.
- **Audio: mock A** (bottom transport). `AppFrame` shows one playback bar below the sheets in every
  app, on desktop and phones, only while something is loaded. It takes its own row, so it covers
  no content, and a phone's `+` button moves up. It is not a navigation bar.
- **Online metadata: yes.** TMDB for video, MusicBrainz with Cover Art Archive for music. Off by
  default; an administrator turns it on.
- **GPU access: yes.** A NixOS option, off by default, exposes one render device to the service.
- **TV apps: no.** No Jellyfin-compatible API.

Two exceptions to the frame rules follow from this: the section tabs in Videos and the playback bar.

## Built on the request to implement the plan (December 23, 2026)

These were listed as separate decisions. The request covered the whole plan, and neither was confirmed by
name.

1. **`blob:` in `media-src`**, for playback in browsers without native HLS.
2. **OpenSubsonic API** with an Audio app-password scope. It accepts API keys and app passwords, and
   refuses token sign-in, which needs a password the server can read back.

**LRCLIB** (online lyrics) is not built: its licence question stands.

Not planned: TV apps, live TV and recording, DRM, podcast subscriptions (News has them),
watch-together, and downloading media from streaming services.
