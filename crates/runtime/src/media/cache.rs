//! Everything made from media files: `files/<blob>` holds small derived data (pictures,
//! subtitles, keyframes), `streams/<blob>-<variant>` holds segments, `remote` holds pictures from
//! online providers. All of it can be made again, so none of it is backed up, and the least
//! recently used goes first when it grows past its limit.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use crate::error::{AppError, Result};
use crate::root::uuid;

pub struct Cache {
    root: PathBuf,
    limit: u64,
}

/// Writes a file so that nobody ever sees half of it.
pub async fn write_atomic(file: &Path, data: &[u8]) -> std::io::Result<()> {
    let partial = file.with_file_name(format!(".{}", uuid()));
    tokio::fs::write(&partial, data).await?;
    tokio::fs::rename(&partial, file).await
}

fn plain(name: &str) -> bool {
    !name.is_empty()
        && name.len() < 200
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

async fn make(dir: &Path) -> std::io::Result<()> {
    tokio::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .await
}

fn size_and_use(dir: &Path) -> (u64, SystemTime) {
    let (mut size, mut used) = (0, SystemTime::UNIX_EPOCH);
    let mut open = vec![dir.to_owned()];
    while let Some(d) = open.pop() {
        for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
            let Ok(m) = e.metadata() else { continue };
            if m.is_dir() {
                open.push(e.path());
            } else {
                size += m.len();
                used = used.max(m.modified().unwrap_or(SystemTime::UNIX_EPOCH));
            }
        }
    }
    // A folder is touched when something in it is read.
    let own = std::fs::metadata(dir)
        .and_then(|m| m.modified())
        .unwrap_or(SystemTime::UNIX_EPOCH);
    (size, used.max(own))
}

impl Cache {
    pub async fn open(root: &Path, limit: u64) -> std::io::Result<Self> {
        for name in ["files", "streams", "remote"] {
            make(&root.join(name)).await?;
        }
        Ok(Self {
            root: root.to_owned(),
            limit,
        })
    }

    async fn dir(&self, kind: &str, name: &str) -> Result<PathBuf> {
        if !plain(name) {
            return Err(AppError::invalid());
        }
        let dir = self.root.join(kind).join(name);
        make(&dir).await.map_err(|_| AppError::internal())?;
        touch(&dir);
        Ok(dir)
    }

    pub async fn file_dir(&self, blob_id: &str) -> Result<PathBuf> {
        self.dir("files", blob_id).await
    }

    pub async fn stream_dir(&self, key: &str) -> Result<PathBuf> {
        self.dir("streams", key).await
    }

    pub fn remote(&self, name: &str) -> PathBuf {
        self.root.join("remote").join(name)
    }

    /// Removes the least recently used folders until the cache fits, but none in `busy` and
    /// none used in the last ten minutes. Segments go before the small derived data.
    pub fn trim(&self, busy: &[PathBuf]) {
        let now = SystemTime::now();
        let mut total = size_and_use(&self.root.join("remote")).0;
        let mut found = Vec::new();
        for (order, kind) in [(0, "streams"), (1, "files")] {
            for e in std::fs::read_dir(self.root.join(kind))
                .into_iter()
                .flatten()
                .flatten()
            {
                let path = e.path();
                let (size, used) = size_and_use(&path);
                total += size;
                found.push((order, used, size, path));
            }
        }
        // Descriptions may be kept for half a year, and so may their pictures.
        for e in std::fs::read_dir(self.root.join("remote"))
            .into_iter()
            .flatten()
            .flatten()
        {
            let age = e
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|m| now.duration_since(m).ok());
            if age.is_some_and(|a| a > Duration::from_secs(170 * 86_400)) {
                let _ = std::fs::remove_file(e.path());
            }
        }
        found.sort();
        for (order, used, size, path) in found {
            let age = now.duration_since(used).unwrap_or_default();
            // Segments nobody came back to in a month go even if there is room.
            let old = order == 0 && age > Duration::from_secs(30 * 86_400);
            if total <= self.limit && !old {
                continue;
            }
            if busy.contains(&path) || age < Duration::from_secs(600) {
                continue;
            }
            if std::fs::remove_dir_all(&path).is_ok() {
                total = total.saturating_sub(size);
            }
        }
    }
}

/// Marks a folder as used now.
pub fn touch(dir: &Path) {
    if let Ok(f) = std::fs::File::open(dir) {
        let _ = f.set_modified(SystemTime::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn trims_old_segments_first_and_never_what_is_playing() {
        let root = std::env::temp_dir().join(format!("dar-cache-{}", uuid()));
        let cache = Cache::open(&root, 1500).await.unwrap();
        let mut dirs = Vec::new();
        for (i, (kind, name)) in [
            ("files", "a"),
            ("streams", "b"),
            ("streams", "c"),
            ("streams", "d"),
            ("streams", "e"),
        ]
        .into_iter()
        .enumerate()
        {
            let dir = cache.dir(kind, name).await.unwrap();
            write_atomic(&dir.join("x"), &[0; 1000]).await.unwrap();
            // "e" was just used; the others are hours old, "b" the oldest.
            if name != "e" {
                let at = SystemTime::now() - Duration::from_secs(36_000 - i as u64 * 60);
                std::fs::File::options()
                    .write(true)
                    .open(dir.join("x"))
                    .unwrap()
                    .set_modified(at)
                    .unwrap();
                std::fs::File::open(&dir).unwrap().set_modified(at).unwrap();
            }
            dirs.push(dir);
        }
        cache.trim(&[dirs[1].clone()]);
        let left: Vec<bool> = dirs.iter().map(|d| d.exists()).collect();
        // The busy one and the recent one stay; the small derived data went last.
        assert_eq!(left, [false, true, false, false, true]);
        assert!(cache.dir("files", "../x").await.is_err());
        let _ = std::fs::remove_dir_all(&root);
    }
}
