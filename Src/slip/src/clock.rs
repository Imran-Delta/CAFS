// SPDX-License-Identifier: BSD-3-Clause
// SPDX-FileCopyrightText: 2026-2027 Imran Bin Gifary

//! [STAND-IN] Replaced when the real allocator defines the slip.
//!
//! Time source for slip deadlines.
//!
//! ASSUME AS-045: deadlines are in milliseconds. The real clock will be a
//! monotonic one (Claude's suggestion, not confirmed): `Mono` for programs,
//! `FakeClock` for tests.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Instant;

/// Milliseconds on a clock that only moves forward.
pub trait Clock {
    fn now_ms(&self) -> u64;
}

/// Test clock: time moves only when the test calls `advance`.
/// Clones share the same time, so a test keeps one handle and gives the
/// other to the stub.
#[derive(Clone, Debug, Default)]
pub struct FakeClock(Rc<Cell<u64>>);

impl FakeClock {
    pub fn new(start_ms: u64) -> Self {
        FakeClock(Rc::new(Cell::new(start_ms)))
    }

    pub fn advance(&self, ms: u64) {
        self.0.set(self.0.get().saturating_add(ms));
    }
}

impl Clock for FakeClock {
    fn now_ms(&self) -> u64 {
        self.0.get()
    }
}

/// Milliseconds since the given start (monotonic).
#[derive(Clone)]
pub struct Mono(pub Instant);

impl Clock for Mono {
    fn now_ms(&self) -> u64 {
        self.0.elapsed().as_millis() as u64
    }
}
