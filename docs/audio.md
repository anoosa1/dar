# Audio

Optional built-in app at `/audio` for music, audiobooks, recordings and podcast files (administrators can
turn it off in Administration → Apps; data is kept). Layout follows [mock A](spacetimedb/audio-mocks.html)
(December 23, 2026). The [Videos](videos.md) app shares its server code. Requests are in the
[API](media-api.md).

## Adding audio

Put files in these folders in Files, or choose others in Audio settings:

| Folder | How it is sorted |
| --- | --- |
| `audio/music` | Tags, else `Artist/Album/01 Title.flac` |
| `audio/audiobooks` | One folder per book, or one `.m4b` with chapters |
| `audio/recordings` | By folder and date |
| `audio/podcasts` | One folder per podcast. News keeps its own subscriptions |

- `cover.jpg` or `folder.jpg` is used where the files have no picture. `.lrc` files and lyrics inside files
  are shown in time with the music. Dar does not look lyrics up online.
- **Edit tags** changes Dar's library only. **Write to file** puts the tags into the file as a new version,
  which counts toward your quota (MP3, FLAC, Ogg, Opus and M4A).
- Folders that other accounts share appear as libraries you can only read. Play counts and playlists are
  your own.

## Playing

The playback bar sits below the sheets in every app while something is loaded, and is owned by `AppFrame`,
so moving between apps does not stop it. The queue and position survive a reload. Media keys and the lock
screen work. Starting a video, a News episode or a voice note pauses the music.

Browsers play MP3, AAC, FLAC, Opus, Vorbis and WAV as they are. Other formats are converted once and kept in
`media-cache/`. Volume can be evened out per track or album from ReplayGain tags (Audio settings).

## Music apps

Apps that speak [OpenSubsonic](https://opensubsonic.github.io/) can play your library:

1. In Settings → Account → App passwords, create one with **Audio**.
2. In the music app, enter Dar's address, your Dar username and that password.
3. If the app has the choice, turn on "legacy", "plain text" or "API key" sign-in.

Dar keeps no readable password, so it refuses the protocol's token sign-in (`t` and `s`) with error 41. An
app that offers nothing else does not work. The older sign-in puts the password **in the address of every
request**. Use HTTPS, and keep `/rest/` out of access logs: the nginx that Dar configures does; do the same on
your own proxy. An Audio app password opens nothing but the Audio app, and can be revoked by itself.

Favorites are the playlist named Favorites. Rating, sharing, radio and jukebox are not supported.

## Covers and albums online

```nix
services.dar.media.musicbrainzContact = "admin@example.com";   # default: off
```

(`DAR_MEDIA_MUSICBRAINZ_CONTACT` elsewhere.) Album and artist names go to
[MusicBrainz](https://musicbrainz.org/doc/MusicBrainz_API/Rate_Limiting), which asks for a contact address in each
request, and covers come from the [Cover Art Archive](https://coverartarchive.org/). At one request a second for
the whole server, a large library takes hours. Covers belong to their copyright owners; Dar shows them only to
people who can see the album.

## Limits

- No phone music app has been tried yet, only the protocol itself.
- In the native client (`ui/`), playing opens Audio in the browser.
