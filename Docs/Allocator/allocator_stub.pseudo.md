<!--
SPDX-License-Identifier: BSD-3-Clause
SPDX-FileCopyrightText: 2026-2027 Imran Bin Gifary
-->

# Allocator stub for I/O Engine tests, draft v1 (Claude's draft, for Sen to modify)

This is the fake allocator of AS-009. It is not the temporary allocator (AS-010) and not the real one.

## About
- **Purpose:** hand out a slip at once for a free range of the size asked, so Set 2 (slip checks) and Set 1 tests have something to hold.
- **Non-goals:** waiting, concurrency models, zones, placement policy, revocation, hole-reuse rules, persistence.
- **Concurrency:** none. One test thread calls it.
- **Assumptions used:** AS-009, AS-025 (overflow-safe range maths), AS-031 (u128), AS-033 (slip unit is the file; the stub only stores the file id).
- **Slip shape (proposed, not agreed):** `id` (counts up), `file_id`, `extent` (start, length; u128), `writes` (bool), `deadline` (monotonic; `none` = never), `tag` (keyed hash over the other fields, test key).
- **State:** `free_runs` (sorted list of start, length), `live` (slips given out and not released), `next_id`.

## fn new
- Input: `free_runs`, `device_size`, `ttl` (optional), `clock` (injectable, so TTL tests are exact), `key` (for the slip tag)
- Output: `stub`, or Error (`BadFreeMap`)
- PURPOSE: build a stub with a free map the test chooses (one big run, or many small ones for fragmentation tests).
- PRE: runs do not overlap, are not empty, and lie inside `device_size`; otherwise `BadFreeMap`.
- Steps: sort the runs by start; check the PRE (overflow-safe, AS-025); merge runs that touch; store the inputs; `next_id = 1`; `live = empty`; return.

## fn allocate
- Input: `file_id`, `length`, `writes`
- Output: `slip`, or Error (`ZeroLength`, `NoSpace`)
- PURPOSE: give a slip for a free range of exactly `length`.
- POST: the range is removed from `free_runs`, so no two live slips overlap.
- Steps:
  1. If `length` is 0, return `ZeroLength`.
  2. Pick the largest run in `free_runs` (the first one if tied).
     - `# why:` `NoSpace` then happens only when no run is big enough, which is the fragmentation test case.
  3. If that run is shorter than `length`, return `NoSpace`, even if the total free space is enough.
  4. `extent = (run.start, length)`. Shrink the run from its front; drop it if it is now empty.
  5. Build the slip: `id = next_id`, then `next_id += 1`; `deadline = clock.now + ttl`, or `none` if no `ttl`; `tag = sign(fields)`.
  6. Add the slip to `live`. Return it.

## fn release
- Input: `slip`
- Output: ok, or Error (`UnknownSlip`)
- PURPOSE: give the range back so a test can free and then allocate again.
- Steps:
  1. If `slip.id` is not in `live`, return `UnknownSlip`.
  2. Remove it from `live`. Put the extent of the stub's own copy (not the caller's) back into `free_runs`, merged with any run next to it.
     - `# why:` a caller that changed its copy cannot free a range it was never given.

## Test goals (I/O Engine, one line each)
1. 1 GiB copy: ask for 1 GiB on a 2 GiB image; the write passes every slip check and the data reads back equal.
2. A write one byte before or after the extent is rejected, also near `u64::MAX`.
3. Two allocations never overlap.
4. A request larger than the largest run gives `NoSpace` while the total free space is enough.
5. A slip past its `deadline` is rejected (fake clock).
6. A slip with a changed length or start is rejected by its `tag`.
7. `release` then `allocate` returns the same range.

## Questions
- `# QUESTION:` is `deadline` in time (ms) or in ticks? The stub works with either through `clock`.
- `# QUESTION:` the revocation hook (a flag or epoch the wrapper can read) is left out until slip method (b) is chosen. Agree?
