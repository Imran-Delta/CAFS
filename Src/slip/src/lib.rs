// SPDX-License-Identifier: BSD-3-Clause
// SPDX-FileCopyrightText: 2026-2027 Imran Bin Gifary

//! Slips: what a slip is, its clock, and the wrapper that checks one before
//! every read or write. Shared code. The I/O Engine knows nothing about it.

pub mod clock;
pub mod granted;
pub mod slip;

#[cfg(test)]
mod tests;

pub use clock::{Clock, FakeClock, Mono};
pub use granted::{GrantError, Granted};
pub use slip::{Extent, Slip};
