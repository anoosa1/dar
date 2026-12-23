//! Just enough of fragmented MP4 to cut ffmpeg's output into segments: where a fragment starts,
//! which codecs the header names, and one timing correction.
//!
//! ffmpeg stamps a fragmented file that starts mid-way with the first frame's display time, then
//! adds the reordering delay of B-frames on top, which leaves the picture two or three frames
//! behind the sound. `Fragments::correct` takes that delay out of every frame again.

use tokio::io::{AsyncRead, AsyncReadExt};

/// A fragment of 4K video is a few megabytes; anything near this is not what ffmpeg was asked for.
const LARGEST_BOX: u64 = 256 * 1024 * 1024;

#[derive(Debug)]
pub struct Mp4Box {
    pub kind: [u8; 4],
    /// The whole box, header included.
    pub data: Vec<u8>,
}

/// The next top-level box, or `None` at the end of the stream.
pub async fn read_box(reader: &mut (impl AsyncRead + Unpin)) -> std::io::Result<Option<Mp4Box>> {
    let mut header = [0u8; 8];
    let mut have = 0;
    while have < 8 {
        let n = reader.read(&mut header[have..]).await?;
        if n == 0 {
            // A stream cut inside a header has nothing more to give.
            return Ok(None);
        }
        have += n;
    }
    let mut data = header.to_vec();
    let mut size = u64::from(u32::from_be_bytes([
        header[0], header[1], header[2], header[3],
    ]));
    if size == 1 {
        let mut large = [0u8; 8];
        reader.read_exact(&mut large).await?;
        data.extend_from_slice(&large);
        size = u64::from_be_bytes(large);
    }
    if size < data.len() as u64 || size > LARGEST_BOX {
        return Err(std::io::Error::other("Unexpected box size."));
    }
    let rest = size as usize - data.len();
    let start = data.len();
    data.resize(start + rest, 0);
    match reader.read_exact(&mut data[start..]).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e),
    }
    Ok(Some(Mp4Box {
        kind: [header[4], header[5], header[6], header[7]],
        data,
    }))
}

pub(super) fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?))
}

/// Child boxes in `range`: kind, body start, end.
pub(super) fn children(data: &[u8], range: std::ops::Range<usize>) -> Vec<([u8; 4], usize, usize)> {
    let mut out = Vec::new();
    let mut at = range.start;
    while at + 8 <= range.end {
        let Some(size) = u32_at(data, at) else { break };
        let kind: [u8; 4] = data[at + 4..at + 8].try_into().expect("four bytes");
        let end = at + size as usize;
        if size < 8 || end > range.end {
            break;
        }
        out.push((kind, at + 8, end));
        at = end;
    }
    out
}

pub(super) fn child(
    data: &[u8],
    range: std::ops::Range<usize>,
    kind: &[u8; 4],
) -> Option<(usize, usize)> {
    children(data, range)
        .into_iter()
        .find(|c| &c.0 == kind)
        .map(|c| (c.1, c.2))
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Track {
    pub id: u32,
    pub timescale: u32,
    pub video: bool,
    pub codec: String,
}

/// The tracks of a `moov` box.
pub fn tracks(moov: &[u8]) -> Vec<Track> {
    children(moov, 8..moov.len())
        .into_iter()
        .filter(|c| &c.0 == b"trak")
        .filter_map(|(_, start, end)| track(moov, start..end))
        .collect()
}

fn track(data: &[u8], range: std::ops::Range<usize>) -> Option<Track> {
    let (tkhd, _) = child(data, range.clone(), b"tkhd")?;
    let id = u32_at(data, tkhd + if data[tkhd] == 1 { 20 } else { 12 })?;
    let mdia = child(data, range, b"mdia")?;
    let (mdhd, _) = child(data, mdia.0..mdia.1, b"mdhd")?;
    let timescale = u32_at(data, mdhd + if data[mdhd] == 1 { 20 } else { 12 })?;
    let (hdlr, _) = child(data, mdia.0..mdia.1, b"hdlr")?;
    let video = data.get(hdlr + 8..hdlr + 12)? == b"vide";
    let minf = child(data, mdia.0..mdia.1, b"minf")?;
    let stbl = child(data, minf.0..minf.1, b"stbl")?;
    let stsd = child(data, stbl.0..stbl.1, b"stsd")?;
    let (kind, start, end) = *children(data, stsd.0 + 8..stsd.1).first()?;
    // A sample entry holds fixed fields before its own boxes.
    let inner = start + if video { 78 } else { 28 };
    let config = |name: &[u8; 4]| child(data, inner..end, name).map(|(s, e)| &data[s..e]);
    let codec = codec_name(&kind, &config)
        .unwrap_or_else(|| String::from_utf8_lossy(&kind).trim().to_owned());
    Some(Track {
        id,
        timescale: timescale.max(1),
        video,
        codec,
    })
}

/// The RFC 6381 name browsers ask for.
fn codec_name<'a>(kind: &[u8; 4], config: &dyn Fn(&[u8; 4]) -> Option<&'a [u8]>) -> Option<String> {
    match kind {
        b"avc1" | b"avc3" => {
            let c = config(b"avcC")?;
            Some(format!(
                "avc1.{:02x}{:02x}{:02x}",
                c.get(1)?,
                c.get(2)?,
                c.get(3)?
            ))
        }
        b"hvc1" | b"hev1" => {
            let c = config(b"hvcC")?;
            let first = *c.get(1)?;
            let space = ["", "A", "B", "C"][usize::from(first >> 6)];
            let tier = if first & 0x20 == 0 { 'L' } else { 'H' };
            let compatible = u32_at(c, 2)?.reverse_bits();
            let mut limits: Vec<String> = c.get(6..12)?.iter().map(|b| format!("{b:x}")).collect();
            while limits.last().is_some_and(|l| l == "0") {
                limits.pop();
            }
            let mut name = format!(
                "{}.{space}{}.{compatible:x}.{tier}{}",
                String::from_utf8_lossy(kind),
                first & 0x1f,
                c.get(12)?
            );
            for l in limits {
                name.push('.');
                name.push_str(&l);
            }
            Some(name)
        }
        b"av01" => {
            let c = config(b"av1C")?;
            let (a, b) = (*c.get(1)?, *c.get(2)?);
            let bits = if b & 0x40 == 0 {
                8
            } else if b & 0x20 == 0 {
                10
            } else {
                12
            };
            let tier = if b & 0x80 == 0 { 'M' } else { 'H' };
            Some(format!("av01.{}.{:02}{tier}.{bits:02}", a >> 5, a & 0x1f))
        }
        b"vp09" => {
            let c = config(b"vpcC")?;
            Some(format!(
                "vp09.{:02}.{:02}.{:02}",
                c.get(4)?,
                c.get(5)?,
                c.get(6)? >> 4
            ))
        }
        b"mp4a" => {
            // ES descriptor: the object type, then for AAC the profile in its own bits.
            let c = config(b"esds")?;
            let at = c.windows(2).position(|w| w[0] == 0x04 && w[1] != 0)?;
            let mut i = at + 1;
            while c.get(i)? & 0x80 != 0 {
                i += 1;
            }
            let object = *c.get(i + 1)?;
            Some(if object == 0x40 {
                let own = c
                    .get(i + 14..)
                    .and_then(|r| r.iter().position(|b| *b == 0x05).map(|p| (r, p)))
                    .and_then(|(r, p)| {
                        let mut j = p + 1;
                        while r.get(j)? & 0x80 != 0 {
                            j += 1;
                        }
                        r.get(j + 1).map(|b| b >> 3)
                    })
                    .unwrap_or(2);
                format!("mp4a.40.{own}")
            } else {
                format!("mp4a.{object:x}")
            })
        }
        b"ac-3" => Some("ac-3".into()),
        b"ec-3" => Some("ec-3".into()),
        b"Opus" => Some("opus".into()),
        b"fLaC" => Some("flac".into()),
        _ => None,
    }
}

/// Reads and corrects the fragments of one ffmpeg run.
pub struct Fragments {
    tracks: Vec<Track>,
    /// The reordering delay of the first frame, in the video track's units.
    delay: Option<i64>,
}

impl Fragments {
    pub fn new(tracks: Vec<Track>) -> Self {
        Self {
            tracks,
            delay: None,
        }
    }

    /// Corrects a `moof` in place and returns when its video starts, in seconds (the audio's
    /// start if it has no video).
    pub fn correct(&mut self, moof: &mut [u8]) -> Option<f64> {
        let mut start = None;
        for (kind, from, to) in children(moof, 8..moof.len()) {
            if &kind != b"traf" {
                continue;
            }
            let (tfhd, _) = child(moof, from..to, b"tfhd")?;
            let id = u32_at(moof, tfhd + 4)?;
            let track = self.tracks.iter().find(|t| t.id == id)?.clone();
            let (tfdt, _) = child(moof, from..to, b"tfdt")?;
            let time = if moof[tfdt] == 1 {
                u64::from(u32_at(moof, tfdt + 4)?) << 32 | u64::from(u32_at(moof, tfdt + 8)?)
            } else {
                u64::from(u32_at(moof, tfdt + 4)?)
            };
            if track.video || start.is_none() {
                start = Some(time as f64 / f64::from(track.timescale));
            }
            if !track.video {
                continue;
            }
            for (kind, body, end) in children(moof, from..to) {
                if &kind == b"trun" {
                    self.shift(moof, body, end)?;
                }
            }
        }
        start
    }

    /// Takes the delay out of every display offset in a `trun`.
    fn shift(&mut self, data: &mut [u8], body: usize, end: usize) -> Option<()> {
        let flags = u32_at(data, body)? & 0x00ff_ffff;
        if flags & 0x800 == 0 {
            self.delay.get_or_insert(0);
            return Some(());
        }
        let samples = u32_at(data, body + 4)? as usize;
        let mut at = body + 8;
        for bit in [0x1, 0x4] {
            if flags & bit != 0 {
                at += 4;
            }
        }
        let before = [0x100, 0x200, 0x400]
            .iter()
            .filter(|bit| flags & **bit != 0)
            .count()
            * 4;
        let signed = data[body] == 1;
        for i in 0..samples {
            let place = at + i * (before + 4) + before;
            if place + 4 > end {
                return None;
            }
            let raw = u32_at(data, place)?;
            let offset = if signed {
                i64::from(raw as i32)
            } else {
                i64::from(raw)
            };
            let delay = *self.delay.get_or_insert(offset);
            let next = i32::try_from(offset - delay).ok()?;
            data[place..place + 4].copy_from_slice(&next.to_be_bytes());
        }
        // Version 1 offsets are signed.
        data[body] = 1;
        Some(())
    }
}

/// When the first frame of a segment is shown. Not ffprobe's answer: it moves files whose offsets
/// are signed, as these are, by the largest negative one.
#[cfg(test)]
pub fn first_shown(tracks: &[Track], segment: &[u8]) -> Option<f64> {
    let (from, to) = child(segment, 0..segment.len(), b"moof")?;
    children(segment, from..to)
        .into_iter()
        .find_map(|(kind, a, b)| {
            let (tfhd, _) = (&kind == b"traf").then(|| child(segment, a..b, b"tfhd"))??;
            let id = u32_at(segment, tfhd + 4)?;
            let track = tracks.iter().find(|t| t.id == id && t.video)?;
            let (tfdt, _) = child(segment, a..b, b"tfdt")?;
            let time = i64::from(u32_at(segment, tfdt + 8)?);
            let (trun, _) = child(segment, a..b, b"trun")?;
            let flags = u32_at(segment, trun)?;
            let skipped = [0x1, 0x4, 0x100, 0x200, 0x400]
                .iter()
                .filter(|b| flags & **b != 0)
                .count();
            let offset = u32_at(segment, trun + 8 + skipped * 4)? as i32;
            Some((time + i64::from(offset)) as f64 / f64::from(track.timescale))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        out
    }

    fn words(values: &[u32]) -> Vec<u8> {
        values.iter().flat_map(|v| v.to_be_bytes()).collect()
    }

    fn moof(time: u32, offsets: &[u32]) -> Vec<u8> {
        let mut run = vec![0x0000_0a01, offsets.len() as u32, 100];
        for o in offsets {
            run.extend([5000, *o]);
        }
        let traf = [
            b(b"tfhd", &words(&[0, 1])),
            b(b"tfdt", &words(&[0, time])),
            b(b"trun", &words(&run)),
        ]
        .concat();
        b(
            b"moof",
            &[b(b"mfhd", &words(&[0, 1])), b(b"traf", &traf)].concat(),
        )
    }

    fn offsets(moof: &[u8]) -> Vec<i32> {
        let at = moof.windows(4).position(|w| w == b"trun").unwrap() + 4 + 12;
        moof[at..]
            .chunks(8)
            .map(|c| i32::from_be_bytes(c[4..8].try_into().unwrap()))
            .collect()
    }

    #[test]
    fn takes_the_reordering_delay_out_of_every_frame() {
        let mut f = Fragments::new(vec![Track {
            id: 1,
            timescale: 24000,
            video: true,
            codec: String::new(),
        }]);
        let mut first = moof(480_000, &[2000, 5000, 2000, 0]);
        assert_eq!(f.correct(&mut first), Some(20.0));
        assert_eq!(offsets(&first), [0, 3000, 0, -2000]);
        // Later fragments take the same delay, whatever frame they start with.
        let mut next = moof(504_000, &[3000, 2000]);
        assert_eq!(f.correct(&mut next), Some(21.0));
        assert_eq!(offsets(&next), [1000, 0]);
    }

    #[tokio::test]
    async fn reads_boxes_and_stops_at_a_cut() {
        let mut data = b(b"ftyp", b"isom");
        data.extend(b(b"mdat", &[7; 20]));
        data.extend([0, 0, 0, 50, b'm']);
        let mut reader = &data[..];
        assert_eq!(&read_box(&mut reader).await.unwrap().unwrap().kind, b"ftyp");
        assert_eq!(read_box(&mut reader).await.unwrap().unwrap().data.len(), 28);
        assert!(read_box(&mut reader).await.unwrap().is_none());
        let mut bad = &[0u8, 0, 0, 3, b'x', b'x', b'x', b'x'][..];
        assert!(read_box(&mut bad).await.is_err());
    }
}
