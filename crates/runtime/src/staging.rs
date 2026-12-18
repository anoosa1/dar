//! Private mutable bytes. The caller authorizes checkout and publishes only
//! the resulting immutable snapshot through a revision-checked transaction.
pub mod workspace;

use crate::blobs::{BlobFile, Blobs, media_source};
use crate::error::{AppError, Result};
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

fn unavailable() -> AppError {
    AppError::new("storageUnavailable", 503)
}

pub fn available(path: &Path) -> Result<u64> {
    let name = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())
        .map_err(|_| AppError::invalid())?;
    let mut info = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: name is NUL terminated. statvfs initializes info on success.
    let stat = unsafe {
        if libc::statvfs(name.as_ptr(), info.as_mut_ptr()) != 0 {
            return Err(unavailable());
        }
        info.assume_init()
    };
    Ok((stat.f_bavail as u64).saturating_mul(stat.f_frsize as u64))
}
/// Clones `src`'s content into `dst` with `ioctl(FICLONE)` (a reflink: shared extents,
/// copy-on-write). Fails with the kernel's error where reflinks are unsupported.
pub fn reflink(src: &File, dst: &File) -> io::Result<()> {
    // SAFETY: both descriptors are open for the duration of the call; FICLONE takes the source
    // descriptor as its argument and writes nothing to user memory.
    let r = unsafe { libc::ioctl(dst.as_raw_fd(), libc::FICLONE as _, src.as_raw_fd()) };
    if r == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

// Reserve only future writes. Once pieces arrive, statvfs accounts for
// their blocks. Dropping a stopped job releases its outstanding estimate.
#[derive(Default, Clone)]
pub struct Space(Arc<Mutex<u64>>);

pub struct Reservation {
    space: Space,
    bytes: u64,
}

impl Space {
    pub fn reserve(&self, path: &Path, bytes: u64) -> Result<Reservation> {
        let mut held = Reservation {
            space: self.clone(),
            bytes: 0,
        };
        held.resize(path, bytes)?;
        Ok(held)
    }
}

impl Reservation {
    pub fn resize(&mut self, path: &Path, bytes: u64) -> Result<()> {
        let mut total = self.space.0.lock().expect("staging space");
        let new = (*total - self.bytes)
            .checked_add(bytes)
            .ok_or_else(unavailable)?;
        if bytes > self.bytes && new > available(path)? {
            return Err(unavailable());
        }
        *total = new;
        self.bytes = bytes;
        Ok(())
    }

    pub fn shrink(&mut self, remaining: u64) {
        let release = self.bytes.saturating_sub(remaining);
        if release > 0 {
            *self.space.0.lock().expect("staging space") -= release;
            self.bytes -= release;
        }
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.shrink(0);
    }
}

/// All components below a managed root are scoped identifiers, never
/// display names, torrent paths or browser-provided filesystem paths.
pub fn directory(base: &Path, components: &[&str]) -> Result<PathBuf> {
    let mut path = base.to_owned();
    for name in components {
        if name.is_empty()
            || name.len() > 128
            || matches!(*name, "." | "..")
            || !name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_'))
        {
            return Err(AppError::invalid());
        }
        path.push(name);
        match fs::DirBuilder::new().mode(0o700).create(&path) {
            Ok(()) => crate::root::sync_directory(path.parent().expect("managed directory"))
                .map_err(|_| unavailable())?,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(_) => return Err(unavailable()),
        }
        if !path.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            return Err(AppError::new("unsafeWorkspace", 409));
        }
    }
    Ok(path)
}

/// A writable checkout must never hard-link the authoritative bytes.
pub async fn checkout(root: &Path, entry: &BlobFile, destination: &Path) -> Result<()> {
    let source = media_source(root, &entry.blob_id)?;
    let size = entry.size as u64;
    let target = destination.to_owned();
    tokio::task::spawn_blocking(move || copy(&source, &target, size))
        .await
        .map_err(|_| AppError::internal())?
        .map_err(|_| unavailable())
}

fn copy(source: &Path, target: &Path, size: u64) -> io::Result<()> {
    let mut src = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(source)?;
    let meta = src.metadata()?;
    if !meta.is_file() || meta.len() != size {
        return Err(io::Error::other("invalid staging source"));
    }
    let mut dst = OpenOptions::new()
        .write(true)
        .mode(0o600)
        .create_new(true)
        .open(target)?;
    if reflink(&src, &dst).is_err() && io::copy(&mut src, &mut dst)? != size {
        return Err(io::Error::other("staging source changed"));
    }
    dst.sync_all()
}

struct Snapshot(PathBuf);
impl Drop for Snapshot {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Freeze under the writer's lock, release it before hashing, and ingest
/// exactly that inode. The upload recovery sweep covers process exits.
pub async fn snapshot(
    blobs: &Blobs,
    uploads: &Path,
    size: u64,
    freeze: impl FnOnce(&Path) -> io::Result<()> + Send + 'static,
) -> Result<String> {
    let path = uploads.join(format!("{}.tmp", crate::root::uuid()));
    let frozen = tokio::task::spawn_blocking(move || {
        let temp = Snapshot(path);
        freeze(&temp.0)?;
        Ok::<_, io::Error>(temp)
    })
    .await
    .map_err(|_| AppError::internal())?
    .map_err(|_| unavailable())?;
    blobs.ingest_file(&frozen.0, size, None).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn competing_jobs_release_only_their_own_remaining_bytes() {
        let root = std::env::temp_dir();
        let space = Space::default();
        let mut first = space.reserve(&root, 100).unwrap();
        let second = space.clone().reserve(&root, 60).unwrap();
        first.shrink(40);
        assert!(first.resize(&root, u64::MAX).is_err());
        assert_eq!(*space.0.lock().unwrap(), 100);
        drop(second);
        assert_eq!(*space.0.lock().unwrap(), 40);
        first.resize(&root, 90).unwrap();
        drop(first);
        assert_eq!(*space.0.lock().unwrap(), 0);
    }
}
