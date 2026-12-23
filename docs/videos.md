# Videos

Optional built-in app at `/videos` for movies, series and home videos (administrators can turn it off in
Administration → Apps; data is kept). Layout follows [mock B](spacetimedb/videos-mocks.html) (December 23,
2026). The [Audio](audio.md) app shares its server code. Requests are in the [API](media-api.md).

## Adding videos

Put files in these folders in Files, or choose others in Videos settings:

| Folder | Names Dar understands |
| --- | --- |
| `videos/movies` | `Name (2019)/Name (2019).mkv`, or the file alone. Several files of one movie become versions |
| `videos/series` | `Name (2016)/Season 01/Name S01E02 Title.mkv`; also `1x02`, dates, and `Season 00` for specials |
| `videos/home` | Any. Its folders are shown as they are |

- A `.nfo` file (Kodi's format) wins over the name, and the online lookup fills in what is missing.
- `poster.jpg`, `fanart.jpg`, `Name.srt` and `Name.en.vtt` (also `.ass`) next to a video are used.
- Extras, trailers and samples are left out. What Dar cannot identify is listed under Unmatched, for **Fix
  match** to correct. Dar keeps fields that a person edited.
- A folder that another account shares with you appears as a library you can only read. Your progress,
  watchlist and collections stay yours. Nothing from the Locked folder is shown.
- Photos leaves these folders out, so movies do not reach the timeline or the Immich app.

## Playing

The browser says what it can play, and Dar picks the first that works:

1. **The file as it is.**
2. **Repackaged:** the same picture in a form browsers take. Sound is converted if needed.
3. **Converted** to H.264 and AAC, up to the chosen quality. HDR becomes SDR.

The last two make 6-second HLS segments while you watch. Safari and recent Chrome play them directly,
other browsers through Media Source Extensions (`crates/client/src/player`). Every segment request
checks access again, so taking a share back stops the video.

- Text subtitles are shown over the video. Image subtitles (Blu-ray, DVD) have to be drawn into the
  picture, which converts the video. The menu says so.
- **Skip intro** and **Next episode** come from chapter names, else from sound that nearby episodes of a season
  share. Dar works this out the first time an episode plays.
- Progress saves every 10 seconds. Past 90% counts as watched.

A conversion stops a minute after the player leaves. The defaults allow two at once on the server and one
per account. Without a GPU, Dar converts up to 1080p.

## Setup (NixOS)

```nix
services.dar.media = {
  cacheGigabytes = 50;                    # default 10
  conversions = 3;                        # default 2
  gpu = "/dev/dri/renderD128";            # AMD or Intel; "nvidia" for NVENC. Default: none
  tmdbKeyFile = "/run/secrets/tmdb";      # posters and descriptions. Default: off
};
```

Outside NixOS: `DAR_MEDIA_CACHE_GB`, `DAR_MEDIA_CONVERSIONS`, `DAR_MEDIA_GPU`, `DAR_MEDIA_TMDB_KEY_FILE`.

- **TMDB:** get a key at [themoviedb.org](https://www.themoviedb.org/settings/api). Names and years of your
  movies and series go to TMDB, from the server and not from browsers. TMDB allows
  [non-commercial use](https://www.themoviedb.org/api-terms-of-use) only. Dar renews or drops its data within
  six months, shows the notice TMDB asks for, and does not give its text to Agent.
- **GPU:** gives the service that one device and nothing else.
- **`media-cache/`** under the state directory holds segments, pictures and previews. It is not backed up
  and can be deleted. The oldest go first at the size limit.

## Limits

- No DRM, live TV, watch-together or TV apps, and no Jellyfin-compatible API.
- GPU conversion has not been tried on real AMD or Intel hardware, nor playback on a real iPhone.
- In the native client (`ui/`), playing a video opens it in the browser.
