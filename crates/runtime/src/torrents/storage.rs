//! Staging for the engine (`DarStagingStorage`) and the zero-copy commit into blobs.
//!
//! Each torrent stages under `<DAR_ROOT>/torrents/<ownerId>/<torrentId>/data/`, one file per
//! engine file index (`00042`): names from the torrent never reach the disk, so no path in a
//! torrent can escape, collide or exceed a depth. Open descriptors are pooled (at most
//! [`MAX_OPEN`], least recently used closed first) so very large torrents never hit `EMFILE`.
//!
//! A committed file may share its inode with `blobs/<sha256>` (a hard link on filesystems
//! without reflinks). Such a file is only ever read through a read-only descriptor; a write
//! to it first copies it to a fresh inode and renames that over the staging name, so the blob
//! is never changed in place.

use std::collections::{HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::unix::fs::{FileExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::Context;
use librqbit::storage::{BoxStorageFactory, StorageFactory, StorageFactoryExt, TorrentStorage};
use librqbit::{ManagedTorrentShared, TorrentMetadata};

use crate::blobs::Blobs;
use crate::error::Result;

/// The most descriptors one torrent keeps open.
pub const MAX_OPEN: usize = 128;

struct Slot {
    file: Arc<File>,
    writable: bool,
    used: u64,
}

#[derive(Default)]
struct Pool {
    tick: u64,
    open: HashMap<usize, Slot>,
}

/// One torrent's staging directory.
pub struct Staging {
    data: PathBuf,
    /// Engine file indices whose content is in blobs (possibly as the same inode).
    committed: Mutex<HashSet<usize>>,
    pool: Mutex<Pool>,
}

use crate::staging::reflink;

fn private_file(path: &Path, write: bool) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options
        .read(true)
        .custom_flags(crate::root::libc_nofollow() | libc::O_CLOEXEC);
    if write {
        options.write(true).create(true).truncate(false).mode(0o600);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    Ok(file)
}

impl Staging {
    /// The staging directory for a torrent's data, created private.
    pub fn open(data: PathBuf) -> io::Result<Arc<Staging>> {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&data)?;
        let m = std::fs::symlink_metadata(&data)?;
        if !m.is_dir() || m.file_type().is_symlink() {
            return Err(io::Error::other("Unsafe staging directory."));
        }
        Ok(Arc::new(Staging {
            data,
            committed: Mutex::new(HashSet::new()),
            pool: Mutex::new(Pool::default()),
        }))
    }

    /// The staging name of engine file `index`.
    pub fn path(&self, index: usize) -> PathBuf {
        self.data.join(format!("{index:05}"))
    }

    pub fn is_committed(&self, index: usize) -> bool {
        self.committed.lock().expect("committed").contains(&index)
    }

    /// From now on the file is read-only: its open descriptors close, and a later write goes to
    /// a fresh inode.
    pub fn mark_committed(&self, index: usize) {
        self.committed.lock().expect("committed").insert(index);
        self.pool.lock().expect("pool").open.remove(&index);
    }

    /// Closes every pooled descriptor.
    pub fn close_all(&self) {
        self.pool.lock().expect("pool").open.clear();
    }

    #[cfg(test)]
    pub fn open_count(&self) -> usize {
        self.pool.lock().expect("pool").open.len()
    }

    /// Moves a file that may share its inode with a blob onto an inode of its own: the content
    /// is reflinked or copied into a new file, which then replaces the staging name.
    fn detach(&self, index: usize) -> io::Result<()> {
        let path = self.path(index);
        let source = match private_file(&path, false) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                self.committed.lock().expect("committed").remove(&index);
                return Ok(());
            }
            Err(e) => return Err(e),
        };
        let temp = self
            .data
            .join(format!(".{index:05}.{}.cow", crate::root::uuid()));
        let result = (|| {
            let target = OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .mode(0o600)
                .custom_flags(crate::root::libc_nofollow())
                .open(&temp)?;
            if reflink(&source, &target).is_err() {
                let mut reader = &source;
                let mut writer = &target;
                io::copy(&mut reader, &mut writer)?;
            }
            target.set_len(source.metadata()?.len())?;
            std::fs::rename(&temp, &path)
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&temp);
        }
        result?;
        self.committed.lock().expect("committed").remove(&index);
        Ok(())
    }

    fn handle(&self, pool: &mut Pool, index: usize, write: bool) -> io::Result<Arc<File>> {
        pool.tick += 1;
        let tick = pool.tick;
        if let Some(slot) = pool.open.get_mut(&index)
            && (slot.writable || !write)
        {
            slot.used = tick;
            return Ok(slot.file.clone());
        }
        pool.open.remove(&index);
        let path = self.path(index);
        if write {
            let shared = self.is_committed(index)
                || std::fs::symlink_metadata(&path).is_ok_and(|m| m.nlink() > 1);
            if shared {
                self.detach(index)?;
            }
        }
        let file = Arc::new(private_file(&path, write)?);
        if pool.open.len() >= MAX_OPEN
            && let Some(oldest) = pool
                .open
                .iter()
                .min_by_key(|(_, s)| s.used)
                .map(|(i, _)| *i)
        {
            pool.open.remove(&oldest);
        }
        pool.open.insert(
            index,
            Slot {
                file: file.clone(),
                writable: write,
                used: tick,
            },
        );
        Ok(file)
    }

    pub fn read_at(&self, index: usize, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let file = self.handle(&mut self.pool.lock().expect("pool"), index, false)?;
        file.read_exact_at(buf, offset)
    }

    pub fn write_at(&self, index: usize, offset: u64, buf: &[u8]) -> io::Result<()> {
        let mut pool = self.pool.lock().expect("pool");
        self.handle(&mut pool, index, true)?
            .write_all_at(buf, offset)
    }

    pub fn ensure_len(&self, index: usize, len: u64) -> io::Result<()> {
        let mut pool = self.pool.lock().expect("pool");
        if std::fs::symlink_metadata(self.path(index)).is_ok_and(|m| m.is_file() && m.len() == len)
        {
            return Ok(());
        }
        self.handle(&mut pool, index, true)?.set_len(len)
    }

    /// Unlinks a staging file (a blob sharing its inode keeps its own name and content).
    pub fn remove(&self, index: usize) -> io::Result<()> {
        let mut pool = self.pool.lock().expect("pool");
        pool.open.remove(&index);
        self.committed.lock().expect("committed").remove(&index);
        match std::fs::remove_file(self.path(index)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    /// Pin the completed inode before releasing the writer lock. Rechecks can
    /// replace the staging name while the snapshot is being hashed.
    fn snapshot(&self, index: usize, size: u64, temp: &Path) -> io::Result<()> {
        let mut pool = self.pool.lock().expect("pool");
        pool.open.remove(&index);
        let path = self.path(index);
        let source = private_file(&path, size == 0)?;
        if source.metadata()?.len() != size {
            return Err(io::Error::other("staged file has the wrong size"));
        }
        let target = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(crate::root::libc_nofollow())
            .open(temp)?;
        if reflink(&source, &target).is_err() {
            drop(target);
            std::fs::remove_file(temp)?;
            std::fs::hard_link(&path, temp)?;
        }
        self.committed.lock().expect("committed").insert(index);
        Ok(())
    }
}

/// The storage factory handed to the engine for one torrent.
#[derive(Clone)]
pub struct DarStagingFactory {
    pub staging: Arc<Staging>,
}

impl StorageFactory for DarStagingFactory {
    type Storage = DarStagingStorage;

    fn create(
        &self,
        _shared: &ManagedTorrentShared,
        _metadata: &TorrentMetadata,
    ) -> anyhow::Result<DarStagingStorage> {
        Ok(DarStagingStorage {
            staging: self.staging.clone(),
            live: AtomicBool::new(true),
        })
    }

    fn clone_box(&self) -> BoxStorageFactory {
        self.clone().boxed()
    }
}

/// The engine's view of one torrent's staging. `take` hands the staging to a new value and
/// leaves this one inert, as the engine expects when it pauses a torrent.
pub struct DarStagingStorage {
    staging: Arc<Staging>,
    live: AtomicBool,
}

impl DarStagingStorage {
    fn staging(&self) -> anyhow::Result<&Staging> {
        anyhow::ensure!(self.live.load(Ordering::Acquire), "storage was handed over");
        Ok(&self.staging)
    }
}

impl TorrentStorage for DarStagingStorage {
    fn init(
        &mut self,
        _shared: &ManagedTorrentShared,
        _metadata: &TorrentMetadata,
    ) -> anyhow::Result<()> {
        // The directory exists (Staging::open); files appear on first write.
        Ok(())
    }

    fn pread_exact(&self, file_id: usize, offset: u64, buf: &mut [u8]) -> anyhow::Result<()> {
        self.staging()?
            .read_at(file_id, offset, buf)
            .with_context(|| format!("reading staged file {file_id}"))
    }

    fn pwrite_all(&self, file_id: usize, offset: u64, buf: &[u8]) -> anyhow::Result<()> {
        self.staging()?
            .write_at(file_id, offset, buf)
            .with_context(|| format!("writing staged file {file_id}"))
    }

    fn remove_file(&self, file_id: usize, _filename: &Path) -> anyhow::Result<()> {
        Ok(self.staging()?.remove(file_id)?)
    }

    fn remove_directory_if_empty(&self, _path: &Path) -> anyhow::Result<()> {
        // Staging is flat and owned by Dar, which removes it with the torrent.
        Ok(())
    }

    fn ensure_file_length(&self, file_id: usize, length: u64) -> anyhow::Result<()> {
        Ok(self.staging()?.ensure_len(file_id, length)?)
    }

    fn take(&self) -> anyhow::Result<Box<dyn TorrentStorage>> {
        self.staging()?;
        let staging = self.staging.clone();
        self.live.store(false, Ordering::Release);
        Ok(Box::new(DarStagingStorage {
            staging,
            live: AtomicBool::new(true),
        }))
    }
}

/// Hash and publish the same snapshot. Upload recovery owns abandoned snapshots.
pub async fn commit_file(
    blobs: &Blobs,
    uploads: &Path,
    staging: &Arc<Staging>,
    index: usize,
    size: u64,
) -> Result<String> {
    let staging = staging.clone();
    crate::staging::snapshot(blobs, uploads, size, move |path| {
        staging.snapshot(index, size, path)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dar-staging-{name}-{}", crate::root::uuid()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn pool_stays_bounded() {
        let root = temp_root("pool");
        let s = Staging::open(root.join("data")).unwrap();
        for i in 0..(MAX_OPEN * 3) {
            s.write_at(i, 0, b"x").unwrap();
        }
        assert!(s.open_count() <= MAX_OPEN);
        let mut b = [0u8; 1];
        s.read_at(0, 0, &mut b).unwrap();
        assert_eq!(&b, b"x");
        assert!(s.read_at(MAX_OPEN * 3, 0, &mut b).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn writes_never_reach_a_linked_inode() {
        let root = temp_root("cow");
        let s = Staging::open(root.join("data")).unwrap();
        s.write_at(3, 0, b"hello").unwrap();
        let blob = root.join("blob");
        std::fs::hard_link(s.path(3), &blob).unwrap();
        s.mark_committed(3);
        let mut b = [0u8; 5];
        s.read_at(3, 0, &mut b).unwrap();
        assert_eq!(&b, b"hello");
        // A recheck rewriting part of the file: the copy changes, the blob does not.
        s.write_at(3, 0, b"J").unwrap();
        assert_eq!(std::fs::read(&blob).unwrap(), b"hello");
        assert_eq!(std::fs::read(s.path(3)).unwrap(), b"Jello");
        assert!(!s.is_committed(3));
        // An uncommitted file linked elsewhere is detected by its link count too.
        s.write_at(4, 0, b"abc").unwrap();
        std::fs::hard_link(s.path(4), root.join("other")).unwrap();
        s.close_all();
        s.write_at(4, 1, b"Z").unwrap();
        assert_eq!(std::fs::read(root.join("other")).unwrap(), b"abc");
        // Lengths already right are left alone.
        s.mark_committed(3);
        std::fs::hard_link(s.path(3), root.join("again")).unwrap();
        s.ensure_len(3, 5).unwrap();
        assert!(s.is_committed(3));
        s.remove(3).unwrap();
        assert_eq!(std::fs::read(root.join("again")).unwrap(), b"Jello");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn commit_stores_the_digest() {
        let root = crate::root::open_root(&temp_root("commit").join("root")).unwrap();
        let blobs = Blobs::open(&root).unwrap();
        let s = Staging::open(root.join("torrents/u/t/data")).unwrap();
        // Recheck after the snapshot, before the digest worker finishes.
        s.write_at(1, 0, b"first").unwrap();
        let pending = root.join(format!("uploads/{}.tmp", crate::root::uuid()));
        s.snapshot(1, 5, &pending).unwrap();
        s.write_at(1, 0, b"other").unwrap();
        assert_eq!(std::fs::read(&pending).unwrap(), b"first");
        blobs.recover().await.unwrap();
        assert_eq!(std::fs::read(s.path(1)).unwrap(), b"other");
        s.write_at(0, 0, b"hello").unwrap();
        let digest = commit_file(&blobs, &root.join("uploads"), &s, 0, 5)
            .await
            .unwrap();
        assert_eq!(
            digest,
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );
        assert_eq!(
            std::fs::read(blobs.path(&digest).unwrap()).unwrap(),
            b"hello"
        );
        assert!(s.is_committed(0));
        // Re-downloading over it leaves the blob intact.
        s.write_at(0, 0, b"y").unwrap();
        assert_eq!(
            std::fs::read(blobs.path(&digest).unwrap()).unwrap(),
            b"hello"
        );
        assert!(
            commit_file(&blobs, &root.join("uploads"), &s, 0, 9)
                .await
                .is_err()
        );
        let empty = commit_file(&blobs, &root.join("uploads"), &s, 7, 0)
            .await
            .unwrap();
        assert_eq!(
            empty,
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(std::fs::read_dir(root.join("uploads")).unwrap().count(), 0);
        std::fs::remove_dir_all(root.parent().unwrap()).unwrap();
    }
}
