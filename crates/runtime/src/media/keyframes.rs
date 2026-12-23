//! Where a file can be cut without converting its picture: the times of its keyframes.
//! Matroska keeps them in its index (Cues), which is read in place. Other files are read through
//! once by ffprobe.

use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;

use super::probe::input;
use crate::photos::media::run_text;

/// How long a segment lasts at least, in seconds.
pub const SEGMENT: f64 = 6.0;

const SEGMENT_ID: u32 = 0x1853_8067;
const SEEK_HEAD: u32 = 0x114D_9B74;
const INFO: u32 = 0x1549_A966;
const TRACKS: u32 = 0x1654_AE6B;
const CUES: u32 = 0x1C53_BB6B;

/// An element's ID with its marker bits.
fn read_id(r: &mut impl Read) -> io::Result<u32> {
    let mut first = [0u8; 1];
    r.read_exact(&mut first)?;
    let extra = first[0].leading_zeros() as usize;
    if extra > 3 {
        return Err(io::Error::other("Bad element."));
    }
    let mut rest = [0u8; 3];
    r.read_exact(&mut rest[..extra])?;
    Ok(rest[..extra]
        .iter()
        .fold(u32::from(first[0]), |v, b| v << 8 | u32::from(*b)))
}

/// An element's size; `None` when the file does not say (a live recording).
fn read_size(r: &mut impl Read) -> io::Result<Option<u64>> {
    let mut first = [0u8; 1];
    r.read_exact(&mut first)?;
    let extra = first[0].leading_zeros() as usize;
    if extra > 7 {
        return Err(io::Error::other("Bad element."));
    }
    let mut rest = [0u8; 7];
    r.read_exact(&mut rest[..extra])?;
    let mask = if extra == 7 { 0 } else { 0x7f >> extra };
    let value = rest[..extra]
        .iter()
        .fold(u64::from(first[0] & mask), |v, b| v << 8 | u64::from(*b));
    let unknown = (1u64 << (7 * (extra + 1))) - 1;
    Ok((value != unknown).then_some(value))
}

fn unsigned(data: &[u8]) -> u64 {
    data.iter().take(8).fold(0, |v, b| v << 8 | u64::from(*b))
}

/// The elements directly in `data`.
fn elements(data: &[u8]) -> Vec<(u32, &[u8])> {
    let mut out = Vec::new();
    let mut r = data;
    while !r.is_empty() {
        let (Ok(id), Ok(Some(size))) = (read_id(&mut r), read_size(&mut r)) else {
            break;
        };
        if size > r.len() as u64 {
            break;
        }
        let (body, rest) = r.split_at(size as usize);
        out.push((id, body));
        r = rest;
    }
    out
}

/// The keyframe times (seconds) in a Matroska file's index, or `None` without a usable one.
pub fn matroska<F: Read + Seek>(file: &mut F) -> io::Result<Option<Vec<f64>>> {
    if read_id(file)? != 0x1A45_DFA3 {
        return Ok(None);
    }
    let Some(header) = read_size(file)? else {
        return Ok(None);
    };
    file.seek(SeekFrom::Current(header as i64))?;
    if read_id(file)? != SEGMENT_ID {
        return Ok(None);
    }
    read_size(file)?;
    let start = file.stream_position()?;
    let body = |file: &mut F, at: u64, want: u32| -> io::Result<Option<Vec<u8>>> {
        file.seek(SeekFrom::Start(at))?;
        if read_id(file)? != want {
            return Ok(None);
        }
        let Some(size) = read_size(file)?.filter(|s| *s <= 64 * 1024 * 1024) else {
            return Ok(None);
        };
        let mut data = vec![0; size as usize];
        file.read_exact(&mut data)?;
        Ok(Some(data))
    };
    let (mut info, mut tracks, mut cues) = (None, None, None);
    let mut at = start;
    // The index is found through the seek head; Info and Tracks stand near the start.
    for _ in 0..20 {
        file.seek(SeekFrom::Start(at))?;
        let Ok(id) = read_id(file) else { break };
        let Ok(Some(size)) = read_size(file) else {
            break;
        };
        let next = file.stream_position()? + size;
        match id {
            SEEK_HEAD => {
                for (_, seek) in elements(&body(file, at, SEEK_HEAD)?.unwrap_or_default())
                    .iter()
                    .filter(|e| e.0 == 0x4DBB)
                {
                    let fields = elements(seek);
                    let field = |id: u32| fields.iter().find(|e| e.0 == id).map(|e| unsigned(e.1));
                    if let (Some(id), Some(place)) = (field(0x53AB), field(0x53AC)) {
                        match id as u32 {
                            CUES => cues = Some(start + place),
                            INFO => info = Some(start + place),
                            TRACKS => tracks = Some(start + place),
                            _ => {}
                        }
                    }
                }
            }
            INFO => info = Some(at),
            TRACKS => tracks = Some(at),
            CUES => cues = Some(at),
            0x1F43_B675 => break,
            _ => {}
        }
        if info.is_some() && tracks.is_some() && cues.is_some() {
            break;
        }
        at = next;
    }
    let (Some(info), Some(tracks), Some(cues)) = (info, tracks, cues) else {
        return Ok(None);
    };
    let (Some(info), Some(tracks), Some(cues)) = (
        body(file, info, INFO)?,
        body(file, tracks, TRACKS)?,
        body(file, cues, CUES)?,
    ) else {
        return Ok(None);
    };
    let scale = elements(&info)
        .iter()
        .find(|e| e.0 == 0x002A_D7B1)
        .map_or(1_000_000, |e| unsigned(e.1)) as f64
        / 1e9;
    let video = elements(&tracks).iter().find_map(|(_, t)| {
        let fields = elements(t);
        let field = |id: u32| fields.iter().find(|e| e.0 == id).map(|e| unsigned(e.1));
        (field(0x83) == Some(1)).then(|| field(0xD7)).flatten()
    });
    let Some(video) = video else { return Ok(None) };
    let mut times: Vec<f64> = elements(&cues)
        .iter()
        .filter_map(|(_, point)| {
            let fields = elements(point);
            let time = fields.iter().find(|e| e.0 == 0xB3)?;
            fields
                .iter()
                .filter(|e| e.0 == 0xB7)
                .any(|e| {
                    elements(e.1)
                        .iter()
                        .any(|f| f.0 == 0xF7 && unsigned(f.1) == video)
                })
                .then(|| unsigned(time.1) as f64 * scale)
        })
        .collect();
    times.sort_by(f64::total_cmp);
    times.dedup();
    Ok((times.len() > 1).then_some(times))
}

/// The keyframe times in an MP4 file's index, or `None` without a usable one.
pub fn mp4<F: Read + Seek>(file: &mut F) -> io::Result<Option<Vec<f64>>> {
    let mut at = 0;
    let moov = loop {
        file.seek(SeekFrom::Start(at))?;
        let mut header = [0u8; 16];
        if file.read_exact(&mut header).is_err() {
            return Ok(None);
        }
        let short = u64::from(u32::from_be_bytes(header[..4].try_into().expect("four")));
        let size = if short == 1 {
            u64::from_be_bytes(header[8..].try_into().expect("eight"))
        } else {
            short
        };
        if size < 8 {
            return Ok(None);
        }
        if &header[4..8] == b"moov" {
            if size > 256 * 1024 * 1024 || short == 1 {
                return Ok(None);
            }
            let mut data = vec![0; size as usize];
            file.seek(SeekFrom::Start(at))?;
            file.read_exact(&mut data)?;
            break data;
        }
        at += size;
    };
    Ok(mp4_times(&moov))
}

fn mp4_times(d: &[u8]) -> Option<Vec<f64>> {
    use super::fmp4::{child, children, u32_at};
    // A fragmented file keeps its samples elsewhere.
    if child(d, 8..d.len(), b"mvex").is_some() {
        return None;
    }
    let trak = children(d, 8..d.len())
        .into_iter()
        .find(|(kind, from, to)| {
            kind == b"trak"
                && child(d, *from..*to, b"mdia")
                    .and_then(|m| child(d, m.0..m.1, b"hdlr"))
                    .is_some_and(|h| d.get(h.0 + 8..h.0 + 12) == Some(b"vide"))
        })?;
    let mdia = child(d, trak.1..trak.2, b"mdia")?;
    let mdhd = child(d, mdia.0..mdia.1, b"mdhd")?.0;
    let scale = f64::from(u32_at(d, mdhd + if *d.get(mdhd)? == 1 { 20 } else { 12 })?.max(1));
    let minf = child(d, mdia.0..mdia.1, b"minf")?;
    let stbl = child(d, minf.0..minf.1, b"stbl")?;
    let table = |kind: &[u8; 4]| child(d, stbl.0..stbl.1, kind).map(|t| t.0);
    // The part of the track that is shown starts here.
    let shown = child(d, trak.1..trak.2, b"edts")
        .and_then(|e| child(d, e.0..e.1, b"elst"))
        .and_then(|(at, end)| {
            let long = *d.get(at)? == 1;
            let (step, field) = if long { (20, 8) } else { (12, 4) };
            (0..u32_at(d, at + 4)? as usize).find_map(|i| {
                let entry = at + 8 + i * step;
                if entry + step > end {
                    return None;
                }
                let time = if long {
                    i64::from(u32_at(d, entry + field)? as i32) << 32
                        | i64::from(u32_at(d, entry + field + 4)?)
                } else {
                    i64::from(u32_at(d, entry + field)? as i32)
                };
                (time >= 0).then_some(time)
            })
        })
        .unwrap_or(0);
    let stss = table(b"stss")?;
    let keys: Vec<u32> = (0..u32_at(d, stss + 4)? as usize)
        .map_while(|i| u32_at(d, stss + 8 + i * 4))
        .collect();
    // Both tables are runs: (count, value).
    let runs = |at: usize| -> Option<Vec<(u64, i64)>> {
        let count = u32_at(d, at + 4)? as usize;
        Some(
            (0..count)
                .map_while(|i| {
                    let entry = at + 8 + i * 8;
                    Some((
                        u64::from(u32_at(d, entry)?),
                        i64::from(u32_at(d, entry + 4)? as i32),
                    ))
                })
                .collect(),
        )
    };
    let durations = runs(table(b"stts")?)?;
    let offsets = table(b"ctts").and_then(runs).unwrap_or_default();
    let mut times = Vec::with_capacity(keys.len());
    let (mut run, mut before, mut clock) = (0, 0u64, 0i64);
    let (mut shift, mut shifted) = (0, 0u64);
    for key in keys {
        let n = u64::from(key.max(1) - 1);
        while run < durations.len() && before + durations[run].0 <= n {
            before += durations[run].0;
            clock += durations[run].0 as i64 * durations[run].1;
            run += 1;
        }
        let step = durations.get(run)?.1;
        while shift < offsets.len() && shifted + offsets[shift].0 <= n {
            shifted += offsets[shift].0;
            shift += 1;
        }
        let offset = offsets.get(shift).map_or(0, |o| o.1);
        let time = clock + (n - before) as i64 * step + offset - shown;
        times.push((time as f64 / scale).max(0.0));
    }
    times.sort_by(f64::total_cmp);
    times.dedup();
    (times.len() > 1).then_some(times)
}

/// Keyframe times from the file's start. Empty when they cannot be known.
pub async fn read(file: &Path, container: &str, start_time: f64) -> Vec<f64> {
    if ["matroska", "webm", "mp4", "mov"].contains(&container) {
        let path = file.to_owned();
        let mkv = container == "matroska" || container == "webm";
        let found = tokio::task::spawn_blocking(move || {
            let mut file = io::BufReader::new(std::fs::File::open(path)?);
            if mkv {
                matroska(&mut file)
            } else {
                mp4(&mut file)
            }
        })
        .await;
        if let Ok(Ok(Some(times))) = found {
            return times;
        }
    }
    let mut args: Vec<String> = [
        "-v",
        "error",
        "-select_streams",
        "V:0",
        "-show_entries",
        "packet=pts_time,flags",
        "-of",
        "csv=p=0",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    args.extend(input(file));
    let (ok, out) = run_text("ffprobe", &args, 900_000, 64 * 1024 * 1024).await;
    if !ok {
        return Vec::new();
    }
    let mut times: Vec<f64> = out
        .lines()
        .filter_map(|line| {
            let (time, flags) = line.split_once(',')?;
            flags
                .starts_with('K')
                .then(|| time.parse::<f64>().ok())
                .flatten()
        })
        .map(|t| (t - start_time).max(0.0))
        .collect();
    times.sort_by(f64::total_cmp);
    times.dedup();
    times
}

/// Segment start times: every `SEGMENT` seconds, or at the first keyframe after that.
pub fn segments(duration: f64, keyframes: Option<&[f64]>) -> Vec<f64> {
    let mut starts = vec![0.0];
    match keyframes {
        None => {
            let count = (duration / SEGMENT).ceil().clamp(1.0, 100_000.0) as usize;
            starts.extend((1..count).map(|i| i as f64 * SEGMENT));
        }
        Some(keyframes) => {
            for k in keyframes {
                if *k - starts[starts.len() - 1] >= SEGMENT && *k < duration {
                    starts.push(*k);
                }
            }
        }
    }
    // A last segment of a few frames is not worth a request.
    if starts.len() > 1 && duration - starts[starts.len() - 1] < 0.5 {
        starts.pop();
    }
    starts
}

#[cfg(test)]
mod tests {
    use super::*;

    fn el(id: &[u8], body: &[u8]) -> Vec<u8> {
        let mut out = id.to_vec();
        out.push(0x40 | (body.len() >> 8) as u8);
        out.push(body.len() as u8);
        out.extend_from_slice(body);
        out
    }

    #[test]
    fn reads_keyframes_from_the_index_of_the_video_track() {
        let point = |time: u16, track: u8| {
            el(
                &[0xBB],
                &[
                    el(&[0xB3], &time.to_be_bytes()),
                    el(&[0xB7], &el(&[0xF7], &[track])),
                ]
                .concat(),
            )
        };
        let info = el(
            &[0x15, 0x49, 0xA9, 0x66],
            &el(&[0x2A, 0xD7, 0xB1], &1_000_000u32.to_be_bytes()),
        );
        let tracks = el(
            &[0x16, 0x54, 0xAE, 0x6B],
            &[
                el(&[0xAE], &[el(&[0xD7], &[1]), el(&[0x83], &[2])].concat()),
                el(&[0xAE], &[el(&[0xD7], &[2]), el(&[0x83], &[1])].concat()),
            ]
            .concat(),
        );
        let cluster = el(&[0x1F, 0x43, 0xB6, 0x75], &[0; 40]);
        let cues = el(
            &[0x1C, 0x53, 0xBB, 0x6B],
            &[point(0, 2), point(2500, 2), point(3000, 1), point(9000, 2)].concat(),
        );
        let seek = |place: u8| {
            el(
                &[0x11, 0x4D, 0x9B, 0x74],
                &el(
                    &[0x4D, 0xBB],
                    &[
                        el(&[0x53, 0xAB], &[0x1C, 0x53, 0xBB, 0x6B]),
                        el(&[0x53, 0xAC], &[place]),
                    ]
                    .concat(),
                ),
            )
        };
        let place = seek(0).len() + info.len() + tracks.len() + cluster.len();
        let segment = el(
            &[0x18, 0x53, 0x80, 0x67],
            &[seek(place as u8), info, tracks, cluster, cues].concat(),
        );
        let file = [el(&[0x1A, 0x45, 0xDF, 0xA3], &[]), segment].concat();
        let times = matroska(&mut io::Cursor::new(&file)).unwrap().unwrap();
        assert_eq!(times, [0.0, 2.5, 9.0]);
    }

    #[test]
    fn segments_start_at_keyframes() {
        assert_eq!(segments(20.0, None), [0.0, 6.0, 12.0, 18.0]);
        assert_eq!(segments(12.2, None), [0.0, 6.0]);
        assert_eq!(
            segments(30.0, Some(&[0.0, 2.5, 5.0, 7.5, 10.0, 25.0, 29.8])),
            [0.0, 7.5, 25.0]
        );
        assert_eq!(segments(3.0, Some(&[])), [0.0]);
    }
}
