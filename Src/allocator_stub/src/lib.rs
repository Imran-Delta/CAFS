// SPDX-License-Identifier: BSD-3-Clause
// SPDX-FileCopyrightText: 2026 Sen

//! [STAND-IN] Replaced by the real allocator. Tests in this file are [PROPOSAL].
//!
//! Stub allocator for I/O Engine tests (AS-009, AS-055).
//!
//! It hands out a slip at once for a free range of the size asked, with no
//! other logic: no waiting, no zones, no placement policy, no revocation.
//! Pseudo code: `Docs/allocator_stub.pseudo.md`.

pub mod clock;
pub mod disk_alloc;
pub mod slip;
pub mod stub;

pub use clock::{Clock, FakeClock};
pub use disk_alloc::{AllocError, CkReport, DiskAlloc, Entry, TableDisk};
pub use slip::{Extent, Slip};
pub use stub::{Stub, StubError};
