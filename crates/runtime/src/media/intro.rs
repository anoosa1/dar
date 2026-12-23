//! Finds the intro and the credits of an episode: from its chapters when they are named, else from
//! the sound that it shares with other episodes of the season.
//!
//! A fingerprint has one 32-bit value for every 62 ms of sound. Each bit says whether the energy
//! difference between two neighbouring bands grew or shrank, which survives different encodings
//! (Haitsma and Kalker, "A Highly Robust Audio Fingerprinting System", 2002).

use std::f32::consts::PI;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::cache::write_atomic;
use super::probe::input;
use crate::photos::media::run_bytes;

const RATE: usize = 5512;
const WINDOW: usize = 2048;
const HOP: usize = 344;
const BANDS: usize = 33;
/// Values compared together: about one second.
const BLOCK: usize = 16;
/// The share of different bits below which two blocks sound the same. Unrelated sound gives 0.5.
const SAME: f32 = 0.34;
/// Blocks in a shared part that may differ, such as speech over the music.
const GAP: usize = 2;
const SHORTEST: f64 = 15.0;

/// A stretch of an episode to compare.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Part {
    Start,
    End,
}

impl Part {
    fn name(self) -> &'static str {
        match self {
            Self::Start => "intro",
            Self::End => "credits",
        }
    }

    /// From when and for how long to listen.
    fn range(self, duration: f64) -> (f64, f64) {
        match self {
            Self::Start => (0.0, (duration * 0.3).clamp(60.0, 600.0).min(duration)),
            Self::End => {
                let length = (duration * 0.25).clamp(60.0, 480.0).min(duration);
                (duration - length, length)
            }
        }
    }

    fn longest(self) -> f64 {
        match self {
            Self::Start => 180.0,
            Self::End => 360.0,
        }
    }
}

fn seconds(values: usize) -> f64 {
    (values * HOP) as f64 / RATE as f64
}

fn fft(re: &mut [f32], im: &mut [f32]) {
    let n = re.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut size = 2;
    while size <= n {
        let (half, step) = (size / 2, -2.0 * PI / size as f32);
        let turns: Vec<(f32, f32)> = (0..half)
            .map(|k| ((step * k as f32).cos(), (step * k as f32).sin()))
            .collect();
        for start in (0..n).step_by(size) {
            for (k, (c, s)) in turns.iter().enumerate() {
                let (a, b) = (start + k, start + k + half);
                let (r, i) = (re[b] * c - im[b] * s, re[b] * s + im[b] * c);
                (re[b], im[b]) = (re[a] - r, im[a] - i);
                (re[a], im[a]) = (re[a] + r, im[a] + i);
            }
        }
        size *= 2;
    }
}

/// One value for every hop. 0 stands for silence, which must not count as shared sound.
fn fingerprint(sound: &[i16]) -> Vec<u32> {
    let hann: Vec<f32> = (0..WINDOW)
        .map(|i| 0.5 - 0.5 * (2.0 * PI * i as f32 / WINDOW as f32).cos())
        .collect();
    // Band edges from 300 to 2000 Hz, spaced as hearing is.
    let edges: Vec<usize> = (0..=BANDS)
        .map(|i| {
            let hertz = 300.0 * (2000.0f32 / 300.0).powf(i as f32 / BANDS as f32);
            (hertz * WINDOW as f32 / RATE as f32).round() as usize
        })
        .collect();
    let mut before = [0.0f32; BANDS];
    let mut out = Vec::with_capacity(sound.len() / HOP);
    let (mut re, mut im) = (vec![0.0f32; WINDOW], vec![0.0f32; WINDOW]);
    for (n, start) in (0..sound.len().saturating_sub(WINDOW - 1))
        .step_by(HOP)
        .enumerate()
    {
        let window = &sound[start..start + WINDOW];
        let power: f32 = window.iter().map(|s| f32::from(*s).powi(2)).sum();
        for i in 0..WINDOW {
            re[i] = f32::from(window[i]) * hann[i];
            im[i] = 0.0;
        }
        fft(&mut re, &mut im);
        let mut bands = [0.0f32; BANDS];
        for (band, edge) in bands.iter_mut().zip(edges.windows(2)) {
            *band = (edge[0]..edge[1].max(edge[0] + 1))
                .map(|k| re[k].powi(2) + im[k].powi(2))
                .sum();
        }
        let mut value = 0u32;
        for i in 0..BANDS - 1 {
            if (bands[i] - bands[i + 1]) - (before[i] - before[i + 1]) > 0.0 {
                value |= 1 << i;
            }
        }
        before = bands;
        let silent = power < 900.0 * WINDOW as f32;
        out.push(if n == 0 || silent { 0 } else { value.max(1) });
    }
    out
}

/// The longest stretch both have, as value offsets: where it starts in each, and its length.
fn shared(a: &[u32], b: &[u32], most: usize) -> Option<(usize, usize, usize)> {
    let mut best: Option<(usize, usize, usize)> = None;
    let (rows, columns) = (a.len() as isize, b.len() as isize);
    for lag in -(columns - 1)..rows {
        let (at, other) = (lag.max(0) as usize, (-lag).max(0) as usize);
        let length = (a.len() - at).min(b.len() - other);
        if length < BLOCK || best.is_some_and(|(_, _, l)| length <= l) {
            continue;
        }
        let (mut run, mut last, mut good) = (None::<usize>, 0, 0usize);
        let blocks = length / BLOCK;
        for block in 0..=blocks {
            let same = block < blocks && {
                let from = block * BLOCK;
                let bits: u32 = a[at + from..at + from + BLOCK]
                    .iter()
                    .zip(&b[other + from..other + from + BLOCK])
                    .map(|(x, y)| {
                        if *x == 0 || *y == 0 {
                            16
                        } else {
                            (x ^ y).count_ones()
                        }
                    })
                    .sum();
                (bits as f32) < SAME * (BLOCK * 32) as f32
            };
            if same {
                run.get_or_insert(block);
                last = block;
                good += 1;
            } else if let Some(first) = run
                && (block == blocks || block - last > GAP)
            {
                let size = (last + 1 - first) * BLOCK;
                // Mostly the same, not a few alike seconds in a row of gaps.
                if good * 4 >= (last + 1 - first) * 3
                    && size <= most
                    && best.is_none_or(|(_, _, l)| size > l)
                {
                    best = Some((at + first * BLOCK, other + first * BLOCK, size));
                }
                (run, good) = (None, 0);
            }
        }
    }
    best
}

/// Named chapters say where the intro and the credits are.
fn chapters(facts: &Value) -> Vec<Value> {
    let mut found: Vec<Value> = Vec::new();
    for c in facts["chapters"].as_array().into_iter().flatten() {
        let title = c["title"]
            .as_str()
            .unwrap_or_default()
            .trim()
            .to_lowercase();
        let (part, shortest) = match title.as_str() {
            "intro" | "introduction" | "opening" | "op" | "opening credits" | "opening titles"
            | "opening theme" | "title sequence" | "main title" | "main titles" | "titles" => {
                (Part::Start, 5.0)
            }
            "credits" | "end credits" | "closing credits" | "ending" | "ed" | "outro"
            | "ending theme" | "end titles" => (Part::End, 5.0),
            _ => continue,
        };
        let (start, end) = (
            c["start"].as_f64().unwrap_or(0.0),
            c["end"].as_f64().unwrap_or(0.0),
        );
        // A film's credits can be long. A long "opening" is its first scene.
        let longest = if part == Part::Start { 180.0 } else { 1200.0 };
        if (shortest..=longest).contains(&(end - start))
            && !found.iter().any(|m| m["kind"] == part.name())
        {
            found.push(json!({ "kind": part.name(), "start": start, "end": end }));
        }
    }
    found
}

/// The fingerprint of one part of a file, made once.
async fn listen(dir: &Path, file: &Path, duration: f64, part: Part) -> Option<Vec<u32>> {
    let kept = dir.join(format!("{}.fingerprint", part.name()));
    if let Ok(data) = tokio::fs::read(&kept).await {
        return Some(
            data.chunks_exact(4)
                .map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                .collect(),
        );
    }
    let (start, length) = part.range(duration);
    let mut a: Vec<String> = ["-nostdin", "-v", "error", "-threads", "2", "-ss"]
        .map(str::to_owned)
        .to_vec();
    a.push(format!("{start:.3}"));
    a.extend(input(file));
    a.extend(
        [
            "-t",
            &format!("{length:.3}"),
            "-map",
            "0:a:0",
            "-ac",
            "1",
            "-ar",
        ]
        .map(str::to_owned),
    );
    a.extend([
        RATE.to_string(),
        "-f".into(),
        "s16le".into(),
        "pipe:1".into(),
    ]);
    let data = run_bytes("ffmpeg", &a, 600_000, 16 << 20).await;
    let values = tokio::task::spawn_blocking(move || {
        // A file without sound has an empty fingerprint, so it is not read again.
        let sound: Vec<i16> = data
            .unwrap_or_default()
            .chunks_exact(2)
            .map(|c| i16::from_le_bytes([c[0], c[1]]))
            .collect();
        fingerprint(&sound)
    })
    .await
    .ok()?;
    let bytes: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
    write_atomic(&kept, &bytes).await.ok()?;
    Some(values)
}

/// A file with the folder for what is made from it.
#[derive(Clone, Debug)]
pub struct Episode {
    pub blob: String,
    pub dir: PathBuf,
    pub file: PathBuf,
    pub duration: f64,
}

/// The parts worth skipping, from its chapters and then from `others`, the episodes nearest first.
pub async fn find(facts: &Value, own: &Episode, others: &[Episode]) -> Vec<Value> {
    let mut found = chapters(facts);
    for part in [Part::Start, Part::End] {
        if found.iter().any(|m| m["kind"] == part.name()) || own.duration < 60.0 {
            continue;
        }
        for other in others {
            if other.blob == own.blob || other.duration < 60.0 {
                continue;
            }
            let Some(a) = listen(&own.dir, &own.file, own.duration, part).await else {
                break;
            };
            let Some(b) = listen(&other.dir, &other.file, other.duration, part).await else {
                continue;
            };
            let most = (part.longest() / seconds(1)) as usize;
            let same = tokio::task::spawn_blocking(move || shared(&a, &b, most)).await;
            let Ok(Some((at, _, length))) = same else {
                continue;
            };
            if seconds(length) < SHORTEST {
                continue;
            }
            let from = part.range(own.duration).0 + seconds(at);
            let mut to = from + seconds(length);
            if own.duration - to < 5.0 {
                to = own.duration;
            }
            let round = |v: f64| (v * 10.0).round() / 10.0;
            found.push(json!({ "kind": part.name(), "start": round(from), "end": round(to) }));
            break;
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Repeatable sound with changing tones, different for every seed.
    fn sound(seed: u32, length: f64) -> Vec<i16> {
        let mut state = seed.wrapping_mul(2_654_435_761) | 1;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as f32 / u32::MAX as f32
        };
        let mut out = Vec::new();
        while out.len() < (length * RATE as f64) as usize {
            let tones = [0; 4].map(|_| 300.0 + 1700.0 * next());
            let from = out.len();
            for i in 0..RATE / 4 {
                let t = (from + i) as f32 / RATE as f32;
                let sum: f32 = tones.iter().map(|f| (2.0 * PI * f * t).sin()).sum();
                out.push((sum * 2500.0 + (next() - 0.5) * 800.0) as i16);
            }
        }
        out
    }

    fn at(value: usize, expected: f64) {
        assert!(
            (seconds(value) - expected).abs() < 1.6,
            "{} {expected}",
            seconds(value)
        );
    }

    #[test]
    fn a_shared_theme_is_found_at_different_places() {
        let theme = sound(7, 30.0);
        let quiet: Vec<i16> = theme.iter().map(|s| s / 3 + 11).collect();
        let a = [sound(1, 20.0), theme.clone(), sound(2, 40.0)].concat();
        let b = [sound(3, 41.3), quiet, sound(4, 25.0)].concat();
        let (x, y) = (fingerprint(&a), fingerprint(&b));
        let (i, j, length) = shared(&x, &y, 3000).expect("theme");
        at(i, 20.0);
        at(j, 41.3);
        at(length, 30.0);
        // Neither unrelated sound, nor silence, nor a copy of the same file.
        let least = (SHORTEST / seconds(1)) as usize;
        let other = fingerprint(&[sound(5, 40.0), sound(6, 40.0)].concat());
        assert!(shared(&x, &other, 3000).is_none_or(|s| s.2 < least));
        let silence = fingerprint(&vec![3i16; RATE * 60]);
        assert_eq!(shared(&silence, &silence, 3000), None);
        assert!(shared(&x, &x, 600).is_none_or(|s| s.2 < least));
    }

    #[test]
    fn named_chapters_are_enough() {
        let chapter = |title: &str, start: f64, end: f64| json!({ "title": title, "start": start, "end": end });
        let facts = json!({ "chapters": [chapter("Opening", 0.0, 900.0), chapter("Intro", 60.0, 120.0),
            chapter("Chapter 3", 120.0, 1200.0), chapter(" End Credits ", 1200.0, 1260.0)] });
        assert_eq!(
            chapters(&facts),
            [
                json!({ "kind": "intro", "start": 60.0, "end": 120.0 }),
                json!({ "kind": "credits", "start": 1200.0, "end": 1260.0 })
            ]
        );
    }
}
