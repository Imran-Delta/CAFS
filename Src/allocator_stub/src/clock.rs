// SPDX-License-Identifier: BSD-3-Clause
// SPDX-FileCopyrightText: 2026 Sen

//! [STAND-IN] Replaced by the real allocator. Tests in this file are [PROPOSAL].
//!
//! Time source for slip deadlines.
//!
//! ASSUME AS-045: deadlines are in milliseconds. The real clock will be a
//! monotonic one (Claude's suggestion, not confirmed). Only tests use the
//! stub today, so only the fake clock exists; the real one is written when
//! something needs it.

use std::cell::Cell;
use std::rc::Rc;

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
