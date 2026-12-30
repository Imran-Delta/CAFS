// SPDX-License-Identifier: BSD-3-Clause
// SPDX-FileCopyrightText: 2026 Sen

//! [STAND-IN] Lets the stub allocator keep its table through the engine.
//! Kept apart so Part 1 knows nothing about the allocator.

use std::io;

use allocator_stub::TableDisk;

use crate::device::Device;
use crate::engine::{Engine, Error};

fn io_err(e: Error) -> io::Error {
    io::Error::other(format!("{e:?}"))
}

impl<D: Device> TableDisk for Engine<D> {
    fn read_at(&mut self, offset: u128, buf: &mut [u8]) -> io::Result<()> {
        Engine::read_at(self, offset, buf).map_err(io_err)
    }
    fn write_at(&mut self, offset: u128, data: &[u8]) -> io::Result<()> {
        Engine::write_at(self, offset, data).map_err(io_err)
    }
    fn flush(&mut self) -> io::Result<()> {
        Engine::flush(self).map_err(io_err)
    }
}
