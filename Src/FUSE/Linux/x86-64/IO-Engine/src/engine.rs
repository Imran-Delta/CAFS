// SPDX-License-Identifier: BSD-3-Clause
// SPDX-FileCopyrightText: 2026-2027 Imran Bin Gifary

//! Part 1, the bare engine: read, write, flush and compare-I/O by byte offset.
//! No allocator, no slips, no locks, no O_DIRECT. Reads, writes and flushes
//! take `&self`, so they may run at the same time. The engine promises NOTHING
//! about overlapping ranges: the caller keeps writers apart (AS-013, AS-030).

use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::{AsRawFd, IntoRawFd};
use std::os::unix::fs::{FileExt, FileTypeExt, OpenOptionsExt};
use std::path::Path;

// --- Device: the only part that talks to the OS. [PROPOSAL] A trait, so tests
// can put a RAM device with faults under the same engine code. ---

/// Each call is ONE OS call and may move fewer bytes than asked.
/// `&self`: calls may run at the same time.
pub trait Device {
    fn read(&self, buf: &mut [u8], offset: u64) -> io::Result<usize>;
    fn write(&self, data: &[u8], offset: u64) -> io::Result<usize>;
    /// `fdatasync`.
    fn flush(&self) -> io::Result<()>;
    fn close(self) -> io::Result<()>;
}

/// A block device or an image file.
pub struct FileDevice(pub(crate) File);

impl Device for FileDevice {
    fn read(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
        self.0.read_at(buf, offset)
    }
    fn write(&self, data: &[u8], offset: u64) -> io::Result<usize> {
        self.0.write_at(data, offset)
    }
    fn flush(&self) -> io::Result<()> {
        // `fdatasync` skips metadata such as the modified time.
        self.0.sync_data()
    }
    fn close(self) -> io::Result<()> {
        // Dropping a `File` hides the close error, so close by hand.
        let fd = self.0.into_raw_fd();
        // SAFETY: `into_raw_fd` gave us sole ownership of `fd`.
        if unsafe { libc::close(fd) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
}

// --- Engine ---

/// From `linux/fs.h`.
const BLKSSZGET: libc::c_ulong = 0x1268;
const BLKPBSZGET: libc::c_ulong = 0x127b;
const BLKGETSIZE64: libc::c_ulong = 0x8008_1272;

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    NotFound,
    Permission,
    Busy,
    SizeUnknown,
    OutOfRange,
    ReadOnly,
    TooLong,
    BadLength,
    UnexpectedEof,
    WriteZero,
    /// The OS error code (0 if the OS gave none).
    Io(i32),
}

fn os(e: io::Error) -> Error {
    Error::Io(e.raw_os_error().unwrap_or(0))
}

#[derive(Debug, PartialEq, Eq)]
pub enum Ensure {
    Same,
    Written,
    WouldWrite,
    Mismatch,
}

pub struct Engine<D: Device> {
    dev: D,
    /// Read once at open; a resize while open is not tracked (K1).
    size: u128,
    read_only: bool,
    /// (logical, physical), read once at open.
    sectors: (u128, u128),
    /// The longest range one `ensure_at` may compare.
    max_ensure_len: usize,
}

impl Engine<FileDevice> {
    /// Open a block device or image file. `exclusive` claims it until close:
    /// a block device with `O_EXCL`, an image file with a `flock`. The
    /// allocator always holds that claim, workers open without it.
    /// [PROPOSAL] REVISIT: the image lock is agreed "for now"; needs more
    /// justification. It is advisory: it stops only others who ask for it.
    pub fn open(
        path: &Path,
        read_only: bool,
        exclusive: bool,
        max_ensure_len: usize,
    ) -> Result<Self, Error> {
        let file = OpenOptions::new()
            .read(true)
            .write(!read_only)
            .custom_flags(if exclusive { libc::O_EXCL } else { 0 })
            .open(path)
            .map_err(|e| match e.raw_os_error() {
                Some(libc::ENOENT) => Error::NotFound,
                Some(libc::EACCES | libc::EPERM) => Error::Permission,
                Some(libc::EBUSY) if exclusive => Error::Busy,
                _ => os(e),
            })?;
        // AS-069: a directory opens read-only without error, so accept only a
        // regular file or a block device. Returning drops `file` = closes it.
        let meta = file.metadata().map_err(os)?;
        let fd = file.as_raw_fd();
        let (size, sectors) = if meta.file_type().is_block_device() {
            let mut size: u64 = 0;
            let (mut logical, mut physical): (libc::c_int, libc::c_uint) = (0, 0);
            // SAFETY: `fd` is open and each pointer has the type the ioctl writes.
            if unsafe { libc::ioctl(fd, BLKGETSIZE64 as _, &mut size) } != 0 {
                return Err(Error::SizeUnknown);
            }
            // SAFETY: as above.
            let got = unsafe {
                libc::ioctl(fd, BLKSSZGET as _, &mut logical) == 0
                    && libc::ioctl(fd, BLKPBSZGET as _, &mut physical) == 0
            };
            let sectors = if got {
                (logical as u128, u128::from(physical))
            } else {
                (4096, 4096)
            };
            (u128::from(size), sectors)
        } else if meta.is_file() {
            // `O_EXCL` does nothing on a plain file. The lock ends when the
            // file is closed. (`std`'s own lock is not used: older toolchains
            // lack it on Android.)
            // SAFETY: `fd` is open.
            if exclusive && unsafe { libc::flock(fd, libc::LOCK_EX | libc::LOCK_NB) } != 0 {
                let e = io::Error::last_os_error();
                return Err(match e.raw_os_error() {
                    Some(libc::EWOULDBLOCK) => Error::Busy,
                    _ => os(e),
                });
            }
            // A plain file has no sectors: report 4096 (AS default).
            (u128::from(meta.len()), (4096, 4096))
        } else {
            return Err(Error::SizeUnknown);
        };
        Ok(Self::from_parts(
            FileDevice(file),
            size,
            sectors,
            read_only,
            max_ensure_len,
        ))
    }
}

impl<D: Device> Engine<D> {
    /// The rest of `open`. Public so another `Device` (a RAM disk with
    /// faults, say) can sit under the same engine code.
    pub fn from_parts(
        dev: D,
        size: u128,
        sectors: (u128, u128),
        read_only: bool,
        max_ensure_len: usize,
    ) -> Self {
        Engine {
            dev,
            size,
            read_only,
            sectors,
            max_ensure_len,
        }
    }

    pub fn size(&self) -> u128 {
        self.size
    }

    pub fn sector_sizes(&self) -> (u128, u128) {
        self.sectors
    }

    /// The single place that turns u128 into the OS's u64 (AS-031).
    fn range(&self, offset: u128, len: usize) -> Result<u64, Error> {
        // Subtract, never add, so the check cannot overflow (AS-025).
        if offset > self.size || len as u128 > self.size - offset {
            return Err(Error::OutOfRange);
        }
        // `size` came from the OS as a u64, so this cannot fail.
        u64::try_from(offset).map_err(|_| Error::OutOfRange)
    }

    /// Fill all of `buf` from `offset`.
    pub fn read_at(&self, offset: u128, buf: &mut [u8]) -> Result<(), Error> {
        let start = self.range(offset, buf.len())?;
        let mut done = 0;
        // The OS may move fewer bytes than asked (AS-024), so loop.
        while done < buf.len() {
            match self.dev.read(&mut buf[done..], start + done as u64) {
                // Without this a device that shrank would loop forever.
                Ok(0) => return Err(Error::UnexpectedEof),
                Ok(n) => done += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(os(e)),
            }
        }
        Ok(())
    }

    /// Hand all of `data` to the OS (not necessarily to the platter).
    /// Never grows a file and never writes past the end.
    pub fn write_at(&self, offset: u128, data: &[u8]) -> Result<(), Error> {
        if self.read_only {
            return Err(Error::ReadOnly);
        }
        let start = self.range(offset, data.len())?;
        let mut done = 0;
        while done < data.len() {
            match self.dev.write(&data[done..], start + done as u64) {
                // A write that returns 0 forever must not spin (AS-070).
                Ok(0) => return Err(Error::WriteZero),
                Ok(n) => done += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(os(e)),
            }
        }
        Ok(())
    }

    /// Push earlier writes to stable storage, if the device tells the truth.
    pub fn flush(&self) -> Result<(), Error> {
        if self.read_only {
            return Ok(()); // nothing can be dirty
        }
        self.dev.flush().map_err(os)
    }

    /// Compare, and write only when needed. QUESTION Q1: the name.
    /// NOT atomic: the caller holds the range alone (AS-030).
    pub fn ensure_at(
        &self,
        offset: u128,
        data: &[u8],
        expected: Option<&[u8]>,
        dry: bool,
    ) -> Result<Ensure, Error> {
        if data.len() > self.max_ensure_len {
            return Err(Error::TooLong); // the caller splits larger ranges
        }
        if expected.is_some_and(|e| e.len() != data.len()) {
            return Err(Error::BadLength);
        }
        if !dry && self.read_only {
            return Err(Error::ReadOnly);
        }
        // A buffer per call, so two calls never share one. This one read is
        // the whole cost when the bytes are equal.
        let mut got = vec![0; data.len()];
        self.read_at(offset, &mut got)?;
        // Whole-range compare only in v1.
        let equal = got == expected.unwrap_or(data);
        match expected {
            None if equal => return Ok(Ensure::Same),
            // Writing now could destroy newer data.
            Some(_) if !equal => return Ok(Ensure::Mismatch),
            _ => {}
        }
        if dry {
            return Ok(Ensure::WouldWrite);
        }
        self.write_at(offset, data)?;
        Ok(Ensure::Written)
    }

    /// First Ctrl+C: flush, then close. The handle closes even if the flush
    /// fails. Blocks until the drive is done. QUESTION Q3: the names.
    pub fn close_flush(self) -> Result<(), Error> {
        let flushed = self.flush();
        let closed = self.dev.close().map_err(os);
        flushed.and(closed)
    }

    /// Second Ctrl+C: close with no flush. Not a kill: the OS usually still
    /// writes out what it holds; only the guarantee is lost.
    pub fn close(self) -> Result<(), Error> {
        self.dev.close().map_err(os)
    }
}
