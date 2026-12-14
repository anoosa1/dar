//! Streaming standard PKZIP writer for multi-file and folder downloads in Files.
//! Uses `flate2` (already in `dar-runtime`) with UTF-8 filenames, data descriptors (`0x0808`),
//! and hardware-accelerated CRC32.

use std::io::{self, BufWriter, Read, Write};
use std::path::PathBuf;

use axum::body::Bytes;
use flate2::write::DeflateEncoder;
use flate2::{Compression, Crc};
use futures_util::Stream;

const CHUNK_SIZE: usize = 64 * 1024;
const ZIP_FLAGS_UTF8_DESCRIPTOR: u16 = 0x0808;

fn already_compressed(path: &str) -> bool {
    let ext = path
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    matches!(
        ext.as_str(),
        "zip" | "gz" | "tgz" | "bz2" | "xz" | "7z" | "rar" | "zst" | "png" | "jpg" | "jpeg"
            | "webp" | "avif" | "gif" | "mp4" | "webm" | "mov" | "mkv" | "mp3" | "m4a" | "ogg"
            | "opus" | "aac" | "pdf"
    )
}

struct CountingWriter<W: Write> {
    inner: W,
    written: u64,
}

impl<W: Write> CountingWriter<W> {
    fn new(inner: W) -> Self {
        Self { inner, written: 0 }
    }
}

impl<W: Write> Write for CountingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.written += n as u64;
        Ok(n)
    }

    fn write_all(&mut self, buf: &[u8]) -> io::Result<()> {
        self.inner.write_all(buf)?;
        self.written += buf.len() as u64;
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

struct ChannelWriter {
    tx: tokio::sync::mpsc::Sender<io::Result<Bytes>>,
}

impl Write for ChannelWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if !buf.is_empty()
            && self
                .tx
                .blocking_send(Ok(Bytes::copy_from_slice(buf)))
                .is_err()
        {
            return Err(io::Error::from(io::ErrorKind::BrokenPipe));
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn too_large(msg: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

/// Streams a PKZIP archive of `(archive_path, blob_file_path)` pairs into `out`.
pub fn write_zip<W: Write>(entries: &[(String, PathBuf)], out: W) -> io::Result<()> {
    struct Central {
        name: Vec<u8>,
        method: u16,
        crc: u32,
        comp_size: u32,
        uncomp_size: u32,
        local_offset: u32,
    }

    let mut cw = CountingWriter::new(BufWriter::with_capacity(CHUNK_SIZE, out));
    let mut central = Vec::with_capacity(entries.len());
    let mut buf = vec![0u8; CHUNK_SIZE];

    for (raw_name, file_path) in entries {
        let name = raw_name.trim_start_matches('/').as_bytes().to_vec();
        let name_len = u16::try_from(name.len()).map_err(|_| too_large("filename too long"))?;
        let mut file = std::fs::File::open(file_path)?;
        let file_size = file.metadata()?.len();
        let _ = u32::try_from(file_size).map_err(|_| too_large("file too large for zip"))?;

        let method = if file_size < 64 || already_compressed(raw_name) {
            0u16
        } else {
            8u16
        };
        let local_offset = u32::try_from(cw.written).map_err(|_| too_large("archive too large"))?;

        // Local file header (PK\x03\x04), version 2.0, UTF-8 + data descriptor flag 0x0808.
        cw.write_all(&0x0403_4b50u32.to_le_bytes())?;
        cw.write_all(&20u16.to_le_bytes())?;
        cw.write_all(&ZIP_FLAGS_UTF8_DESCRIPTOR.to_le_bytes())?;
        cw.write_all(&method.to_le_bytes())?;
        cw.write_all(&0u16.to_le_bytes())?; // mod time
        cw.write_all(&0x5421u16.to_le_bytes())?; // mod date
        cw.write_all(&0u32.to_le_bytes())?; // crc in data descriptor
        cw.write_all(&0u32.to_le_bytes())?; // comp size in data descriptor
        cw.write_all(&0u32.to_le_bytes())?; // uncomp size in data descriptor
        cw.write_all(&name_len.to_le_bytes())?;
        cw.write_all(&0u16.to_le_bytes())?; // extra len
        cw.write_all(&name)?;

        let data_start = cw.written;
        let mut crc = Crc::new();
        let mut uncomp_total = 0u64;

        if method == 0 {
            loop {
                let n = file.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                uncomp_total += n as u64;
                crc.update(&buf[..n]);
                cw.write_all(&buf[..n])?;
            }
        } else {
            let mut enc = DeflateEncoder::new(&mut cw, Compression::fast());
            loop {
                let n = file.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                uncomp_total += n as u64;
                crc.update(&buf[..n]);
                enc.write_all(&buf[..n])?;
            }
            enc.finish()?;
        }

        let uncomp_size =
            u32::try_from(uncomp_total).map_err(|_| too_large("file too large for zip"))?;
        let comp_size =
            u32::try_from(cw.written - data_start).map_err(|_| too_large("entry too large for zip"))?;
        let crc_sum = crc.sum();

        // Data descriptor (PK\x07\x08).
        cw.write_all(&0x0807_4b50u32.to_le_bytes())?;
        cw.write_all(&crc_sum.to_le_bytes())?;
        cw.write_all(&comp_size.to_le_bytes())?;
        cw.write_all(&uncomp_size.to_le_bytes())?;

        central.push(Central {
            name,
            method,
            crc: crc_sum,
            comp_size,
            uncomp_size,
            local_offset,
        });
    }

    let cd_offset = u32::try_from(cw.written).map_err(|_| too_large("archive too large"))?;
    for c in &central {
        let name_len = c.name.len() as u16;
        // Central directory header (PK\x01\x02)
        cw.write_all(&0x0201_4b50u32.to_le_bytes())?;
        cw.write_all(&20u16.to_le_bytes())?; // version made by
        cw.write_all(&20u16.to_le_bytes())?; // version needed
        cw.write_all(&ZIP_FLAGS_UTF8_DESCRIPTOR.to_le_bytes())?;
        cw.write_all(&c.method.to_le_bytes())?;
        cw.write_all(&0u16.to_le_bytes())?;
        cw.write_all(&0x5421u16.to_le_bytes())?;
        cw.write_all(&c.crc.to_le_bytes())?;
        cw.write_all(&c.comp_size.to_le_bytes())?;
        cw.write_all(&c.uncomp_size.to_le_bytes())?;
        cw.write_all(&name_len.to_le_bytes())?;
        cw.write_all(&0u16.to_le_bytes())?; // extra
        cw.write_all(&0u16.to_le_bytes())?; // comment
        cw.write_all(&0u16.to_le_bytes())?; // disk start
        cw.write_all(&0u16.to_le_bytes())?; // internal attr
        cw.write_all(&0u32.to_le_bytes())?; // external attr
        cw.write_all(&c.local_offset.to_le_bytes())?;
        cw.write_all(&c.name)?;
    }
    let cd_size = u32::try_from(cw.written)
        .map_err(|_| too_large("archive too large"))?
        - cd_offset;
    let count = u16::try_from(central.len()).map_err(|_| too_large("too many files"))?;

    // End of central directory (PK\x05\x06)
    cw.write_all(&0x0605_4b50u32.to_le_bytes())?;
    cw.write_all(&0u16.to_le_bytes())?;
    cw.write_all(&0u16.to_le_bytes())?;
    cw.write_all(&count.to_le_bytes())?;
    cw.write_all(&count.to_le_bytes())?;
    cw.write_all(&cd_size.to_le_bytes())?;
    cw.write_all(&cd_offset.to_le_bytes())?;
    cw.write_all(&0u16.to_le_bytes())?;
    cw.flush()?;

    Ok(())
}

/// Streams a PKZIP archive over a bounded channel without buffering the whole archive in memory.
pub fn stream_zip(
    entries: Vec<(String, PathBuf)>,
) -> impl Stream<Item = io::Result<Bytes>> + Send + 'static {
    let (tx, rx) = tokio::sync::mpsc::channel::<io::Result<Bytes>>(8);
    tokio::task::spawn_blocking(move || {
        let mut writer = ChannelWriter { tx: tx.clone() };
        if let Err(err) = write_zip(&entries, &mut writer) {
            let _ = tx.blocking_send(Err(err));
        }
    });
    futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    })
}

/// Builds an in-memory ZIP archive from `(archive_path, blob_file_path)` pairs.
#[allow(dead_code)]
pub fn build_zip(entries: &[(String, PathBuf)]) -> io::Result<Vec<u8>> {
    let mut out = Vec::new();
    write_zip(entries, &mut out)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::read::DeflateDecoder;
    use futures_util::StreamExt;

    #[test]
    fn builds_valid_zip_with_stored_and_deflated_entries() {
        let dir = std::env::temp_dir().join(format!("dar-zip-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let a = dir.join("a.txt");
        let b = dir.join("b.txt");
        let long = "Dar personal cloud file archive test line.\n".repeat(40);
        std::fs::write(&a, b"hi").unwrap();
        std::fs::write(&b, long.as_bytes()).unwrap();

        let bytes = build_zip(&[
            ("a.txt".into(), a.clone()),
            ("nested/b.txt".into(), b.clone()),
        ])
        .unwrap();
        assert_eq!(&bytes[0..4], b"PK\x03\x04");
        assert_eq!(
            u16::from_le_bytes([bytes[6], bytes[7]]),
            ZIP_FLAGS_UTF8_DESCRIPTOR
        );
        // Verify EOCD at end of buffer with 2 entries.
        let eocd = bytes.len() - 22;
        assert_eq!(&bytes[eocd..eocd + 4], b"PK\x05\x06");
        assert_eq!(u16::from_le_bytes([bytes[eocd + 10], bytes[eocd + 11]]), 2);
        let cd_offset =
            u32::from_le_bytes(bytes[eocd + 16..eocd + 20].try_into().unwrap()) as usize;
        assert_eq!(&bytes[cd_offset..cd_offset + 4], b"PK\x01\x02");

        // Verify second central directory entry metadata & deflated payload round-trip.
        let second_local = bytes
            .windows(4)
            .enumerate()
            .skip(1)
            .find(|(_, w)| *w == b"PK\x03\x04")
            .unwrap()
            .0;
        let method = u16::from_le_bytes([bytes[second_local + 8], bytes[second_local + 9]]);
        assert_eq!(method, 8);
        let name_len =
            u16::from_le_bytes([bytes[second_local + 26], bytes[second_local + 27]]) as usize;
        let payload_start = second_local + 30 + name_len;
        let second_cd = bytes[cd_offset..]
            .windows(4)
            .enumerate()
            .skip(1)
            .find(|(_, w)| *w == b"PK\x01\x02")
            .unwrap()
            .0
            + cd_offset;
        let cd_crc = u32::from_le_bytes(bytes[second_cd + 16..second_cd + 20].try_into().unwrap());
        let comp_len =
            u32::from_le_bytes(bytes[second_cd + 20..second_cd + 24].try_into().unwrap()) as usize;
        let uncomp_len =
            u32::from_le_bytes(bytes[second_cd + 24..second_cd + 28].try_into().unwrap()) as usize;
        assert_eq!(uncomp_len, long.len());
        let desc_start = payload_start + comp_len;
        assert_eq!(&bytes[desc_start..desc_start + 4], b"PK\x07\x08");
        assert_eq!(
            u32::from_le_bytes(bytes[desc_start + 4..desc_start + 8].try_into().unwrap()),
            cd_crc
        );
        let mut expected_crc = Crc::new();
        expected_crc.update(long.as_bytes());
        assert_eq!(cd_crc, expected_crc.sum());

        let mut dec = DeflateDecoder::new(&bytes[payload_start..desc_start]);
        let mut unpacked = String::new();
        dec.read_to_string(&mut unpacked).unwrap();
        assert_eq!(unpacked, long);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn streams_zip_identical_to_build_zip() {
        let dir = std::env::temp_dir().join(format!("dar-zip-stream-{}", crate::auth::uuid()));
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("a.txt");
        let b = dir.join("b.txt");
        std::fs::write(&a, b"small").unwrap();
        std::fs::write(&b, "compressible text\n".repeat(20)).unwrap();
        let pairs = vec![("a.txt".into(), a), ("b.txt".into(), b)];
        let expected = build_zip(&pairs).unwrap();

        let mut stream = Box::pin(stream_zip(pairs));
        let mut streamed = Vec::new();
        while let Some(chunk) = stream.next().await {
            streamed.extend_from_slice(&chunk.unwrap());
        }
        assert_eq!(streamed, expected);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
