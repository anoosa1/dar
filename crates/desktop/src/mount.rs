use crate::api::{Api, Entry, Tree};
use crate::{random_id, sync};
use anyhow::{Result, ensure};
use fuser::*;
use nix::unistd::{Gid, Uid};
use serde_json::json;
use std::path::PathBuf;
use std::{
    collections::{BTreeMap, VecDeque},
    ffi::OsStr,
    fs,
    os::unix::fs::FileExt,
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};

const BLOCK: u64 = 1024 * 1024;

struct Draft {
    path: PathBuf,
    file: fs::File,
    entry: Entry,
    epoch: String,
    retry: String,
    dirty: bool,
    failed: bool,
}

struct Cloud {
    writable: bool,
    state: PathBuf,
    handles: BTreeMap<FileHandle, Draft>,
    serial: u64,
    // Replacing a document by rename must check the target as it was
    // when the editor started writing the temporary file.
    generation: u64,
    created: BTreeMap<String, (u64, String)>,
    changed: BTreeMap<(String, String), u64>,
    api: Arc<Api>,
    tree: Tree,
    ids: BTreeMap<String, INodeNo>,
    checked: Instant,
    cache: VecDeque<(String, u64, Vec<u8>)>,
}

impl Cloud {
    fn update(&mut self) -> Result<()> {
        if self.checked.elapsed() < Duration::from_millis(200) {
            return Ok(());
        }
        let next = self.tree.refresh(&self.api)?;
        if next.cursor != self.tree.cursor && !self.created.is_empty() {
            self.generation += 1;
            for (old, new) in [(&self.tree, &next), (&next, &self.tree)] {
                for (id, e) in &old.entries {
                    if new.entries.get(id) != Some(e) {
                        self.changed
                            .insert((e.parent_id.clone(), e.name.clone()), self.generation);
                    }
                }
            }
        }
        self.tree = next;
        for id in self.tree.entries.keys() {
            let ino = INodeNo(self.ids.len() as u64 + 1);
            self.ids.entry(id.clone()).or_insert(ino);
        }
        self.checked = Instant::now();
        Ok(())
    }

    fn get(&self, ino: INodeNo) -> Option<Entry> {
        if ino.0 == 1 {
            return Some(Entry {
                kind: "folder".into(),
                ..Default::default()
            });
        }
        if let Some(d) = self
            .handles
            .values()
            .find(|d| d.entry.revision == 0 && self.ids.get(&d.entry.id) == Some(&ino))
        {
            return Some(d.entry.clone());
        }
        self.tree
            .entries
            .values()
            .find(|e| self.ids[&e.id] == ino)
            .cloned()
    }

    fn child(&self, parent: INodeNo, name: &OsStr) -> Option<Entry> {
        self.tree
            .entries
            .values()
            .chain(
                self.handles
                    .values()
                    .filter(|d| d.entry.revision == 0)
                    .map(|d| &d.entry),
            )
            .find(|e| self.ids.get(&e.parent_id) == Some(&parent) && name == OsStr::new(&e.name))
            .cloned()
    }

    fn attr(&self, e: &Entry) -> FileAttr {
        let dir = e.folder();
        let time = SystemTime::UNIX_EPOCH + Duration::from_millis(e.modified_at);
        FileAttr {
            ino: self.ids[&e.id],
            size: e.size,
            blocks: e.size.div_ceil(512),
            atime: time,
            mtime: time,
            ctime: time,
            crtime: time,
            kind: if dir {
                FileType::Directory
            } else {
                FileType::RegularFile
            },
            perm: (if dir { 0o500 } else { 0o400 }) | if self.writable { 0o200 } else { 0 },
            nlink: if dir { 2 } else { 1 },
            uid: Uid::current().as_raw(),
            gid: Gid::current().as_raw(),
            rdev: 0,
            blksize: 4096,
            flags: 0,
        }
    }

    fn draft(&mut self, e: Entry, truncate: bool) -> Result<FileHandle> {
        ensure!(self.writable && !e.folder(), "read only");
        let (path, file) = sync::stage(&self.state)?;
        if e.revision != 0 && !truncate {
            sync::download(&self.api, &e, &file)?;
            ensure!(
                sync::hash(fs::File::open(&path)?)? == e.blob_id,
                "corrupt download"
            );
        }
        self.serial += 1;
        let handle = FileHandle(self.serial);
        if e.revision == 0 {
            self.created
                .insert(e.id.clone(), (self.generation, self.tree.epoch()?.into()));
        }
        self.handles.insert(
            handle,
            Draft {
                path,
                file,
                entry: e,
                epoch: self.tree.epoch()?.into(),
                dirty: truncate,
                retry: random_id(),
                failed: false,
            },
        );
        Ok(handle)
    }

    fn commit(&mut self, fh: FileHandle) -> Result<()> {
        let Some(d) = self.handles.get_mut(&fh) else {
            return Ok(());
        };
        ensure!(!d.failed, "incomplete draft");
        if !d.dirty {
            return Ok(());
        }
        d.file.sync_all()?;
        ensure!(self.tree.epoch()? == d.epoch, "rescan required");
        let digest = sync::hash(fs::File::open(&d.path)?)?;
        let saved = sync::put(&self.api, &self.tree, &d.entry, &d.path, &digest, &d.retry)?;
        ensure!(
            saved["revision"] == d.entry.revision + 1,
            "unexpected save result"
        );
        d.entry.revision += 1;
        d.entry.blob_id = digest;
        d.entry.size = d.file.metadata()?.len();
        d.dirty = false;
        d.retry = random_id();
        self.checked = Instant::now() - Duration::from_secs(1);
        Ok(())
    }

    fn bytes(&mut self, e: &Entry, mut start: u64, size: u32) -> Result<Vec<u8>> {
        let end = (start + size as u64).min(e.size);
        if start >= end {
            return Ok(vec![]);
        }
        let mut out = Vec::new();
        while start < end {
            let offset = start / BLOCK * BLOCK;
            let until = (offset + BLOCK).min(e.size);
            if let Some((_, _, data)) = self
                .cache
                .iter()
                .find(|(digest, at, _)| digest == &e.blob_id && *at == offset)
            {
                // Open reauthorizes, and current() replays the authenticated
                // feed during long reads. Never reuse kernel page-cache data.
                out.extend_from_slice(
                    &data[(start - offset) as usize..(end.min(until) - offset) as usize],
                );
            } else {
                let data = if let Some(file) = self.api.local(e)? {
                    let mut data = vec![0; (until - offset) as usize];
                    file.read_exact_at(&mut data, offset)?;
                    data
                } else {
                    self.api
                        .body(e, Some((offset, until - 1)))?
                        .bytes()?
                        .to_vec()
                };
                ensure!(data.len() as u64 == until - offset, "short range");
                out.extend_from_slice(
                    &data[(start - offset) as usize..(end.min(until) - offset) as usize],
                );
                self.cache.push_front((e.blob_id.clone(), offset, data));
                self.cache.truncate(32);
            }
            start = until;
        }
        Ok(out)
    }
}

struct Mount(Mutex<Cloud>);
impl Mount {
    fn current(&self) -> Result<std::sync::MutexGuard<'_, Cloud>, Errno> {
        let mut c = self.0.lock().map_err(|_| Errno::EIO)?;
        c.update().map_err(|_| Errno::EIO)?;
        Ok(c)
    }
    fn trash(&self, parent: INodeNo, name: &OsStr, folder: bool) -> Result<(), Errno> {
        let mut c = self.current()?;
        if !c.writable {
            return Err(Errno::EROFS);
        }
        let e = c.child(parent, name).ok_or(Errno::ENOENT)?;
        if e.folder() != folder {
            return Err(Errno::EINVAL);
        }
        if c.handles.values().any(|d| d.entry.id == e.id) {
            return Err(Errno::EBUSY);
        }
        if folder && c.tree.entries.values().any(|f| f.parent_id == e.id) {
            return Err(Errno::ENOTEMPTY);
        }
        let epoch = c.tree.epoch().map_err(|_| Errno::EIO)?;
        c.api.write(json!({"action":"trash","id":e.id,"revision":e.revision,"epoch":epoch,"retryId":random_id()}),None).map_err(|_|Errno::EIO)?;
        c.created.remove(&e.id);
        c.checked = Instant::now() - Duration::from_secs(1);
        Ok(())
    }
}

impl Filesystem for Mount {
    fn init(&mut self, _: &Request, config: &mut KernelConfig) -> std::io::Result<()> {
        let _ = config.add_capabilities(InitFlags::FUSE_ATOMIC_O_TRUNC);
        Ok(())
    }
    fn lookup(&self, _: &Request, parent: INodeNo, name: &OsStr, r: ReplyEntry) {
        let Ok(c) = self.current() else {
            return r.error(Errno::EIO);
        };
        let Some(e) = c.child(parent, name) else {
            return r.error(Errno::ENOENT);
        };
        r.entry(&Duration::ZERO, &c.attr(&e), Generation(1))
    }
    fn getattr(&self, _: &Request, ino: INodeNo, _: Option<FileHandle>, r: ReplyAttr) {
        let Ok(c) = self.current() else {
            return r.error(Errno::EIO);
        };
        let Some(e) = c.get(ino) else {
            return r.error(Errno::ENOENT);
        };
        r.attr(&Duration::ZERO, &c.attr(&e))
    }
    fn readdir(
        &self,
        _: &Request,
        ino: INodeNo,
        _: FileHandle,
        offset: u64,
        mut r: ReplyDirectory,
    ) {
        let Ok(c) = self.current() else {
            return r.error(Errno::EIO);
        };
        let Some(e) = c.get(ino) else {
            return r.error(Errno::ENOENT);
        };
        let mut list = vec![
            (ino, FileType::Directory, "."),
            (c.ids[&e.parent_id], FileType::Directory, ".."),
        ];
        for f in c.tree.entries.values().filter(|f| f.parent_id == e.id) {
            let a = c.attr(f);
            list.push((a.ino, a.kind, &f.name));
        }
        for (i, (node, kind, name)) in list.into_iter().enumerate().skip(offset as usize) {
            if r.add(node, i as u64 + 1, kind, name) {
                break;
            }
        }
        r.ok()
    }
    fn open(&self, _: &Request, ino: INodeNo, flags: OpenFlags, r: ReplyOpen) {
        let Ok(mut c) = self.current() else {
            return r.error(Errno::EIO);
        };
        let Some(e) = c.get(ino) else {
            return r.error(Errno::ENOENT);
        };
        if c.api.check(&e).is_err() {
            return r.error(Errno::EACCES);
        }
        if flags.acc_mode() != OpenAccMode::O_RDONLY {
            if !c.writable {
                return r.error(Errno::EROFS);
            }
            return match c.draft(e, flags.0 & libc::O_TRUNC != 0) {
                Ok(fh) => r.opened(fh, FopenFlags::FOPEN_DIRECT_IO),
                Err(_) => r.error(Errno::EIO),
            };
        }
        r.opened(FileHandle(e.revision.into()), FopenFlags::FOPEN_DIRECT_IO)
    }
    fn read(
        &self,
        _: &Request,
        ino: INodeNo,
        fh: FileHandle,
        offset: u64,
        size: u32,
        _: OpenFlags,
        _: Option<LockOwner>,
        r: ReplyData,
    ) {
        let Ok(mut c) = self.current() else {
            return r.error(Errno::EIO);
        };
        if let Some(d) = c.handles.get(&fh) {
            let mut data = vec![0; size as usize];
            return match d.file.read_at(&mut data, offset) {
                Ok(n) => r.data(&data[..n]),
                Err(_) => r.error(Errno::EIO),
            };
        }
        let Some(e) = c.get(ino) else {
            return r.error(Errno::ENOENT);
        };
        if fh.0 != e.revision as u64 {
            return r.error(Errno::ESTALE);
        }
        match c.bytes(&e, offset, size) {
            Ok(b) => r.data(&b),
            Err(_) => r.error(Errno::EIO),
        }
    }

    fn create(
        &self,
        _: &Request,
        parent: INodeNo,
        name: &OsStr,
        _: u32,
        _: u32,
        _: i32,
        r: ReplyCreate,
    ) {
        let Ok(mut c) = self.current() else {
            return r.error(Errno::EIO);
        };
        if !c.writable {
            return r.error(Errno::EROFS);
        }
        if c.child(parent, name).is_some() {
            return r.error(Errno::EEXIST);
        }
        let Some(name) = name.to_str() else {
            return r.error(Errno::EINVAL);
        };
        let Some(parent) = c.get(parent) else {
            return r.error(Errno::ENOENT);
        };
        let e = Entry {
            id: random_id(),
            name: name.into(),
            parent_id: parent.id,
            kind: "file".into(),
            media_type: sync::media(name).into(),
            ..Default::default()
        };
        let ino = INodeNo(c.ids.len() as u64 + 1);
        c.ids.insert(e.id.clone(), ino);
        let Ok(fh) = c.draft(e.clone(), true) else {
            return r.error(Errno::EIO);
        };
        r.created(
            &Duration::ZERO,
            &c.attr(&e),
            Generation(1),
            fh,
            FopenFlags::FOPEN_DIRECT_IO,
        )
    }
    fn write(
        &self,
        _: &Request,
        _: INodeNo,
        fh: FileHandle,
        offset: u64,
        data: &[u8],
        _: WriteFlags,
        _: OpenFlags,
        _: Option<LockOwner>,
        r: ReplyWrite,
    ) {
        let mut c = self.0.lock().unwrap();
        let Some(d) = c.handles.get_mut(&fh) else {
            return r.error(Errno::EBADF);
        };
        d.dirty = true;
        if d.failed || d.file.write_all_at(data, offset).is_err() {
            d.failed = true;
            return r.error(Errno::EIO);
        }
        r.written(data.len() as u32)
    }
    fn setattr(
        &self,
        _: &Request,
        ino: INodeNo,
        mode: Option<u32>,
        uid: Option<u32>,
        gid: Option<u32>,
        size: Option<u64>,
        _: Option<TimeOrNow>,
        _: Option<TimeOrNow>,
        _: Option<SystemTime>,
        fh: Option<FileHandle>,
        _: Option<SystemTime>,
        _: Option<SystemTime>,
        _: Option<SystemTime>,
        _: Option<BsdFileFlags>,
        r: ReplyAttr,
    ) {
        let Ok(mut c) = self.current() else {
            return r.error(Errno::EIO);
        };
        if !c.writable || mode.is_some() || uid.is_some() || gid.is_some() {
            return r.error(Errno::EPERM);
        }
        let Some(mut e) = c.get(ino) else {
            return r.error(Errno::ENOENT);
        };
        if let Some(n) = size {
            let Some(d) = fh.and_then(|h| c.handles.get_mut(&h)) else {
                return r.error(Errno::EOPNOTSUPP);
            };
            d.dirty = true;
            if d.failed || d.file.set_len(n).is_err() {
                d.failed = true;
                return r.error(Errno::EIO);
            }
            e.size = n;
        }
        r.attr(&Duration::ZERO, &c.attr(&e))
    }
    fn flush(&self, _: &Request, _: INodeNo, fh: FileHandle, _: LockOwner, r: ReplyEmpty) {
        if self.0.lock().unwrap().commit(fh).is_ok() {
            r.ok()
        } else {
            r.error(Errno::EIO)
        }
    }
    fn fsync(&self, _: &Request, _: INodeNo, fh: FileHandle, _: bool, r: ReplyEmpty) {
        if self.0.lock().unwrap().commit(fh).is_ok() {
            r.ok()
        } else {
            r.error(Errno::EIO)
        }
    }
    fn release(
        &self,
        _: &Request,
        _: INodeNo,
        fh: FileHandle,
        _: OpenFlags,
        _: Option<LockOwner>,
        _: bool,
        r: ReplyEmpty,
    ) {
        if let Some(d) = self.0.lock().unwrap().handles.remove(&fh)
            && !d.dirty
        {
            let _ = fs::remove_file(d.path);
        }
        r.ok()
    }
    fn mkdir(&self, _: &Request, parent: INodeNo, name: &OsStr, _: u32, _: u32, r: ReplyEntry) {
        let Ok(mut c) = self.current() else {
            return r.error(Errno::EIO);
        };
        if !c.writable {
            return r.error(Errno::EROFS);
        }
        if c.child(parent, name).is_some() {
            return r.error(Errno::EEXIST);
        }
        let Some(name) = name.to_str() else {
            return r.error(Errno::EINVAL);
        };
        let Some(parent) = c.get(parent) else {
            return r.error(Errno::ENOENT);
        };
        let Ok(epoch) = c.tree.epoch() else {
            return r.error(Errno::EIO);
        };
        let id = random_id();
        if c.api.write(json!({"action":"mkdir","id":id,"revision":0,"parentId":parent.id,"name":name,"epoch":epoch,"retryId":random_id()}),None).is_err(){return r.error(Errno::EIO)}
        c.checked = Instant::now() - Duration::from_secs(1);
        if c.update().is_err() {
            return r.error(Errno::EIO);
        }
        let Some(e) = c.tree.entries.get(&id) else {
            return r.error(Errno::EIO);
        };
        r.entry(&Duration::ZERO, &c.attr(e), Generation(1))
    }
    fn unlink(&self, _: &Request, parent: INodeNo, name: &OsStr, r: ReplyEmpty) {
        match self.trash(parent, name, false) {
            Ok(()) => r.ok(),
            Err(e) => r.error(e),
        }
    }
    fn rmdir(&self, _: &Request, parent: INodeNo, name: &OsStr, r: ReplyEmpty) {
        match self.trash(parent, name, true) {
            Ok(()) => r.ok(),
            Err(e) => r.error(e),
        }
    }
    fn rename(
        &self,
        _: &Request,
        parent: INodeNo,
        name: &OsStr,
        new_parent: INodeNo,
        new_name: &OsStr,
        flags: RenameFlags,
        r: ReplyEmpty,
    ) {
        let Ok(mut c) = self.current() else {
            return r.error(Errno::EIO);
        };
        if !c.writable {
            return r.error(Errno::EROFS);
        }
        if flags.contains(RenameFlags::RENAME_EXCHANGE) {
            return r.error(Errno::EINVAL);
        }
        let Some(src) = c.child(parent, name) else {
            return r.error(Errno::ENOENT);
        };
        if c.handles.values().any(|d| d.entry.id == src.id && d.dirty) {
            return r.error(Errno::EBUSY);
        }
        let Some(dir) = c.get(new_parent) else {
            return r.error(Errno::ENOENT);
        };
        let Some(name) = new_name.to_str() else {
            return r.error(Errno::EINVAL);
        };
        let Ok(epoch) = c.tree.epoch() else {
            return r.error(Errno::EIO);
        };
        if let Some((started, base)) = c.created.get(&src.id)
            && (epoch != base
                || c.changed
                    .get(&(dir.id.clone(), name.to_string()))
                    .is_some_and(|seq| seq > started))
        {
            return r.error(Errno::ESTALE);
        }
        let op = if let Some(dst) = c.child(new_parent, new_name) {
            if flags.contains(RenameFlags::RENAME_NOREPLACE) {
                return r.error(Errno::EEXIST);
            }
            json!({"action":"replace","sourceId":src.id,"sourceRevision":src.revision,"id":dst.id,"revision":dst.revision,"parentId":dir.id,"name":name,"epoch":epoch,"retryId":random_id()})
        } else {
            json!({"action":"move","id":src.id,"revision":src.revision,"parentId":dir.id,"name":name,"epoch":epoch,"retryId":random_id()})
        };
        if c.api.write(op, None).is_err() {
            return r.error(Errno::EIO);
        }
        c.created.remove(&src.id);
        c.checked = Instant::now() - Duration::from_secs(1);
        r.ok()
    }
}

pub fn start(
    api: Arc<Api>,
    path: &Path,
    state: &Path,
    writable: bool,
) -> Result<BackgroundSession> {
    if writable {
        ensure!(
            api.call("profile", json!({}))?["write"] == true,
            "Files write grant required"
        );
    }
    crate::private(path)?;
    ensure!(
        fs::read_dir(path)?.next().is_none(),
        "mount point must be empty"
    );
    let mut config = Config::default();
    use MountOption::*;
    config.mount_options = vec![
        FSName("Dar".into()),
        if writable { RW } else { RO },
        NoDev,
        NoSuid,
        NoExec,
        DefaultPermissions,
    ];
    let mut cloud = Cloud {
        api,
        state: state.into(),
        writable,
        handles: BTreeMap::new(),
        generation: 0,
        created: BTreeMap::new(),
        changed: BTreeMap::new(),
        serial: u32::MAX as u64,
        tree: Tree::default(),
        ids: BTreeMap::from([(String::new(), INodeNo(1))]),
        checked: Instant::now() - Duration::from_secs(1),
        cache: VecDeque::new(),
    };
    cloud.update()?;
    Ok(fuser::spawn_mount2(
        Mount(Mutex::new(cloud)),
        path,
        &config,
    )?)
}
