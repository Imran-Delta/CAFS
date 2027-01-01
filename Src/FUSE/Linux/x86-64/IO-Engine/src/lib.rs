// SPDX-License-Identifier: BSD-3-Clause
// SPDX-FileCopyrightText: 2026-2027 Imran Bin Gifary

//! CAFS I/O Engine, from `Docs/io_engine.pseudo.md` v2.3. Linux only.
//!
//! Tags: [FINAL] decided, [STAND-IN] to be swapped out, [PROPOSAL] test code
//! or a choice not yet agreed. Untagged code follows the pseudo code, which is
//! still a draft.

pub mod device;
pub mod engine;

#[cfg(test)]
mod tests;

pub use device::{Device, FileDevice};
pub use engine::{Engine, Ensure, Error};
