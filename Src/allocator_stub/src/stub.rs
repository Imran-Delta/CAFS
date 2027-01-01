// SPDX-License-Identifier: BSD-3-Clause
// SPDX-FileCopyrightText: 2026-2027 Imran Bin Gifary

//! [STAND-IN] Replaced by the real allocator. Tests in this file are [PROPOSAL].
//!
//! The stub itself. Pseudo code: `Docs/allocator_stub.pseudo.md`.
//!
//! ASSUME AS-009: the allocator exists; this is the fake used to test the
//! I/O Engine. ASSUME AS-055: it only hands out a free range of the size
//! asked. One caller at a time, no locks.

use crate::clock::Clock;
use crate::slip::{Extent, Slip};

#[derive(Debug, PartialEq, Eq)]
pub enum StubError {
    /// A request for 0 bytes.
    ZeroLength,
    /// No single free run is big enough (even if the total free space is).
    NoSpace,
    /// `release` of a slip that is not live (never given, or already released).
    UnknownSlip,
    /// The free map given to `Stub::new` has overlapping runs, an empty run, or a run
    /// that leaves the device.
    BadFreeMap,
}

pub struct Stub<C: Clock> {
    /// Sorted by start; runs never overlap or touch (touching runs are merged).
    free_runs: Vec<Extent>,
    /// Slips given out and not yet released.
    live: Vec<Slip>,
    next_id: u64,
    ttl_ms: Option<u64>,
    clock: C,
    key: u64,
}

impl<C: Clock> Stub<C> {
    /// Build a stub with a free map the test chooses: one big run, or many
    /// small ones for fragmentation tests.
    pub fn new(
        mut free_runs: Vec<Extent>,
        device_size: u128,
        ttl_ms: Option<u64>,
        clock: C,
        key: u64,
    ) -> Result<Self, StubError> {
        free_runs.sort_by_key(|r| r.start);
        let mut merged: Vec<Extent> = Vec::new();
        for run in free_runs {
            // AS-025: no overflow; checked add first, then compare.
            let end = run.end().ok_or(StubError::BadFreeMap)?;
            if run.len == 0 || end > device_size {
                return Err(StubError::BadFreeMap);
            }
            if let Some(prev) = merged.last_mut() {
                // `prev` was validated, so its end fits in u128.
                let prev_end = prev.start + prev.len;
                if run.start < prev_end {
                    return Err(StubError::BadFreeMap);
                }
                if run.start == prev_end {
                    prev.len += run.len; // new end <= device_size, no overflow
                    continue;
                }
            }
            merged.push(run);
        }
        Ok(Stub {
            free_runs: merged,
            live: Vec::new(),
            next_id: 1,
            ttl_ms,
            clock,
            key,
        })
    }

    /// Give a slip for a free range of exactly `length` bytes, taken from the
    /// start of the largest free run (the first one if two are tied).
    /// `NoSpace` only when no single run is big enough: the fragmentation case.
    pub fn allocate(
        &mut self,
        file_id: u64,
        length: u128,
        writes: bool,
    ) -> Result<Slip, StubError> {
        if length == 0 {
            return Err(StubError::ZeroLength);
        }
        // `max_by_key` keeps the last of equal maxima, so walk the runs in
        // reverse: the last one seen is then the first (lowest start).
        let best = self
            .free_runs
            .iter()
            .enumerate()
            .rev()
            .max_by_key(|(_, run)| run.len)
            .map(|(i, _)| i);
        let i = best.ok_or(StubError::NoSpace)?;
        if self.free_runs[i].len < length {
            return Err(StubError::NoSpace);
        }

        let extent = Extent {
            start: self.free_runs[i].start,
            len: length,
        };
        // Shrink the run from its front; start + length <= its end, so no overflow.
        let run = &mut self.free_runs[i];
        run.start += length;
        run.len -= length;
        if run.len == 0 {
            self.free_runs.remove(i);
        }

        let deadline_ms = self
            .ttl_ms
            .map(|ttl| self.clock.now_ms().saturating_add(ttl));
        let mut slip = Slip {
            id: self.next_id,
            file_id,
            extent,
            writes,
            deadline_ms,
            tag: 0,
        };
        self.next_id += 1;
        slip.sign(self.key);
        self.live.push(slip.clone());
        Ok(slip)
    }

    /// Give the range back so a test can free and then allocate again.
    /// Uses the stub's own copy of the slip, not the caller's, so a caller
    /// that changed its copy cannot free a range it was never given.
    pub fn release(&mut self, slip: &Slip) -> Result<(), StubError> {
        let given = self.end_slip(slip)?;
        self.free(given.extent);
        Ok(())
    }

    /// End a slip but keep its range taken (used by `disk_alloc` once a file
    /// is in the table). Returns the stub's own copy.
    pub fn end_slip(&mut self, slip: &Slip) -> Result<Slip, StubError> {
        let pos = self.position(slip)?;
        Ok(self.live.remove(pos))
    }

    /// The stub's own copy of a live slip.
    pub fn live_slip(&self, slip: &Slip) -> Result<&Slip, StubError> {
        Ok(&self.live[self.position(slip)?])
    }

    /// True if any slip for this file is still out.
    pub fn has_live(&self, file_id: u64) -> bool {
        self.live.iter().any(|s| s.file_id == file_id)
    }

    /// A slip on a range that is already taken (to read a stored file).
    /// The caller must know the range belongs to `file_id`.
    pub fn grant_existing(&mut self, file_id: u64, extent: Extent, writes: bool) -> Slip {
        let deadline_ms = self
            .ttl_ms
            .map(|ttl| self.clock.now_ms().saturating_add(ttl));
        let mut slip = Slip {
            id: self.next_id,
            file_id,
            extent,
            writes,
            deadline_ms,
            tag: 0,
        };
        self.next_id += 1;
        slip.sign(self.key);
        self.live.push(slip.clone());
        slip
    }

    /// True if the slip's deadline has passed.
    pub fn expired(&self, slip: &Slip) -> bool {
        slip.deadline_ms.is_some_and(|d| self.clock.now_ms() >= d)
    }

    /// Put a taken range back in the free map and merge it with its neighbours.
    /// The caller must know no slip and no table entry still covers it.
    pub fn free(&mut self, extent: Extent) {
        let at = self.free_runs.partition_point(|r| r.start < extent.start);
        self.free_runs.insert(at, extent);
        // Merge with the next run, then with the previous one.
        if at + 1 < self.free_runs.len() {
            let (cur, next) = (self.free_runs[at], self.free_runs[at + 1]);
            if cur.start + cur.len == next.start {
                self.free_runs[at].len += next.len;
                self.free_runs.remove(at + 1);
            }
        }
        if at > 0 {
            let (prev, cur) = (self.free_runs[at - 1], self.free_runs[at]);
            if prev.start + prev.len == cur.start {
                self.free_runs[at - 1].len += cur.len;
                self.free_runs.remove(at);
            }
        }
    }

    fn position(&self, slip: &Slip) -> Result<usize, StubError> {
        self.live
            .iter()
            .position(|s| s.id == slip.id)
            .ok_or(StubError::UnknownSlip)
    }

    /// The free map, sorted, for tests to inspect.
    pub fn free_runs(&self) -> &[Extent] {
        &self.free_runs
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::FakeClock;

    const KEY: u64 = 0x5eed;
    const GIB: u128 = 1 << 30;

    fn ext(start: u128, len: u128) -> Extent {
        Extent { start, len }
    }

    fn stub(runs: Vec<Extent>, size: u128) -> Stub<FakeClock> {
        Stub::new(runs, size, None, FakeClock::new(0), KEY).unwrap()
    }

    fn overlaps(a: &Extent, b: &Extent) -> bool {
        a.start < b.start + b.len && b.start < a.start + a.len
    }

    // Goal: the 1 GiB copy case. Ask for 1 GiB on a 2 GiB image, get exactly that.
    #[test]
    fn one_gib_request_gets_exactly_one_gib() {
        let mut s = stub(vec![ext(0, 2 * GIB)], 2 * GIB);
        let slip = s.allocate(7, GIB, true).unwrap();
        assert_eq!(slip.extent, ext(0, GIB));
        assert_eq!(slip.file_id, 7);
        assert!(slip.writes);
        assert_eq!(s.free_runs(), &[ext(GIB, GIB)]);
    }

    // Goal: the range comes from the largest free run.
    #[test]
    fn takes_the_largest_run() {
        let mut s = stub(vec![ext(0, 10), ext(100, 50), ext(200, 20)], 1000);
        let slip = s.allocate(1, 5, true).unwrap();
        assert_eq!(slip.extent, ext(100, 5));
        assert_eq!(s.free_runs(), &[ext(0, 10), ext(105, 45), ext(200, 20)]);
    }

    // Goal: two runs of equal size give the first (lowest start), so results are predictable.
    #[test]
    fn a_tie_takes_the_first_run() {
        let mut s = stub(vec![ext(50, 10), ext(0, 10)], 1000);
        assert_eq!(s.allocate(1, 4, true).unwrap().extent, ext(0, 4));
    }

    // Goal: a request for 0 bytes is an error, not an empty slip.
    #[test]
    fn zero_length_is_an_error() {
        let mut s = stub(vec![ext(0, 10)], 10);
        assert_eq!(s.allocate(1, 0, true), Err(StubError::ZeroLength));
    }

    // Goal: NoSpace when the total free space is enough but no single run is,
    // and the free map is left unchanged.
    #[test]
    fn fragmented_map_gives_no_space_and_changes_nothing() {
        let runs = vec![ext(0, 10), ext(20, 10), ext(40, 10)];
        let mut s = stub(runs.clone(), 100);
        assert_eq!(s.allocate(1, 15, true), Err(StubError::NoSpace));
        assert_eq!(s.free_runs(), runs.as_slice());
        assert!(s.allocate(1, 10, true).is_ok());
    }

    // Goal: an empty free map gives NoSpace.
    #[test]
    fn empty_map_gives_no_space() {
        let mut s = stub(vec![], 100);
        assert_eq!(s.allocate(1, 1, true), Err(StubError::NoSpace));
    }

    // Goal: slips never overlap and stay inside the free run.
    #[test]
    fn allocations_never_overlap() {
        let mut s = stub(vec![ext(0, 1000)], 1000);
        let slips: Vec<Slip> = (0..20).map(|i| s.allocate(i, 7, true).unwrap()).collect();
        for (i, a) in slips.iter().enumerate() {
            assert!(a.extent.end().unwrap() <= 1000);
            for b in &slips[i + 1..] {
                assert!(!overlaps(&a.extent, &b.extent));
            }
        }
    }

    // Goal: release, then allocate again, returns the same range.
    #[test]
    fn released_range_comes_back() {
        let mut s = stub(vec![ext(0, 10)], 10);
        let a = s.allocate(1, 10, true).unwrap();
        assert!(s.free_runs().is_empty());
        s.release(&a).unwrap();
        assert_eq!(s.allocate(1, 10, true).unwrap().extent, ext(0, 10));
    }

    // Goal: released neighbours merge back into one run, in any release order.
    #[test]
    fn release_merges_neighbours() {
        let mut s = stub(vec![ext(0, 30)], 30);
        let a = s.allocate(1, 10, true).unwrap();
        let b = s.allocate(1, 10, true).unwrap();
        let c = s.allocate(1, 10, true).unwrap();
        s.release(&b).unwrap();
        assert_eq!(s.free_runs(), &[ext(10, 10)]);
        s.release(&a).unwrap();
        assert_eq!(s.free_runs(), &[ext(0, 20)]);
        s.release(&c).unwrap();
        assert_eq!(s.free_runs(), &[ext(0, 30)]);
    }

    // Goal: releasing twice, or a slip never given, is an error.
    #[test]
    fn unknown_or_repeated_release_is_an_error() {
        let mut s = stub(vec![ext(0, 10)], 10);
        let a = s.allocate(1, 5, true).unwrap();
        let mut forged = a.clone();
        forged.id = 999;
        assert_eq!(s.release(&forged), Err(StubError::UnknownSlip));
        assert!(s.release(&a).is_ok());
        assert_eq!(s.release(&a), Err(StubError::UnknownSlip));
    }

    // Goal: a caller that changed its copy of a slip cannot free a bigger range.
    #[test]
    fn release_uses_the_stubs_own_copy() {
        let mut s = stub(vec![ext(0, 30)], 30);
        let mut a = s.allocate(1, 10, true).unwrap();
        a.extent.len = 1000;
        s.release(&a).unwrap();
        assert_eq!(s.free_runs(), &[ext(0, 30)]);
    }

    // Goal: ids count up from 1.
    #[test]
    fn ids_count_up() {
        let mut s = stub(vec![ext(0, 100)], 100);
        let ids: Vec<u64> = (0..3).map(|_| s.allocate(1, 1, true).unwrap().id).collect();
        assert_eq!(ids, vec![1, 2, 3]);
    }

    // Goal: the deadline is now + ttl on the given clock; no ttl means never.
    #[test]
    fn deadline_follows_ttl_and_clock() {
        let clock = FakeClock::new(1000);
        let mut s = Stub::new(vec![ext(0, 100)], 100, Some(500), clock.clone(), KEY).unwrap();
        assert_eq!(s.allocate(1, 1, true).unwrap().deadline_ms, Some(1500));
        clock.advance(200);
        assert_eq!(s.allocate(1, 1, true).unwrap().deadline_ms, Some(1700));

        let mut forever = stub(vec![ext(0, 100)], 100);
        assert_eq!(forever.allocate(1, 1, true).unwrap().deadline_ms, None);
    }

    // Goal: the tag verifies, and any changed field or a wrong key fails it.
    #[test]
    fn tag_detects_changes() {
        let clock = FakeClock::new(0);
        let mut s = Stub::new(vec![ext(0, 100)], 100, Some(10), clock, KEY).unwrap();
        let good = s.allocate(3, 8, true).unwrap();
        assert!(good.verify(KEY));
        assert!(!good.verify(KEY + 1));

        let mut t = good.clone();
        t.id += 1;
        assert!(!t.verify(KEY));
        let mut t = good.clone();
        t.file_id += 1;
        assert!(!t.verify(KEY));
        let mut t = good.clone();
        t.extent.start += 1;
        assert!(!t.verify(KEY));
        let mut t = good.clone();
        t.extent.len += 1;
        assert!(!t.verify(KEY));
        let mut t = good.clone();
        t.writes = !t.writes;
        assert!(!t.verify(KEY));
        let mut t = good.clone();
        t.deadline_ms = None;
        assert!(!t.verify(KEY));
        let mut t = good.clone();
        t.deadline_ms = Some(11);
        assert!(!t.verify(KEY));
    }

    // Goal: a bad free map is refused (overlap, past the device, empty run, overflow).
    #[test]
    fn bad_free_maps_are_refused() {
        let new =
            |runs: Vec<Extent>, size: u128| Stub::new(runs, size, None, FakeClock::new(0), KEY);
        assert!(matches!(
            new(vec![ext(0, 10), ext(5, 10)], 100),
            Err(StubError::BadFreeMap)
        ));
        assert!(matches!(
            new(vec![ext(95, 10)], 100),
            Err(StubError::BadFreeMap)
        ));
        assert!(matches!(
            new(vec![ext(10, 0)], 100),
            Err(StubError::BadFreeMap)
        ));
        assert!(matches!(
            new(vec![ext(u128::MAX, 5)], u128::MAX),
            Err(StubError::BadFreeMap)
        ));
    }

    // Goal: runs given unsorted or touching end up sorted and merged.
    #[test]
    fn new_sorts_and_merges() {
        let s = stub(vec![ext(10, 10), ext(0, 10), ext(40, 5)], 100);
        assert_eq!(s.free_runs(), &[ext(0, 20), ext(40, 5)]);
    }

    // Goal: no overflow or panic at the top of the u128 range (AS-025, AS-031).
    #[test]
    fn works_at_the_top_of_u128() {
        let top = u128::MAX;
        let mut s = stub(vec![ext(top - 100, 100)], top);
        let slip = s.allocate(1, 100, true).unwrap();
        assert_eq!(slip.extent.end(), Some(top));
        assert!(s.free_runs().is_empty());
        assert_eq!(s.allocate(1, 1, true), Err(StubError::NoSpace));
    }
}
