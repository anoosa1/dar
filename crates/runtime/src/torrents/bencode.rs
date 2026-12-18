//! Strict bencode and `.torrent` metainfo: the info hash, name, private flag, trackers and a
//! sanitized file list, and the compact columnar manifest stored as a blob.
//!
//! Names come from the torrent and are untrusted: every path component is checked here, and
//! staging never uses them on disk (see `storage.rs`).

use std::ops::Range;

use serde::{Deserialize, Serialize};

/// The largest `.torrent` accepted.
pub const MAX_METAINFO_BYTES: usize = 32 * 1024 * 1024;
/// The most files a torrent may hold (`MAX_TORRENT_FILES` in the module).
pub const MAX_FILES: usize = 20_000;
/// The deepest folder nesting accepted inside a torrent.
pub const MAX_DEPTH: usize = 32;
const MAX_NESTING: usize = 64;
const MAX_COMPONENT_UNITS: usize = 255;
const MAX_TRACKERS: usize = 200;

#[derive(Debug, Clone, PartialEq)]
pub enum Node<'a> {
    Int(i64),
    Bytes(&'a [u8]),
    List(Vec<Node<'a>>),
    /// Keys in their original order (duplicates are rejected), with each value's byte span.
    Dict(Vec<(&'a [u8], Node<'a>, Range<usize>)>),
}

impl<'a> Node<'a> {
    pub fn get(&self, key: &str) -> Option<&Node<'a>> {
        self.entry(key).map(|(n, _)| n)
    }

    fn entry(&self, key: &str) -> Option<(&Node<'a>, Range<usize>)> {
        match self {
            Node::Dict(entries) => entries
                .iter()
                .find(|(k, _, _)| *k == key.as_bytes())
                .map(|(_, v, span)| (v, span.clone())),
            _ => None,
        }
    }

    fn bytes(&self) -> Option<&'a [u8]> {
        match self {
            Node::Bytes(b) => Some(b),
            _ => None,
        }
    }

    fn int(&self) -> Option<i64> {
        match self {
            Node::Int(i) => Some(*i),
            _ => None,
        }
    }

    fn list(&self) -> Option<&[Node<'a>]> {
        match self {
            Node::List(l) => Some(l),
            _ => None,
        }
    }
}

struct Parser<'a> {
    input: &'a [u8],
    pos: usize,
}

fn bad(message: &str) -> String {
    message.to_owned()
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Result<u8, String> {
        self.input
            .get(self.pos)
            .copied()
            .ok_or_else(|| bad("Truncated torrent file."))
    }

    fn int_until(&mut self, end: u8) -> Result<i64, String> {
        let start = self.pos;
        while self.peek()? != end {
            self.pos += 1;
            if self.pos - start > 20 {
                return Err(bad("Invalid number in torrent file."));
            }
        }
        let text = std::str::from_utf8(&self.input[start..self.pos])
            .map_err(|_| bad("Invalid number in torrent file."))?;
        self.pos += 1;
        let digits = text.strip_prefix('-').unwrap_or(text);
        // Canonical only: no "-0", no leading zeros, no sign but '-'.
        if digits.is_empty()
            || !digits.bytes().all(|b| b.is_ascii_digit())
            || (digits.len() > 1 && digits.starts_with('0'))
            || text == "-0"
        {
            return Err(bad("Invalid number in torrent file."));
        }
        text.parse::<i64>()
            .map_err(|_| bad("Invalid number in torrent file."))
    }

    fn node(&mut self, depth: usize) -> Result<Node<'a>, String> {
        if depth > MAX_NESTING {
            return Err(bad("The torrent file nests too deeply."));
        }
        match self.peek()? {
            b'i' => {
                self.pos += 1;
                Ok(Node::Int(self.int_until(b'e')?))
            }
            b'l' => {
                self.pos += 1;
                let mut items = Vec::new();
                while self.peek()? != b'e' {
                    items.push(self.node(depth + 1)?);
                }
                self.pos += 1;
                Ok(Node::List(items))
            }
            b'd' => {
                self.pos += 1;
                let mut entries: Vec<(&'a [u8], Node<'a>, Range<usize>)> = Vec::new();
                while self.peek()? != b'e' {
                    let key = match self.node(depth + 1)? {
                        Node::Bytes(k) => k,
                        _ => return Err(bad("Invalid dictionary key in torrent file.")),
                    };
                    if entries.iter().any(|(k, _, _)| *k == key) {
                        return Err(bad("Duplicate dictionary key in torrent file."));
                    }
                    let start = self.pos;
                    let value = self.node(depth + 1)?;
                    entries.push((key, value, start..self.pos));
                }
                self.pos += 1;
                Ok(Node::Dict(entries))
            }
            b'0'..=b'9' => {
                let len = self.int_until(b':')?;
                let len = usize::try_from(len).map_err(|_| bad("Invalid string length."))?;
                let end = self
                    .pos
                    .checked_add(len)
                    .filter(|e| *e <= self.input.len())
                    .ok_or_else(|| bad("Truncated torrent file."))?;
                let bytes = &self.input[self.pos..end];
                self.pos = end;
                Ok(Node::Bytes(bytes))
            }
            _ => Err(bad("Invalid torrent file.")),
        }
    }
}

/// Decodes one complete bencoded value; trailing bytes are an error.
pub fn decode(input: &[u8]) -> Result<Node<'_>, String> {
    let mut parser = Parser { input, pos: 0 };
    let node = parser.node(0)?;
    if parser.pos != input.len() {
        return Err(bad("Unexpected data after the torrent."));
    }
    Ok(node)
}

/// Appends a bencoded byte string.
pub fn encode_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(bytes.len().to_string().as_bytes());
    out.push(b':');
    out.extend_from_slice(bytes);
}

/// One file of a torrent, as Dar shows and commits it.
#[derive(Debug, Clone, PartialEq)]
pub struct TorrentFile {
    /// Folder names from the torrent's root, then the file name.
    pub parts: Vec<String>,
    pub size: u64,
}

/// A parsed `.torrent`.
#[derive(Debug, Clone)]
pub struct Metainfo {
    /// The v1 (SHA-1) info hash in lowercase hex.
    pub info_hash: String,
    pub name: String,
    pub private: bool,
    pub trackers: Vec<String>,
    /// The torrent's real files, in its order, without BEP-47 padding files.
    pub files: Vec<TorrentFile>,
    /// For each file, its index among all of the torrent's files (padding included): the index
    /// the engine uses.
    pub engine_index: Vec<usize>,
    pub total_bytes: u64,
    /// The info dictionary's exact bytes.
    pub info_span: Range<usize>,
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// A file or folder name from a torrent: rejected when empty, ".", "..", over-long, or holding
/// a separator, a backslash, NUL or another control character.
pub fn check_component(raw: &str) -> Result<String, String> {
    let name = raw.trim();
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.encode_utf16().count() > MAX_COMPONENT_UNITS
        || name
            .chars()
            .any(|c| (c as u32) < 0x20 || c == '\u{7f}' || c == '/' || c == '\\')
    {
        return Err(bad("The torrent names an unsafe file path."));
    }
    Ok(name.to_owned())
}

fn utf8_or_raw<'a>(dict: &Node<'a>, key: &str) -> Option<&'a [u8]> {
    dict.get(&format!("{key}.utf-8"))
        .and_then(Node::bytes)
        .or_else(|| dict.get(key).and_then(Node::bytes))
}

/// Trackers in tier order, deduplicated (`announce-list`, else `announce`).
fn trackers_of(root: &Node<'_>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut push = |b: &[u8]| {
        if let Ok(url) = std::str::from_utf8(b) {
            let url = url.trim();
            if !url.is_empty() && url.len() <= 2048 && !out.iter().any(|u| u == url) {
                out.push(url.to_owned());
            }
        }
    };
    if let Some(tiers) = root.get("announce-list").and_then(Node::list) {
        for tier in tiers {
            for url in tier.list().unwrap_or_default() {
                if let Some(b) = url.bytes() {
                    push(b);
                }
            }
        }
    }
    if let Some(b) = root.get("announce").and_then(Node::bytes) {
        push(b);
    }
    out.truncate(MAX_TRACKERS);
    out
}

/// Parses and checks a `.torrent`.
pub fn parse_metainfo(bytes: &[u8]) -> Result<Metainfo, String> {
    if bytes.len() > MAX_METAINFO_BYTES {
        return Err(bad("The torrent file is larger than 32 MiB."));
    }
    let root = decode(bytes)?;
    let (info, info_span) = root
        .entry("info")
        .ok_or_else(|| bad("The torrent file has no info dictionary."))?;
    if !matches!(info, Node::Dict(_)) {
        return Err(bad("The torrent file has no info dictionary."));
    }
    if info.get("pieces").and_then(Node::bytes).is_none() {
        // BitTorrent v2-only torrents have no v1 piece hashes; the engine needs them.
        return Err(bad("BitTorrent v2-only torrents are not supported."));
    }
    let piece_length = info.get("piece length").and_then(Node::int).unwrap_or(0);
    if piece_length <= 0 {
        return Err(bad("The torrent file has an invalid piece length."));
    }
    let name_raw = utf8_or_raw(info, "name").ok_or_else(|| bad("The torrent has no name."))?;
    let name = text(name_raw).trim().to_owned();
    let private = info.get("private").and_then(Node::int) == Some(1);
    // The engine parses it the same way and agrees on the hash and every file length.
    let engine = librqbit_core::torrent_metainfo::torrent_from_bytes(bytes)
        .map_err(|_| bad("Invalid torrent file."))?;
    let info_hash = engine.info_hash.as_string();
    let engine_view = engine
        .info
        .data
        .validate()
        .map_err(|_| bad("Invalid torrent file."))?;
    let engine_file_lengths: Vec<u64> = engine_view.iter_file_lengths().collect();

    let mut files = Vec::new();
    let mut engine_index = Vec::new();
    let mut engine_lengths = Vec::new();
    let mut total_bytes = 0u64;
    let length_of = |n: Option<&Node<'_>>| -> Result<u64, String> {
        n.and_then(Node::int)
            .and_then(|l| u64::try_from(l).ok())
            .ok_or_else(|| bad("The torrent file has an invalid file length."))
    };
    match info.get("files") {
        None => {
            // A single file named after the torrent.
            let size = length_of(info.get("length"))?;
            files.push(TorrentFile {
                parts: vec![check_component(&name)?],
                size,
            });
            engine_index.push(0);
            engine_lengths.push(size);
            total_bytes = size;
        }
        Some(Node::List(list)) => {
            if list.len() > MAX_FILES * 2 {
                return Err(bad("The torrent holds more than 20,000 files."));
            }
            for (index, file) in list.iter().enumerate() {
                let attr = file.get("attr").and_then(Node::bytes).unwrap_or_default();
                let size = length_of(file.get("length"))?;
                engine_lengths.push(size);
                if attr.contains(&b'p') {
                    continue;
                }
                if attr.contains(&b'l') {
                    return Err(bad("The torrent holds symbolic links."));
                }
                let path = match file.get("path.utf-8").or_else(|| file.get("path")) {
                    Some(Node::List(p)) => p,
                    _ => return Err(bad("The torrent names an unsafe file path.")),
                };
                if path.is_empty() || path.len() > MAX_DEPTH {
                    return Err(bad("The torrent nests folders too deeply."));
                }
                let parts = path
                    .iter()
                    .map(|p| {
                        p.bytes()
                            .ok_or_else(|| bad("The torrent names an unsafe file path."))
                            .and_then(|b| check_component(&text(b)))
                    })
                    .collect::<Result<Vec<String>, String>>()?;
                files.push(TorrentFile { parts, size });
                engine_index.push(index);
                total_bytes = total_bytes
                    .checked_add(size)
                    .ok_or_else(|| bad("The torrent file has an invalid file length."))?;
                if files.len() > MAX_FILES {
                    return Err(bad("The torrent holds more than 20,000 files."));
                }
            }
            if files.is_empty() {
                return Err(bad("The torrent holds no files."));
            }
        }
        Some(_) => return Err(bad("The torrent file has an invalid file list.")),
    }
    if engine_file_lengths != engine_lengths {
        return Err(bad("Invalid torrent file."));
    }
    Ok(Metainfo {
        info_hash,
        name: if name.is_empty() {
            files[0].parts[0].clone()
        } else {
            name
        },
        private,
        trackers: trackers_of(&root),
        files,
        engine_index,
        total_bytes,
        info_span,
    })
}

/// A torrent file with only its info dictionary: the engine gets trackers separately, after
/// the address check.
pub fn bare_torrent(bytes: &[u8], info_span: &Range<usize>) -> Vec<u8> {
    let mut out = Vec::with_capacity(info_span.len() + 16);
    out.push(b'd');
    encode_bytes(&mut out, b"info");
    out.extend_from_slice(&bytes[info_span.clone()]);
    out.push(b'e');
    out
}

/// The compact file list: folder paths once (`dirs[0]` is the root, ""), then each file as
/// `[dirIndex, name, size]` in torrent order.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    pub dirs: Vec<String>,
    pub files: Vec<(u32, String, u64)>,
}

impl Manifest {
    pub fn build(files: &[TorrentFile]) -> Manifest {
        let mut dirs = vec![String::new()];
        let mut index: std::collections::HashMap<String, u32> =
            std::collections::HashMap::from([(String::new(), 0)]);
        let mut out = Vec::with_capacity(files.len());
        for file in files {
            let (folders, leaf) = file.parts.split_at(file.parts.len() - 1);
            let dir = folders.join("/");
            let at = match index.get(&dir) {
                Some(i) => *i,
                None => {
                    let i = dirs.len() as u32;
                    dirs.push(dir.clone());
                    index.insert(dir, i);
                    i
                }
            };
            out.push((at, leaf[0].clone(), file.size));
        }
        Manifest { dirs, files: out }
    }

    /// The path of file `index` from the torrent's root ("disc/a.iso").
    pub fn relative_path(&self, index: usize) -> Option<String> {
        let (dir, name, _) = self.files.get(index)?;
        let dir = self.dirs.get(*dir as usize)?;
        Some(if dir.is_empty() {
            name.clone()
        } else {
            format!("{dir}/{name}")
        })
    }

    pub fn total_bytes(&self) -> u64 {
        self.files.iter().map(|f| f.2).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn torrent(info: &str, extra: &str) -> Vec<u8> {
        format!("d{extra}4:info{info}e").into_bytes()
    }

    const PIECES: &str = "6:pieces20:aaaaaaaaaaaaaaaaaaaa";

    #[test]
    fn strict_bencode() {
        assert_eq!(decode(b"i42e").unwrap(), Node::Int(42));
        assert_eq!(decode(b"i-3e").unwrap(), Node::Int(-3));
        for bad in [
            &b"i-0e"[..],
            b"i03e",
            b"ie",
            b"i1",
            b"3:ab",
            b"d1:ai1e1:ai2ee",
            b"di1ei2ee",
            b"le junk",
            b"i1ei2e",
            b"x",
        ] {
            assert!(decode(bad).is_err(), "{:?}", String::from_utf8_lossy(bad));
        }
        let deep = "l".repeat(MAX_NESTING + 2) + &"e".repeat(MAX_NESTING + 2);
        assert!(decode(deep.as_bytes()).is_err());
    }

    #[test]
    fn single_file_torrent() {
        let info = format!("d6:lengthi5e4:name5:a.iso12:piece lengthi16384e{PIECES}7:privatei1ee");
        let bytes = torrent(&info, "8:announce25:http://t.example/announce");
        let meta = parse_metainfo(&bytes).unwrap();
        assert_eq!(meta.name, "a.iso");
        assert!(meta.private);
        assert_eq!(meta.trackers, vec!["http://t.example/announce"]);
        assert_eq!(
            meta.files,
            vec![TorrentFile {
                parts: vec!["a.iso".into()],
                size: 5
            }]
        );
        assert_eq!(&bytes[meta.info_span.clone()], info.as_bytes());
        assert_eq!(meta.info_hash.len(), 40);
        assert!(meta.info_hash.bytes().all(|b| b.is_ascii_hexdigit()));
        let bare = bare_torrent(&bytes, &meta.info_span);
        let again = parse_metainfo(&bare).unwrap();
        assert_eq!(again.info_hash, meta.info_hash);
        assert!(again.trackers.is_empty());
    }

    #[test]
    fn multi_file_manifest_skips_padding() {
        let files = "ld6:lengthi3e4:pathl4:disc5:a.isoeed4:attr1:p6:lengthi9e4:pathl4:.pad1:9eed6:lengthi4e4:pathl4:disc3:sub5:b.txteed6:lengthi1e4:pathl1:ceee";
        let info = format!("d5:files{files}4:name5:Linux12:piece lengthi16384e{PIECES}e");
        let meta = parse_metainfo(&torrent(&info, "")).unwrap();
        assert_eq!(meta.files.len(), 3);
        assert_eq!(meta.engine_index, vec![0, 2, 3]);
        assert_eq!(meta.total_bytes, 8);
        let m = Manifest::build(&meta.files);
        assert_eq!(m.dirs, vec!["", "disc", "disc/sub"]);
        assert_eq!(
            m.files,
            vec![
                (1, "a.iso".into(), 3),
                (2, "b.txt".into(), 4),
                (0, "c".into(), 1)
            ]
        );
        assert_eq!(m.relative_path(1).unwrap(), "disc/sub/b.txt");
        assert_eq!(m.relative_path(2).unwrap(), "c");
        assert_eq!(m.total_bytes(), 8);
    }

    #[test]
    fn unsafe_paths_are_rejected() {
        for path in [
            "l2:..e",
            "l1:.e",
            "l0:e",
            "le",
            "l3:a\\be",
            "l3:a/be",
            "l3:a\0be",
            "l2:a\x01e",
        ] {
            let info = format!(
                "d5:filesld6:lengthi1e4:path{path}ee4:name1:x12:piece lengthi16384e{PIECES}e"
            );
            assert!(
                parse_metainfo(&torrent(&info, "")).is_err(),
                "{path:?} should be rejected"
            );
        }
        let deep = format!("l{}e", "1:a".repeat(MAX_DEPTH + 1));
        let info =
            format!("d5:filesld6:lengthi1e4:path{deep}ee4:name1:x12:piece lengthi16384e{PIECES}e");
        assert!(parse_metainfo(&torrent(&info, "")).is_err());
        let link = format!(
            "d5:filesld4:attr1:l6:lengthi0e4:pathl1:aeee4:name1:x12:piece lengthi16384e{PIECES}e"
        );
        assert!(parse_metainfo(&torrent(&link, "")).is_err());
        let v2_only = "d4:name1:x12:piece lengthi16384e12:meta versioni2ee";
        assert!(parse_metainfo(&torrent(v2_only, "")).is_err());
    }

    #[test]
    fn file_count_is_bounded() {
        let mut files = String::from("l");
        for i in 0..=MAX_FILES {
            let n = i.to_string();
            files.push_str(&format!("d6:lengthi1e4:pathl{}:{n}ee", n.len()));
        }
        files.push('e');
        let info = format!("d5:files{files}4:name1:x12:piece lengthi16384e{PIECES}e");
        assert!(parse_metainfo(&torrent(&info, "")).is_err());
    }
}
