<!--
SPDX-License-Identifier: BSD-3-Clause
SPDX-FileCopyrightText: 2026-2027 Imran Bin Gifary
-->

# Allocator: concurrency models and placement, draft v1 (Claude's draft, for Sen to modify)

Source: `allocator.md` sections 2 and 3. Terms:
- **Mode** (docs): `performance`, `balanced`, `safety`, `custom`. It only narrows which presets are allowed at mount.
- **Concurrency model**: how a request waits for others. Fixed at mount. Docs presets use Global or Per-zone.
- **Placement**: where a request's space comes from. Docs presets use Locality-First or Parallel-Spread. Sequential-Append is the temporary allocator (AS-010).
- The two axes are independent, so there are two functions: `acquire` (waits) and `pick_extent` (where).
- A preset is one pair: HDD = Global + Locality-First, SSD = Per-zone + Parallel-Spread.

## About
- **Purpose:** decide who may allocate now (`acquire`) and which space they get (`pick_extent`), then hand out a slip.
- **Non-goals:** freeing, hole reuse by the temporary allocator, preallocation, delayed allocation, the other hot-swap knobs.
- **Concurrency:** the lock is held only while deciding, never during the data write. The write runs later, inside the slip, in parallel with other slips.
- **Assumptions used:** AS-010, AS-013, AS-033 (slip unit is the file, FIFO), AS-034 (range map idea), AS-036.

## fn acquire
- Input: `model` (Global, PerZone, RangeMap), `request` (file id, range or extent set, `writes` bool)
- Output: `guard`
- PURPOSE: wait until this request may decide, in arrival order (FIFO) per file.
- PRE: `model` was fixed at mount and never changes while mounted (`allocator.md` section 2).
- POST: the caller holds `guard`; no conflicting request holds one.
- ERRORS: `Timeout` (optional; `# QUESTION:` do requests ever time out?)
- Steps:
  1. If `model` is Global:
     1. Take a ticket and wait for the one global lock in ticket order.
        - `# why:` the simplest model; one request decides at a time.
  2. If `model` is PerZone:
     1. `zones = zones_touched(request)`, sorted by zone id, lowest first.
        - `# why:` docs rule: a fixed order, lowest zone id first, so two requests cannot wait for each other forever.
     2. For each zone in that order: take its write lock if `request.writes`, otherwise its read lock.
  3. If `model` is RangeMap (Sen's idea, AS-034):
     1. Take the map's short mutex.
     2. While the request's range overlaps a live entry: join that entry's FIFO queue and wait, then retake the mutex.
     3. Insert the range into the map. Release the mutex.
        - `# why:` the mutex covers only the check and insert (microseconds); the data write is not under it.
        - `# QUESTION:` map keyed by file (AS-033), or by physical range?
  4. Return `guard` (remembers what was taken).

## fn release
- Input: `guard`
- Output: ok
- PURPOSE: let the next waiter in.
- Steps: Global: release the global lock. PerZone: release the zone locks in reverse order. RangeMap: take the mutex, remove the range, wake the first waiter in its queue, release the mutex.
- `# BUG?:` a crashed holder must not keep a lock forever. PerZone and Global locks live in RAM, so a restart clears them. Check the in-process case for a panic.

## fn pick_extent
- Input: `placement` (SequentialAppend, LocalityFirst, ParallelSpread), `request` (needed length, `hint`, `raw` bool), `free` (free-space view), `state` (placement state)
- Output: `extent` (start, length), or `NoSpace`
- PURPOSE: choose the physical space for one request.
- PRE: caller holds a `guard` that covers the free space it reads and changes.
- POST: the chosen space is marked used before the guard is released.
- Steps:
  1. If `placement` is SequentialAppend (temporary allocator):
     1. If `state.next_offset + length > device size`, return `NoSpace`. (Use the overflow-safe order from AS-025.)
     2. `extent = (state.next_offset, length)`; `state.next_offset += length`.
        - `# why:` one number that only moves forward; frees leave holes that are never reused (AS-010).
  2. If `placement` is LocalityFirst:
     1. `start = request.hint` (end of the file's last extent, or the start of its parent directory's zone).
     2. Search `free` outward from `start` for the nearest free run of at least `length`.
        - `# why:` on an HDD a short seek is the main cost.
     3. If `request.raw` and no single run is large enough, return `NoSpace`, even if the total free space is enough (ADR-027: one extent).
     4. If none is found, return `NoSpace`.
  3. If `placement` is ParallelSpread:
     1. Choose a zone: the one with the least load that has a free run of `length`.
        - `# why:` concurrent writers land in different zones, so under the Per-zone model they do not wait for each other.
     2. Run step 2 (LocalityFirst) inside that zone only.
  4. Mark `extent` used in `free`. Return `extent`.

## fn allocate
- Input: `request`, `model`, `placement`
- Output: `slip` (extent plus TTL), or Error
- PURPOSE: the one entry point a writer calls; the lock covers only the decision.
- Steps:
  1. `guard = acquire(model, request)`
  2. `extent = pick_extent(placement, request, free, state)`; on `NoSpace`, release and return the error.
  3. `slip = issue_slip(extent, ttl)` (live slip table, AS-035).
  4. `release(guard)`
  5. Return `slip`. The writer now writes inside the slip with no allocator involved.

## Test goals (one line each)
1. Global: 100 requests give non-overlapping extents, in arrival order.
2. PerZone: requests in different zones overlap in time; two requests in one zone do not.
3. RangeMap: non-overlapping requests are in flight at the same time; overlapping ones run FIFO.
4. Cross-zone requests never deadlock under many random orders.
5. SequentialAppend returns `NoSpace` exactly at the device end, with no overflow near `u64::MAX`.
6. `raw` request on a fragmented free map returns `NoSpace` while total free space is enough.
