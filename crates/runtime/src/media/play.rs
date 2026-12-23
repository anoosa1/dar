//! The cheapest way to play a video in the browser that asks: the file as it is, the same picture
//! in another container, or a conversion.

use serde_json::{Value, json};

use super::stream::{HEIGHTS, Picture, Variant, audio_copies};

/// What the browser said it can play.
pub struct Browser {
    pub video: Vec<String>,
    pub audio: Vec<String>,
    pub containers: Vec<String>,
    pub hdr: bool,
}

impl Browser {
    pub fn read(value: &Value) -> Self {
        let list = |key: &str| {
            value[key]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .take(40)
                .map(str::to_owned)
                .collect()
        };
        Self {
            video: list("video"),
            audio: list("audio"),
            containers: list("containers"),
            hdr: value["hdr"] == true,
        }
    }

    fn plays(&self, video: &Value) -> bool {
        let codec = video["codec"].as_str().unwrap_or_default();
        let bits = video["bits"].as_u64().unwrap_or(8);
        if video["chroma"].as_u64().unwrap_or(420) != 420
            || video["dvOnly"] == true
            || video["hdr"].as_str().is_some_and(|h| !h.is_empty()) && !self.hdr
        {
            return false;
        }
        let name = if bits > 8 {
            format!("{codec}{bits}")
        } else {
            codec.to_owned()
        };
        self.video.contains(&name)
    }
}

pub enum Route {
    File(&'static str),
    Stream(Variant),
}

pub struct Wish {
    /// The audio stream wanted, or the file's own choice.
    pub audio: Option<u32>,
    /// At most this high; `None` for the original.
    pub height: Option<u32>,
    pub burn: Option<u32>,
}

fn stream<'a>(facts: &'a Value, kind: &str, index: u32) -> Option<&'a Value> {
    facts[kind].as_array()?.iter().find(|s| s["index"] == index)
}

/// The audio stream that plays when nobody chose: the file's default, or its first.
pub fn default_audio(facts: &Value) -> Option<u32> {
    let list = facts["audio"].as_array()?;
    let chosen = list
        .iter()
        .find(|a| a["default"] == true)
        .or(list.first())?;
    Some(chosen["index"].as_u64()? as u32)
}

/// The largest conversion offered. The processor cannot keep up with 4K.
pub fn tallest(facts: &Value, gpu: bool) -> u32 {
    let height = facts["height"].as_f64().unwrap_or(0.0) as u32;
    let most = if gpu { 2160 } else { 1080 };
    // The named size at or just above the picture's own.
    HEIGHTS
        .iter()
        .rev()
        .map(|h| h.0)
        .find(|h| *h >= height.min(most))
        .unwrap_or(most)
        .min(most)
}

pub fn choose(facts: &Value, browser: &Browser, wish: &Wish, gpu: bool, seekable: bool) -> Route {
    let video = &facts["video"];
    let audio = wish.audio.or_else(|| default_audio(facts));
    let codec = audio
        .and_then(|i| stream(facts, "audio", i))
        .and_then(|a| a["codec"].as_str())
        .unwrap_or_default();
    let sound = audio.is_none() || browser.audio.iter().any(|a| a == codec);
    let own = facts["height"].as_f64().unwrap_or(0.0);
    let smaller = wish.height.is_some_and(|h| f64::from(h) < own);
    let picture = browser.plays(video) && !smaller && wish.burn.is_none();
    // Browsers play a file's default track; another one has to be put into a stream.
    let usual = audio == default_audio(facts);
    let container = facts["container"].as_str().unwrap_or_default();
    let kind = match container {
        "mp4" | "mov" => Some("mp4"),
        "webm" => Some("webm"),
        "matroska" => Some("matroska"),
        _ => None,
    };
    if let Some(kind) = kind
        && picture
        && sound
        && usual
        && browser.containers.iter().any(|c| c == kind)
    {
        return Route::File(match kind {
            "webm" => "video/webm",
            "matroska" => "video/x-matroska",
            _ => "video/mp4",
        });
    }
    let copy = sound && audio_copies(codec);
    let in_mp4 =
        ["h264", "hevc", "av1", "vp9"].contains(&video["codec"].as_str().unwrap_or_default());
    if picture && in_mp4 && seekable {
        return Route::Stream(Variant {
            picture: Picture::Copy,
            audio: audio.map(|a| (a, copy)),
            burn: None,
        });
    }
    let most = tallest(facts, gpu);
    let height = wish.height.unwrap_or(most).min(most);
    let height = HEIGHTS
        .iter()
        .map(|h| h.0)
        .find(|h| *h <= height)
        .unwrap_or(360);
    Route::Stream(Variant {
        picture: Picture::Height(height),
        audio: audio.map(|a| (a, copy)),
        burn: wish.burn,
    })
}

/// The type a file is sent as.
pub fn mime(facts: &Value, name: &str) -> &'static str {
    match facts["container"].as_str().unwrap_or_default() {
        "mp4" if facts["video"].is_null() => "audio/mp4",
        "mp4" | "mov" => "video/mp4",
        "webm" => "video/webm",
        "matroska" => "video/x-matroska",
        "mpegts" => "video/mp2t",
        "mp3" => "audio/mpeg",
        "flac" => "audio/flac",
        "ogg" if name.ends_with(".ogv") => "video/ogg",
        "ogg" => "audio/ogg",
        "wav" => "audio/wav",
        "aac" => "audio/aac",
        _ => "application/octet-stream",
    }
}

/// The quality menu: the original, then every smaller conversion.
pub fn qualities(facts: &Value, gpu: bool) -> Value {
    let own = facts["height"].as_f64().unwrap_or(0.0) as u32;
    let most = tallest(facts, gpu);
    let mut list = vec![json!({ "id": "original", "label": "Original", "height": own })];
    list.extend(HEIGHTS.iter().filter(|h| h.0 <= most && (h.0 < own || own == 0)).map(|(h, rate)| {
        json!({ "id": h.to_string(), "label": format!("{h}p"), "height": h, "bitrate": rate * 1000 })
    }));
    json!(list)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chrome() -> Browser {
        Browser::read(
            &json!({ "video": ["h264", "vp9", "av1"], "audio": ["aac", "mp3", "opus", "flac", "vorbis"], "containers": ["mp4", "webm"], "hdr": false }),
        )
    }

    fn file(container: &str, video: Value, audio: &str, height: u32) -> Value {
        json!({ "container": container, "height": height, "video": video,
            "audio": [{ "index": 1, "codec": audio }, { "index": 2, "codec": "aac" }] })
    }

    fn route(facts: &Value, wish: Wish, gpu: bool, seekable: bool) -> String {
        match choose(facts, &chrome(), &wish, gpu, seekable) {
            Route::File(t) => t.into(),
            Route::Stream(v) => v.to_string(),
        }
    }

    const NONE: Wish = Wish {
        audio: None,
        height: None,
        burn: None,
    };

    #[test]
    fn takes_the_cheapest_route() {
        let h264 = json!({ "codec": "h264", "bits": 8, "chroma": 420, "hdr": "" });
        let hevc = json!({ "codec": "hevc", "bits": 10, "chroma": 420, "hdr": "hdr10" });
        for (facts, wish, gpu, seekable, expected) in [
            (
                file("mp4", h264.clone(), "aac", 1080),
                NONE,
                false,
                true,
                "video/mp4",
            ),
            (
                file("webm", json!({ "codec": "vp9", "bits": 8 }), "opus", 720),
                NONE,
                false,
                true,
                "video/webm",
            ),
            (
                file("matroska", h264.clone(), "aac", 1080),
                NONE,
                false,
                true,
                "copy-a1c-n",
            ),
            (
                file("matroska", h264.clone(), "eac3", 1080),
                NONE,
                false,
                true,
                "copy-a1-n",
            ),
            // Another audio track, or a smaller picture.
            (
                file("mp4", h264.clone(), "aac", 1080),
                Wish {
                    audio: Some(2),
                    ..NONE
                },
                false,
                true,
                "copy-a2c-n",
            ),
            (
                file("mp4", h264.clone(), "aac", 1080),
                Wish {
                    height: Some(480),
                    ..NONE
                },
                false,
                true,
                "480-a1c-n",
            ),
            (
                file("mp4", h264.clone(), "aac", 800),
                Wish {
                    height: Some(1080),
                    ..NONE
                },
                false,
                true,
                "video/mp4",
            ),
            // Subtitles in the picture, or no way to seek without converting.
            (
                file("mp4", h264.clone(), "aac", 1080),
                Wish {
                    burn: Some(5),
                    ..NONE
                },
                false,
                true,
                "1080-a1c-b5",
            ),
            (
                file("mpegts", h264.clone(), "ac3", 720),
                NONE,
                false,
                false,
                "720-a1-n",
            ),
            // 4K HDR: 1080p on the processor, 4K on a render device.
            (
                file("matroska", hevc.clone(), "truehd", 2160),
                NONE,
                false,
                true,
                "1080-a1-n",
            ),
            (
                file("matroska", hevc.clone(), "truehd", 2160),
                NONE,
                true,
                true,
                "2160-a1-n",
            ),
            (
                file("avi", json!({ "codec": "mpeg4", "bits": 8 }), "mp3", 352),
                NONE,
                false,
                true,
                "360-a1c-n",
            ),
        ] {
            assert_eq!(route(&facts, wish, gpu, seekable), expected);
        }
        let safari = Browser::read(
            &json!({ "video": ["h264", "hevc", "hevc10"], "audio": ["aac"], "containers": ["mp4"], "hdr": true }),
        );
        let facts = file("matroska", hevc, "eac3", 2160);
        assert!(
            matches!(choose(&facts, &safari, &NONE, false, true), Route::Stream(v) if v.picture == Picture::Copy)
        );
        assert_eq!(qualities(&facts, false).as_array().unwrap().len(), 5);
        assert_eq!(
            qualities(&file("mp4", h264, "aac", 720), false)
                .as_array()
                .unwrap()
                .iter()
                .map(|q| q["id"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>(),
            ["original", "480", "360"]
        );
    }
}
