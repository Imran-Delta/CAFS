// SPDX-License-Identifier: BSD-3-Clause
// SPDX-FileCopyrightText: 2026 Sen

//! Part 2a, the grant wrapper: every read or write needs a live slip.
//! It never calls the allocator (AS-045, AS-048). Method (a): no early revoke.
//! It owns the engine, so nothing reaches the device without a slip.

use allocator_stub::{Clock, Slip}; // [STAND-IN] the slip type's home

use crate::device::Device;
use crate::engine::{Engine, Ensure, Error};

#[derive(Debug, PartialEq, Eq)]
pub enum GrantError {
    BadChunk,
    BadTag,
    Expired,
    /// Reserved for method (b); never returned today.
    Revoked,
    NotWritable,
    OutOfSlip,
    WrongFile,
    Engine(Error),
}

impl From<Error> for GrantError {
    fn from(e: Error) -> Self {
        GrantError::Engine(e)
    }
}

pub struct Granted<D: Device, C: Clock> {
    inner: Engine<D>,
    clock: C,
    key: u64,
    chunk_len: usize,
}

impl<D: Device, C: Clock> Granted<D, C> {
    /// QUESTION G2: default `chunk_len`?
    pub fn new(inner: Engine<D>, clock: C, key: u64, chunk_len: usize) -> Result<Self, GrantError> {
        if chunk_len == 0 {
            return Err(GrantError::BadChunk); // would loop forever
        }
        Ok(Granted {
            inner,
            clock,
            key,
            chunk_len,
        })
    }

    /// May this slip do this one operation now? Touches no device.
    /// The first failure wins, in this order.
    pub fn check(
        &self,
        slip: &Slip,
        file_id: u64,
        need_write: bool,
        offset: u128,
        len: u128,
    ) -> Result<(), GrantError> {
        // Genuine first, so a damaged slip is never trusted below.
        if !slip.verify(self.key) {
            return Err(GrantError::BadTag);
        }
        // `now == deadline` is already expired.
        if slip.deadline_ms.is_some_and(|d| self.clock.now_ms() >= d) {
            return Err(GrantError::Expired);
        }
        // Not revoked: method (a) has nothing to check. Method (b) goes here.
        if need_write && !slip.writes {
            return Err(GrantError::NotWritable);
        }
        // Checked arithmetic, never wrapping (AS-025).
        let end = offset.checked_add(len);
        match (end, slip.extent.end()) {
            (Some(end), Some(slip_end)) if offset >= slip.extent.start && end <= slip_end => {}
            _ => return Err(GrantError::OutOfSlip),
        }
        // QUESTION G1: `file_id` on every call catches "right range, wrong file".
        if slip.file_id != file_id {
            return Err(GrantError::WrongFile);
        }
        Ok(())
    }

    /// Checked once per chunk, so a lease that ends mid-copy stops the copy
    /// (AS-050). At least one pass, so a bad slip fails even for 0 bytes.
    pub fn read_granted(
        &mut self,
        slip: &Slip,
        file_id: u64,
        offset: u128,
        buf: &mut [u8],
    ) -> Result<(), GrantError> {
        let mut done = 0;
        loop {
            let n = self.chunk_len.min(buf.len() - done);
            // No overflow: `offset + done` is the end of a chunk already checked.
            let at = offset + done as u128;
            self.check(slip, file_id, false, at, n as u128)?;
            self.inner.read_at(at, &mut buf[done..done + n])?;
            done += n;
            if done == buf.len() {
                return Ok(());
            }
        }
    }

    /// On error also returns how many leading bytes were fully handed over.
    /// QUESTION: the pseudo code promises the rest is untouched, but a failed
    /// `write_at` may have written part of its chunk. So `written` is a LOWER
    /// BOUND after an engine error, and exact after a slip error.
    /// Check and write are not atomic; the allocator's quarantine covers that
    /// (AS-051).
    pub fn write_granted(
        &mut self,
        slip: &Slip,
        file_id: u64,
        offset: u128,
        data: &[u8],
    ) -> Result<(), (GrantError, u128)> {
        let mut done = 0;
        loop {
            let n = self.chunk_len.min(data.len() - done);
            let at = offset + done as u128;
            self.check(slip, file_id, true, at, n as u128)
                .and_then(|()| Ok(self.inner.write_at(at, &data[done..done + n])?))
                .map_err(|e| (e, done as u128))?;
            done += n;
            if done == data.len() {
                return Ok(());
            }
        }
    }

    /// One check for the whole range: `max_ensure_len` bounds one call.
    /// A non-dry call needs a write slip even if the answer is `Same`.
    pub fn ensure_granted(
        &mut self,
        slip: &Slip,
        file_id: u64,
        offset: u128,
        data: &[u8],
        expected: Option<&[u8]>,
        dry: bool,
    ) -> Result<Ensure, GrantError> {
        self.check(slip, file_id, !dry, offset, data.len() as u128)?;
        Ok(self.inner.ensure_at(offset, data, expected, dry)?)
    }

    // Pass-through, no slip. QUESTION G5: is an unguarded flush fine?
    pub fn size(&self) -> u128 {
        self.inner.size()
    }
    pub fn sector_sizes(&self) -> (u128, u128) {
        self.inner.sector_sizes()
    }
    pub fn flush(&mut self) -> Result<(), Error> {
        self.inner.flush()
    }
    pub fn close_flush(self) -> Result<(), Error> {
        self.inner.close_flush()
    }
    pub fn close(self) -> Result<(), Error> {
        self.inner.close()
    }
}
