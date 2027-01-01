// SPDX-License-Identifier: BSD-3-Clause
// SPDX-FileCopyrightText: 2026-2027 Imran Bin Gifary

//! [STAND-IN] Replaced when the real allocator defines the slip.
//!
//! The slip: a lease on a range of the device.
//!
//! ASSUME AS-045: a slip is given to the holder (not shared) and ends at its
//! deadline. The field list is proposed (AS-048), not agreed.

/// A byte range on the device. Offsets and lengths are u128 (AS-031).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Extent {
    pub start: u128,
    pub len: u128,
}

impl Extent {
    /// One past the last byte, or `None` if that does not fit in u128.
    pub fn end(&self) -> Option<u128> {
        self.start.checked_add(self.len)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Slip {
    pub id: u64,
    /// File the slip is for (the slip unit is the file, AS-033).
    pub file_id: u64,
    pub extent: Extent,
    /// A write needs a slip with this set.
    pub writes: bool,
    /// Milliseconds on the clock; `None` means it never expires.
    pub deadline_ms: Option<u64>,
    /// Keyed hash over every other field.
    pub tag: u64,
}

impl Slip {
    /// Set `tag` for the current fields.
    pub fn sign(&mut self, key: u64) {
        self.tag = self.compute_tag(key);
    }

    /// True if `tag` matches the current fields.
    pub fn verify(&self, key: u64) -> bool {
        self.tag == self.compute_tag(key)
    }

    // Test-only tag: keyed FNV-1a over the key and every field except `tag`.
    // It catches mistakes, not attackers (AS-047: bugs-only threat model).
    // The real tag will be a proper keyed hash (for example blake3 keyed mode)
    // once the Set 2 wrapper exists.
    fn compute_tag(&self, key: u64) -> u64 {
        const PRIME: u64 = 0x0000_0100_0000_01b3;
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        let mut feed = |bytes: &[u8]| {
            for b in bytes {
                h ^= u64::from(*b);
                h = h.wrapping_mul(PRIME);
            }
        };
        feed(&key.to_le_bytes());
        feed(&self.id.to_le_bytes());
        feed(&self.file_id.to_le_bytes());
        feed(&self.extent.start.to_le_bytes());
        feed(&self.extent.len.to_le_bytes());
        feed(&[u8::from(self.writes)]);
        match self.deadline_ms {
            None => feed(&[0]),
            Some(ms) => {
                feed(&[1]);
                feed(&ms.to_le_bytes());
            }
        }
        h
    }
}
