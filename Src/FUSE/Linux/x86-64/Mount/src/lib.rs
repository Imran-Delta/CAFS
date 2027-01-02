// SPDX-License-Identifier: BSD-3-Clause
// SPDX-FileCopyrightText: 2026 Imran Bin Gifary

//! [STAND-IN] A flat FUSE filesystem, enough for `cp` and `mv`.
//!
//! - One folder, no `mkdir`. Permissions and times are accepted and ignored.
//! - A new file gets the largest free run; `close` trims it and adds the row.
//!   So on a fresh disk only ONE file can be written at a time.
//! - [FINAL] No row, no file: if this process or the machine dies before the
//!   row is written, the file does not exist.
//! - A `cp` that is killed still CLOSES its file, so the partial file is kept,
//!   as on other filesystems.
//! - No in-place edits or appends: a file is written once or replaced whole.
//! - One request at a time (one FUSE thread).
//! - Linux only: on other systems (Android too) this crate is empty.

#![cfg(target_os = "linux")]

use std::collections::HashMap;
use std::ffi::OsStr;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use allocator_stub::{AllocError, DiskAlloc, Slip, StubError, NAME_MAX};
use cafs_slip::{GrantError, Granted, Mono};
use fuser::*;
use io_engine::{Engine, FileDevice};

mod control;
mod daemon;

pub use control::query;
pub use daemon::daemonize;

/// [PROPOSAL] Test-only slip key.
pub const KEY: u64 = 0x5eed;
pub const CHUNK: usize = 1 << 20;
/// Zero: the kernel asks again every time, so it never shows stale names.
const TTL: Duration = Duration::ZERO;

type Disk = Engine<FileDevice>;

enum Handle {
    Write {
        ino: u64,
        slip: Slip,
        len: u64,
        name: Vec<u8>,
        unlinked: bool,
    },
    Read {
        ino: u64,
        slip: Slip,
        len: u64,
    },
    /// A write handle whose file is already committed.
    Done {
        ino: u64,
        len: u64,
    },
}

struct State {
    alloc: DiskAlloc<Disk, Mono>,
    io: Granted<FileDevice, Mono>,
    /// inode -> name. The root is inode 1 and is not listed.
    inodes: HashMap<u64, Vec<u8>>,
    handles: HashMap<u64, Handle>,
    next_ino: u64,
    next_file: u64,
    next_fh: u64,
    uid: u32,
    gid: u32,
    mounted: SystemTime,
    device_bytes: u128,
    volume: cafs_format::Volume,
}

fn alloc_errno(e: AllocError) -> Errno {
    match e {
        AllocError::NotFound => Errno::ENOENT,
        AllocError::Exists => Errno::EEXIST,
        AllocError::Busy => Errno::EBUSY,
        AllocError::BadName => Errno::EINVAL,
        AllocError::TableFull | AllocError::Stub(StubError::NoSpace) => Errno::ENOSPC,
        e => {
            eprintln!("cafs: allocator: {e:?}");
            Errno::EIO
        }
    }
}

fn io_errno(e: GrantError) -> Errno {
    eprintln!("cafs: engine: {e:?}");
    Errno::EIO
}

impl State {
    fn ino_of(&mut self, name: &[u8]) -> u64 {
        if let Some((&ino, _)) = self.inodes.iter().find(|(_, n)| n.as_slice() == name) {
            return ino;
        }
        self.next_ino += 1;
        self.inodes.insert(self.next_ino, name.to_vec());
        self.next_ino
    }

    /// Size of the file being written under `name`, if any.
    fn pending(&self, name: &[u8]) -> Option<u64> {
        self.handles.values().find_map(|h| match h {
            Handle::Write {
                name: n,
                len,
                unlinked: false,
                ..
            } if n == name => Some(*len),
            _ => None,
        })
    }

    /// The file being written wins over the row it will replace.
    fn size_of(&self, name: &[u8]) -> Option<u64> {
        self.pending(name)
            .or_else(|| self.alloc.find_name(name).map(|e| e.len as u64))
    }

    fn attr(&self, ino: u64, size: u64) -> FileAttr {
        let dir = ino == INodeNo::ROOT.0;
        FileAttr {
            ino: INodeNo(ino),
            size,
            blocks: size.div_ceil(512),
            atime: self.mounted,
            mtime: self.mounted,
            ctime: self.mounted,
            crtime: self.mounted,
            kind: if dir {
                FileType::Directory
            } else {
                FileType::RegularFile
            },
            perm: if dir { 0o755 } else { 0o644 },
            nlink: if dir { 2 } else { 1 },
            uid: self.uid,
            gid: self.gid,
            rdev: 0,
            blksize: 4096,
            flags: 0,
        }
    }

    fn attr_of(&self, ino: u64) -> Result<FileAttr, Errno> {
        if ino == INodeNo::ROOT.0 {
            return Ok(self.attr(ino, 0));
        }
        let by_name = self.inodes.get(&ino).and_then(|n| self.size_of(n));
        // An unlinked file that is still open has no name, only handles.
        let by_handle = || {
            self.handles.values().find_map(|h| match h {
                Handle::Write { ino: i, len, .. }
                | Handle::Read { ino: i, len, .. }
                | Handle::Done { ino: i, len }
                    if *i == ino =>
                {
                    Some(*len)
                }
                _ => None,
            })
        };
        by_name
            .or_else(by_handle)
            .map(|s| self.attr(ino, s))
            .ok_or(Errno::ENOENT)
    }

    fn add_handle(&mut self, h: Handle) -> u64 {
        self.next_fh += 1;
        self.handles.insert(self.next_fh, h);
        self.next_fh
    }

    /// Start writing `name` (new, or a replacement). Returns (ino, fh).
    fn begin_write(&mut self, name: &[u8]) -> Result<(u64, u64), Errno> {
        if self.pending(name).is_some() {
            return Err(Errno::EBUSY); // one writer per file
        }
        self.next_file += 1;
        let slip = self
            .alloc
            .allocate_largest(self.next_file)
            .map_err(alloc_errno)?;
        let ino = self.ino_of(name);
        let h = Handle::Write {
            ino,
            slip,
            len: 0,
            name: name.to_vec(),
            unlinked: false,
        };
        Ok((ino, self.add_handle(h)))
    }

    /// Write zeros, so a gap never shows what the disk held before.
    fn zero(&mut self, slip: &Slip, from: u64, to: u64) -> Result<(), Errno> {
        let zeros = vec![0; CHUNK];
        let mut at = from;
        while at < to {
            let n = (to - at).min(CHUNK as u64);
            self.io
                .write_granted(
                    slip,
                    slip.file_id,
                    slip.extent.start + u128::from(at),
                    &zeros[..n as usize],
                )
                .map_err(|(e, _)| io_errno(e))?;
            at += n;
        }
        Ok(())
    }

    /// Change the size of the file being written on `fh`.
    fn resize(&mut self, fh: u64, new: u64) -> Result<(), Errno> {
        let Some(Handle::Write { slip, len, .. }) = self.handles.get(&fh) else {
            return Err(Errno::EPERM);
        };
        let (slip, old) = (slip.clone(), *len);
        if u128::from(new) > slip.extent.len {
            return Err(Errno::ENOSPC);
        }
        self.zero(&slip, old, new)?;
        if let Some(Handle::Write { len, .. }) = self.handles.get_mut(&fh) {
            *len = new;
        }
        Ok(())
    }

    fn write(&mut self, fh: u64, offset: u64, data: &[u8]) -> Result<(), Errno> {
        let Some(Handle::Write { slip, len, .. }) = self.handles.get(&fh) else {
            return Err(Errno::EPERM); // read handle, or already committed
        };
        let (slip, old) = (slip.clone(), *len);
        let end = offset.checked_add(data.len() as u64).ok_or(Errno::EFBIG)?;
        if u128::from(end) > slip.extent.len {
            return Err(Errno::ENOSPC);
        }
        self.zero(&slip, old, offset)?;
        self.io
            .write_granted(
                &slip,
                slip.file_id,
                slip.extent.start + u128::from(offset),
                data,
            )
            .map_err(|(e, _)| io_errno(e))?;
        if let Some(Handle::Write { len, .. }) = self.handles.get_mut(&fh) {
            *len = old.max(end);
        }
        Ok(())
    }

    fn read(&mut self, fh: u64, offset: u64, size: u32) -> Result<Vec<u8>, Errno> {
        let (slip, len) = match self.handles.get(&fh) {
            Some(Handle::Read { slip, len, .. } | Handle::Write { slip, len, .. }) => {
                (slip.clone(), *len)
            }
            _ => return Err(Errno::EBADF),
        };
        let n = u64::from(size).min(len.saturating_sub(offset));
        let mut buf = vec![0; n as usize];
        if n > 0 {
            self.io
                .read_granted(
                    &slip,
                    slip.file_id,
                    slip.extent.start + u128::from(offset),
                    &mut buf,
                )
                .map_err(io_errno)?;
        }
        Ok(buf)
    }

    /// Turn a write handle into a stored file. `at_release` = last close.
    fn commit(&mut self, fh: u64, at_release: bool) -> Result<(), Errno> {
        let Some(Handle::Write {
            ino,
            slip,
            len,
            name,
            unlinked,
        }) = self.handles.get(&fh)
        else {
            return Ok(());
        };
        // `flush` also runs when a shell duplicates the handle, before any
        // data. So an empty file waits for the last close.
        if *len == 0 && !at_release {
            return Ok(());
        }
        let (ino, slip, len, name, unlinked) = (*ino, slip.clone(), *len, name.clone(), *unlinked);
        self.handles.insert(fh, Handle::Done { ino, len });
        let stored = if unlinked {
            Ok(())
        } else {
            self.alloc.commit(&slip, u128::from(len), &name)
        };
        if unlinked || stored.is_err() {
            self.alloc.release(&slip).map_err(alloc_errno)?;
        }
        stored.map_err(alloc_errno)
    }

    fn close_handle(&mut self, fh: u64) -> Result<(), Errno> {
        let done = self.commit(fh, true);
        if let Some(Handle::Read { slip, .. }) = self.handles.remove(&fh) {
            self.alloc.release(&slip).map_err(alloc_errno)?;
        }
        done
    }

    fn open(&mut self, ino: u64, flags: i32) -> Result<u64, Errno> {
        let name = self.inodes.get(&ino).cloned().ok_or(Errno::ENOENT)?;
        if flags & libc::O_ACCMODE == libc::O_RDONLY {
            let id = self
                .alloc
                .find_name(&name)
                .map(|e| e.file_id)
                .ok_or(Errno::EBUSY)?;
            let (slip, len) = self.alloc.open_read(id).map_err(alloc_errno)?;
            Ok(self.add_handle(Handle::Read {
                ino,
                slip,
                len: len as u64,
            }))
        } else if flags & libc::O_TRUNC != 0 {
            Ok(self.begin_write(&name)?.1)
        } else {
            Err(Errno::EPERM) // no in-place edit, no append
        }
    }

    fn mark_unlinked(&mut self, target: &[u8]) -> bool {
        let mut found = false;
        for h in self.handles.values_mut() {
            if let Handle::Write { name, unlinked, .. } = h {
                if name == target && !*unlinked {
                    *unlinked = true;
                    found = true;
                }
            }
        }
        found
    }

    fn forget_name(&mut self, name: &[u8]) {
        self.inodes.retain(|_, n| n.as_slice() != name);
    }

    fn unlink(&mut self, name: &[u8]) -> Result<(), Errno> {
        let pending = self.mark_unlinked(name);
        match self.alloc.find_name(name).map(|e| e.file_id) {
            Some(id) => self.alloc.remove(id).map_err(alloc_errno)?,
            None if pending => {}
            None => return Err(Errno::ENOENT),
        }
        self.forget_name(name);
        Ok(())
    }

    fn rename(&mut self, from: &[u8], to: &[u8], no_replace: bool) -> Result<(), Errno> {
        if from == to {
            return Ok(());
        }
        if no_replace && self.size_of(to).is_some() {
            return Err(Errno::EEXIST);
        }
        if self.pending(from).is_some() || self.pending(to).is_some() {
            return Err(Errno::EBUSY); // [STAND-IN] not while being written
        }
        let id = self
            .alloc
            .find_name(from)
            .map(|e| e.file_id)
            .ok_or(Errno::ENOENT)?;
        self.alloc.rename(id, to, true).map_err(alloc_errno)?;
        let ino = self.ino_of(from); // the inode moves with the file
        self.forget_name(to);
        self.inodes.insert(ino, to.to_vec());
        Ok(())
    }

    fn list(&mut self) -> Vec<(u64, FileType, Vec<u8>)> {
        let mut names: Vec<Vec<u8>> = self.alloc.files().iter().map(|e| e.name.clone()).collect();
        for h in self.handles.values() {
            if let Handle::Write {
                name,
                unlinked: false,
                ..
            } = h
            {
                if !names.contains(name) {
                    names.push(name.clone());
                }
            }
        }
        let mut out = vec![
            (1, FileType::Directory, b".".to_vec()),
            (1, FileType::Directory, b"..".to_vec()),
        ];
        for name in names {
            out.push((self.ino_of(&name), FileType::RegularFile, name));
        }
        out
    }
}

struct Cafs {
    state: Arc<Mutex<State>>,
    /// Where `cafs query` reaches this mount.
    socket: PathBuf,
}

impl Cafs {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("a request panicked earlier")
    }
}

fn root_only(parent: INodeNo) -> Result<(), Errno> {
    if parent == INodeNo::ROOT {
        Ok(())
    } else {
        Err(Errno::ENOENT)
    }
}

macro_rules! empty {
    ($reply:ident, $r:expr) => {
        match $r {
            Ok(()) => $reply.ok(),
            Err(e) => $reply.error(e),
        }
    };
}

impl Filesystem for Cafs {
    fn init(&mut self, _req: &Request, config: &mut KernelConfig) -> io::Result<()> {
        // `open` must see O_TRUNC, or overwriting a file cannot be told apart
        // from editing it.
        config
            .add_capabilities(InitFlags::FUSE_ATOMIC_O_TRUNC)
            .map_err(|_| io::Error::other("kernel lacks FUSE_ATOMIC_O_TRUNC"))?;
        control::serve(&self.socket, Arc::clone(&self.state))
    }

    fn lookup(&self, _req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEntry) {
        let mut s = self.state();
        let name = name.as_bytes();
        match root_only(parent).and_then(|()| s.size_of(name).ok_or(Errno::ENOENT)) {
            Ok(size) => {
                let ino = s.ino_of(name);
                reply.entry(&TTL, &s.attr(ino, size), Generation(0));
            }
            Err(e) => reply.error(e),
        }
    }

    fn getattr(&self, _req: &Request, ino: INodeNo, _fh: Option<FileHandle>, reply: ReplyAttr) {
        match self.state().attr_of(ino.0) {
            Ok(a) => reply.attr(&TTL, &a),
            Err(e) => reply.error(e),
        }
    }

    /// Only the size matters; mode, owner and times are ignored.
    fn setattr(
        &self,
        _req: &Request,
        ino: INodeNo,
        changes: SetAttr,
        fh: Option<FileHandle>,
        _kill_suid_gid: bool,
        reply: ReplyAttr,
    ) {
        let mut s = self.state();
        let result = match changes.size {
            None => Ok(()),
            Some(size) => {
                let writer = fh.map(|f| f.0).or_else(|| {
                    s.handles.iter().find_map(|(&f, h)| {
                        matches!(h, Handle::Write { ino: i, .. } if *i == ino.0).then_some(f)
                    })
                });
                match writer {
                    Some(f) if matches!(s.handles.get(&f), Some(Handle::Write { .. })) => {
                        s.resize(f, size)
                    }
                    _ if s.attr_of(ino.0).is_ok_and(|a| a.size == size) => Ok(()),
                    _ => Err(Errno::EPERM),
                }
            }
        };
        match result.and_then(|()| s.attr_of(ino.0)) {
            Ok(a) => reply.attr(&TTL, &a),
            Err(e) => reply.error(e),
        }
    }

    fn create(
        &self,
        _req: &Request,
        parent: INodeNo,
        name: &OsStr,
        _mode: Mode,
        _umask: Mode,
        _flags: OpenFlags,
        _kill_suid_gid: bool,
        _owner: Owner,
        _security_contexts: &[SecurityContext<'_>],
        reply: ReplyCreate,
    ) {
        let mut s = self.state();
        let name = name.as_bytes();
        let made = root_only(parent).and_then(|()| {
            if name.len() > NAME_MAX {
                return Err(Errno::ENAMETOOLONG);
            }
            s.begin_write(name)
        });
        match made {
            Ok((ino, fh)) => reply.created(
                &TTL,
                &s.attr(ino, 0),
                Generation(0),
                FileHandle(fh),
                FopenFlags::empty(),
            ),
            Err(e) => reply.error(e),
        }
    }

    fn open(&self, _req: &Request, ino: INodeNo, flags: OpenFlags, _kill: bool, reply: ReplyOpen) {
        match self.state().open(ino.0, flags.0) {
            Ok(fh) => reply.opened(FileHandle(fh), FopenFlags::empty()),
            Err(e) => reply.error(e),
        }
    }

    fn read(
        &self,
        _req: &Request,
        _ino: INodeNo,
        fh: FileHandle,
        offset: u64,
        size: u32,
        _flags: OpenFlags,
        _lock_owner: Option<LockOwner>,
        reply: ReplyData,
    ) {
        match self.state().read(fh.0, offset, size) {
            Ok(data) => reply.data(&data),
            Err(e) => reply.error(e),
        }
    }

    fn write(
        &self,
        _req: &Request,
        _ino: INodeNo,
        fh: FileHandle,
        offset: u64,
        data: &[u8],
        _write_flags: WriteFlags,
        _flags: OpenFlags,
        _lock_owner: Option<LockOwner>,
        reply: ReplyWrite,
    ) {
        match self.state().write(fh.0, offset, data) {
            Ok(()) => reply.written(data.len() as u32),
            Err(e) => reply.error(e),
        }
    }

    /// Runs on `close`, and its error reaches the program. So commit here.
    fn flush(
        &self,
        _req: &Request,
        _ino: INodeNo,
        fh: FileHandle,
        _owner: LockOwner,
        reply: ReplyEmpty,
    ) {
        empty!(reply, self.state().commit(fh.0, false));
    }

    fn release(
        &self,
        _req: &Request,
        _ino: INodeNo,
        fh: FileHandle,
        _flags: OpenFlags,
        _lock_owner: Option<LockOwner>,
        _flush: bool,
        reply: ReplyEmpty,
    ) {
        empty!(reply, self.state().close_handle(fh.0));
    }

    fn fsync(
        &self,
        _req: &Request,
        _ino: INodeNo,
        _fh: FileHandle,
        _datasync: bool,
        reply: ReplyEmpty,
    ) {
        let r = self
            .state()
            .io
            .flush()
            .map_err(|e| io_errno(GrantError::Engine(e)));
        empty!(reply, r);
    }

    fn unlink(&self, _req: &Request, parent: INodeNo, name: &OsStr, reply: ReplyEmpty) {
        let mut s = self.state();
        empty!(
            reply,
            root_only(parent).and_then(|()| s.unlink(name.as_bytes()))
        );
    }

    fn rename(
        &self,
        _req: &Request,
        parent: INodeNo,
        name: &OsStr,
        newparent: INodeNo,
        newname: &OsStr,
        flags: RenameFlags,
        _owner: Option<Owner>,
        reply: ReplyEmpty,
    ) {
        let mut s = self.state();
        let r = root_only(parent)
            .and_then(|()| root_only(newparent))
            .and_then(|()| {
                if flags.contains(RenameFlags::RENAME_EXCHANGE) {
                    return Err(Errno::EINVAL);
                }
                let no_replace = flags.contains(RenameFlags::RENAME_NOREPLACE);
                s.rename(name.as_bytes(), newname.as_bytes(), no_replace)
            });
        empty!(reply, r);
    }

    fn readdir(
        &self,
        _req: &Request,
        ino: INodeNo,
        _fh: FileHandle,
        offset: u64,
        mut reply: ReplyDirectory,
    ) {
        if ino != INodeNo::ROOT {
            return reply.error(Errno::ENOENT);
        }
        let entries = self.state().list();
        for (i, (ino, kind, name)) in entries.into_iter().enumerate().skip(offset as usize) {
            if reply.add(INodeNo(ino), i as u64 + 1, kind, OsStr::from_bytes(&name)) {
                break; // buffer full
            }
        }
        reply.ok();
    }

    /// For `df`.
    fn statfs(&self, _req: &Request, _ino: INodeNo, reply: ReplyStatfs) {
        let s = self.state();
        let free = (s.alloc.free_bytes() / 4096) as u64;
        let used: u64 = s
            .alloc
            .files()
            .iter()
            .map(|e| (e.last_lba - e.first_lba + 1) as u64)
            .sum();
        reply.statfs(free + used, free, free, 0, 0, 4096, NAME_MAX as u32, 4096);
    }
}

/// Mount `device` on `dir` and serve until `umount`, in this process.
pub fn mount(device: &Path, dir: &Path) -> Result<(), String> {
    let fail = |e: &dyn std::fmt::Debug| format!("{e:?}");
    let clock = Mono(Instant::now());
    // The allocator holds the exclusive claim; data goes through a second
    // engine behind the slip wrapper.
    let disk = Disk::open(device, false, true, CHUNK).map_err(|e| fail(&e))?;
    let size = disk.size();
    let volume = cafs_format::open(|at, buf| disk.read_at(at.into(), buf).is_ok())?;
    let end = cafs_format::data_end(size);
    let alloc = DiskAlloc::load(disk, end, None, clock.clone(), KEY).map_err(|e| fail(&e))?;
    let worker = Disk::open(device, false, false, CHUNK).map_err(|e| fail(&e))?;
    let io = Granted::new(worker, clock, KEY, CHUNK).map_err(|e| fail(&e))?;
    // Under sudo, the files belong to the user who ran sudo.
    let id = |var: &str, fallback: u32| {
        std::env::var(var)
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(fallback)
    };
    // SAFETY: these calls cannot fail.
    let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
    let state = State {
        next_file: alloc.files().iter().map(|e| e.file_id).max().unwrap_or(0),
        alloc,
        io,
        inodes: HashMap::new(),
        handles: HashMap::new(),
        next_ino: INodeNo::ROOT.0,
        next_fh: 0,
        uid: id("SUDO_UID", uid),
        gid: id("SUDO_GID", gid),
        mounted: SystemTime::now(),
        device_bytes: size,
        volume,
    };
    let socket = control::socket_path(dir).map_err(|e| fail(&e))?;
    let state = Arc::new(Mutex::new(state));
    let fs = || Cafs {
        state: Arc::clone(&state),
        socket: socket.clone(),
    };
    // SAFETY: this call cannot fail.
    let root = unsafe { libc::geteuid() } == 0;
    let mut config = Config::default();
    config.mount_options = vec![
        MountOption::FSName("cafs".into()),
        MountOption::Subtype("cafs".into()),
        MountOption::DefaultPermissions,
        // So a killed daemon does not leave a dead mount point behind.
        MountOption::AutoUnmount,
    ];
    // Under sudo, root mounts and the user must get in (`allow_other`). A
    // normal user keeps the mount to themselves and needs no /etc/fuse.conf.
    config.acl = if root {
        SessionACL::All
    } else {
        SessionACL::Owner
    };
    let served = match fuser::mount(fs(), dir, &config) {
        // Older fusermount3 cannot auto-unmount a private mount.
        Err(e) if !root && e.kind() == io::ErrorKind::InvalidInput => {
            eprintln!(
                "cafs: no auto-unmount (needs fusermount3 3.15); if CAFS is killed, run \
                 `fusermount3 -u` on the mount point"
            );
            config
                .mount_options
                .retain(|o| !matches!(o, MountOption::AutoUnmount));
            fuser::mount(fs(), dir, &config)
        }
        other => other,
    };
    let _ = std::fs::remove_file(&socket);
    served.map_err(|e| fail(&e))
}
