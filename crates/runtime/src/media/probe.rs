//! Facts about a media file, read once with ffprobe.

use std::path::Path;

use serde_json::{Map, Value, json};

use super::identify::language_name;
use crate::photos::media::run_text;

/// Containers ffmpeg may open. Playlists and scripts, which name other files or addresses, are
/// not among them: a file is only ever itself.
pub const FORMATS: &str = "matroska,webm,mov,mp4,mpegts,mpeg,mpegvideo,m4v,avi,asf,flv,ogg,mp3,aac,flac,wav,w64,aiff,ape,wv,mpc,mpc8,tta,dsf,iff,amr,ac3,eac3,dts,dtshd,truehd,caf,h264,hevc,rm,nut,srt,ass,webvtt,image2,png_pipe,jpeg_pipe,webp_pipe,bmp_pipe,tiff_pipe,mjpeg";

/// The options every input starts with.
pub fn input(file: &Path) -> Vec<String> {
    [
        "-protocol_whitelist",
        "file,pipe",
        "-format_whitelist",
        FORMATS,
        "-i",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .chain([file.to_string_lossy().into_owned()])
    .collect()
}

fn text(v: &Value, key: &str) -> String {
    v[key].as_str().unwrap_or_default().to_owned()
}

/// ffprobe writes most numbers as text.
fn number(v: &Value) -> f64 {
    v.as_f64()
        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
        .filter(|f: &f64| f.is_finite())
        .unwrap_or(0.0)
}

fn rate(value: &str) -> f64 {
    match value.split_once('/') {
        Some((a, b)) => {
            let (a, b): (f64, f64) = (a.parse().unwrap_or(0.0), b.parse().unwrap_or(0.0));
            if b > 0.0 { a / b } else { 0.0 }
        }
        None => value.parse().unwrap_or(0.0),
    }
}

/// Tags with lower-case names; the file's own come before a stream's.
fn all_tags(probe: &Value, audio: Option<&Value>) -> Map<String, Value> {
    let mut out = Map::new();
    let sources = [Some(&probe["format"]["tags"]), audio.map(|a| &a["tags"])];
    for (k, v) in sources
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
        .flatten()
    {
        out.entry(k.to_lowercase()).or_insert_with(|| v.clone());
    }
    out
}

fn gain(tags: &Map<String, Value>, key: &str) -> Value {
    tags.get(key)
        .and_then(Value::as_str)
        .and_then(|v| {
            v.trim()
                .trim_end_matches(|c: char| c.is_alphabetic() || c == ' ')
                .parse::<f64>()
                .ok()
        })
        .filter(|g| (-60.0..=60.0).contains(g))
        .map_or(Value::Null, |g| json!(g))
}

pub struct Probe {
    pub facts: Value,
    pub tags: Map<String, Value>,
}

pub fn container(format: &str, name: &str) -> &'static str {
    let ext = name.rsplit('.').next().unwrap_or_default().to_lowercase();
    match format.split(',').next().unwrap_or_default() {
        "matroska" if ext == "webm" || ext == "weba" => "webm",
        "matroska" | "webm" => "matroska",
        "mov" => {
            if ext == "mov" {
                "mov"
            } else {
                "mp4"
            }
        }
        "mpegts" => "mpegts",
        "mpeg" | "mpegvideo" => "mpeg",
        "avi" => "avi",
        "asf" => "asf",
        "flv" => "flv",
        "ogg" => "ogg",
        "mp3" => "mp3",
        "aac" => "aac",
        "flac" => "flac",
        "wav" | "w64" => "wav",
        "aiff" => "aiff",
        "" => "",
        _ => "other",
    }
}

fn track_label(stream: &Value) -> (String, String) {
    let language = text(&stream["tags"], "language");
    let title = text(&stream["tags"], "title");
    let name = language_name(&language);
    let label = match (name.is_empty(), title.is_empty()) {
        (_, true) => name,
        (true, false) => title,
        (false, false) if title.to_lowercase().contains(&name.to_lowercase()) => title,
        (false, false) => format!("{name} · {title}"),
    };
    (language, label.chars().take(200).collect())
}

/// The facts of a parsed ffprobe answer. `None` when nothing in it can be played.
pub fn facts(probe: &Value, name: &str) -> Option<Probe> {
    let streams = probe["streams"].as_array()?;
    let of = |kind: &str| {
        streams
            .iter()
            .filter(move |s| s["codec_type"] == kind)
            .collect::<Vec<_>>()
    };
    let picture = |s: &&Value| s["disposition"]["attached_pic"] == 1;
    let videos = of("video");
    let art = videos.iter().any(|s| picture(s));
    let video = videos.iter().find(|s| !picture(s)).copied();
    let audios = of("audio");
    if video.is_none() && audios.is_empty() {
        return None;
    }
    let tags = all_tags(probe, audios.first().copied());
    let format = &probe["format"];
    let mut duration = number(&format["duration"]);
    if duration <= 0.0 {
        duration = streams
            .iter()
            .map(|s| number(&s["duration"]))
            .fold(0.0, f64::max);
    }
    let mut out = json!({
        "duration": (duration * 1000.0).round() / 1000.0,
        "startTime": number(&format["start_time"]),
        "container": container(&text(format, "format_name"), name),
        "bitrate": number(&format["bit_rate"]),
        "art": art,
    });
    if let Some(v) = video {
        let (mut width, mut height) = (number(&v["width"]), number(&v["height"]));
        let rotation = v["side_data_list"]
            .as_array()
            .into_iter()
            .flatten()
            .find_map(|s| s["rotation"].as_f64())
            .unwrap_or(0.0);
        if (rotation.abs() as i64) % 180 == 90 {
            std::mem::swap(&mut width, &mut height);
        }
        let side = |kind: &str| {
            v["side_data_list"]
                .as_array()
                .is_some_and(|l| l.iter().any(|s| text(s, "side_data_type").contains(kind)))
        };
        let pixels = text(v, "pix_fmt");
        let bits = if pixels.contains("12") {
            12
        } else if pixels.contains("10") {
            10
        } else {
            8
        };
        let hdr = match text(v, "color_transfer").as_str() {
            _ if side("DOVI") => "dv",
            "smpte2084" => "hdr10",
            "arib-std-b67" => "hlg",
            _ => "",
        };
        // Dolby Vision profile 5 has no picture other players understand.
        let dv_only = v["side_data_list"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|s| s["dv_profile"] == 5);
        out["width"] = json!(width);
        out["height"] = json!(height);
        out["video"] = json!({
            "index": v["index"], "codec": text(v, "codec_name"), "profile": text(v, "profile"),
            "level": number(&v["level"]), "bits": bits, "chroma": if pixels.contains("444") { 444 } else if pixels.contains("422") { 422 } else { 420 },
            "fps": (rate(&text(v, "avg_frame_rate")) * 1000.0).round() / 1000.0, "hdr": hdr, "dvOnly": dv_only,
            "interlaced": !["", "progressive", "unknown"].contains(&text(v, "field_order").as_str()),
            "rotated": rotation != 0.0,
        });
    }
    out["audio"] = audios
        .iter()
        .take(40)
        .map(|a| {
            let (language, label) = track_label(a);
            json!({
                "index": a["index"], "codec": text(a, "codec_name"), "profile": text(a, "profile"),
                "channels": number(&a["channels"]), "sampleRate": number(&a["sample_rate"]),
                "bits": number(&a["bits_per_raw_sample"]), "bitrate": number(&a["bit_rate"]),
                "language": language, "label": label, "default": a["disposition"]["default"] == 1,
            })
        })
        .collect();
    out["subtitles"] = of("subtitle")
        .iter()
        .take(80)
        .map(|s| {
            let (language, label) = track_label(s);
            let codec = text(s, "codec_name");
            let kind = match codec.as_str() {
                "subrip" | "webvtt" | "mov_text" | "text" | "ttml" => "text",
                "ass" | "ssa" => "styled",
                _ => "image",
            };
            json!({
                "index": s["index"], "codec": codec, "kind": kind, "language": language, "label": label,
                "forced": s["disposition"]["forced"] == 1, "default": s["disposition"]["default"] == 1,
            })
        })
        .collect();
    out["chapters"] = probe["chapters"]
        .as_array()
        .into_iter()
        .flatten()
        .take(500)
        .enumerate()
        .map(|(i, c)| {
            let title = text(&c["tags"], "title");
            json!({
                "start": number(&c["start_time"]), "end": number(&c["end_time"]),
                "title": if title.is_empty() { format!("Chapter {}", i + 1) } else { title.chars().take(200).collect() },
            })
        })
        .collect();
    if video.is_none() {
        out["gain"] = json!({
            "track": gain(&tags, "replaygain_track_gain"), "album": gain(&tags, "replaygain_album_gain"),
        });
        let lyrics = tags
            .iter()
            .find(|(k, _)| {
                k.starts_with("lyrics") || *k == "syncedlyrics" || *k == "unsyncedlyrics"
            })
            .and_then(|(_, v)| v.as_str())
            .unwrap_or_default();
        if !lyrics.trim().is_empty() {
            out["lyrics"] = json!(lyrics.chars().take(20_000).collect::<String>());
        }
    }
    Some(Probe { facts: out, tags })
}

/// Reads a file's facts, or `None` if ffprobe cannot open it as media.
pub async fn probe(file: &Path, name: &str) -> Option<Probe> {
    let mut args: Vec<String> = [
        "-v",
        "error",
        "-print_format",
        "json",
        "-show_format",
        "-show_streams",
        "-show_chapters",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    args.extend(input(file));
    let (ok, out) = run_text("ffprobe", &args, 120_000, 16 * 1024 * 1024).await;
    if !ok {
        return None;
    }
    facts(&serde_json::from_str(&out).ok()?, name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_streams_chapters_and_tags() {
        let probe = json!({
            "format": { "format_name": "matroska,webm", "duration": "6840.5", "start_time": "0.000", "bit_rate": "9000000" },
            "streams": [
                { "index": 0, "codec_type": "video", "codec_name": "hevc", "width": 3840, "height": 2160, "pix_fmt": "yuv420p10le",
                  "color_transfer": "smpte2084", "avg_frame_rate": "24000/1001", "level": 150, "profile": "Main 10" },
                { "index": 1, "codec_type": "audio", "codec_name": "eac3", "channels": 6, "tags": { "language": "eng", "title": "Surround" }, "disposition": { "default": 1 } },
                { "index": 2, "codec_type": "subtitle", "codec_name": "hdmv_pgs_subtitle", "tags": { "language": "ara" } },
                { "index": 3, "codec_type": "subtitle", "codec_name": "subrip", "tags": { "title": "Commentary" } },
                { "index": 4, "codec_type": "video", "codec_name": "mjpeg", "disposition": { "attached_pic": 1 } }
            ],
            "chapters": [{ "start_time": "0.0", "end_time": "10.0", "tags": { "title": "Opening" } }, { "start_time": "10.0", "end_time": "20.0" }]
        });
        let f = facts(&probe, "a.mkv").unwrap().facts;
        assert_eq!(
            (
                &f["container"],
                &f["video"]["hdr"],
                &f["video"]["bits"],
                &f["art"]
            ),
            (
                &json!("matroska"),
                &json!("hdr10"),
                &json!(10),
                &json!(true)
            )
        );
        assert_eq!(
            (
                &f["audio"][0]["label"],
                &f["subtitles"][0]["label"],
                &f["subtitles"][0]["kind"]
            ),
            (
                &json!("English · Surround"),
                &json!("Arabic"),
                &json!("image")
            )
        );
        assert_eq!(
            (&f["subtitles"][1]["kind"], &f["chapters"][1]["title"]),
            (&json!("text"), &json!("Chapter 2"))
        );
        assert!(facts(&json!({ "streams": [{ "codec_type": "data" }] }), "x").is_none());
        // Album art alone is not a video.
        let song = json!({
            "format": { "format_name": "flac", "duration": "200", "tags": { "TITLE": "Copper Rain", "REPLAYGAIN_TRACK_GAIN": "-7.50 dB", "LYRICS": "[00:01.00]Low" } },
            "streams": [{ "index": 0, "codec_type": "audio", "codec_name": "flac" }, { "index": 1, "codec_type": "video", "codec_name": "png", "disposition": { "attached_pic": 1 } }]
        });
        let p = facts(&song, "a.flac").unwrap();
        assert!(p.facts.get("video").is_none());
        assert_eq!(
            (
                &p.facts["gain"]["track"],
                &p.facts["lyrics"],
                &p.tags["title"]
            ),
            (&json!(-7.5), &json!("[00:01.00]Low"), &json!("Copper Rain"))
        );
    }
}
