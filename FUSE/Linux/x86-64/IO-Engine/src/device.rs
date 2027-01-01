// SPDX-License-Identifier: BSD-3-Clause
// SPDX-FileCopyrightText: 2026-2027 Imran Bin Gifary

//! The only place that talks to the OS. [PROPOSAL] A trait, so tests can put a
//! RAM device with faults under the same engine code.

use std::fs::File;
use std::io;
use std::os::fd::IntoRawFd;
use std::os::unix::fs::FileExt;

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
