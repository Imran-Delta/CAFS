<!--
SPDX-License-Identifier: BSD-3-Clause
SPDX-FileCopyrightText: 2026-2027 Imran Bin Gifary
-->

# IO Engine: bare engine (Part 1) and wrappers (Part 2) (Claude's draft v2.3, for Sen to modify)

Tags: `# ASSUME AS-xxx`, `# QUESTION:`, `# BUG?:`. Types: `u128` for offsets, sizes and lengths (AS-031).
Name `ensure_at` is a placeholder (see QUESTION Q1). the names `close_flush` and `close` are Q3.

Layout: Part 1 is the bare engine (Set 1). Part 2 is the wrappers (Set 2), one per card, each stacked on the layer below. Limits and settings live in `io_engine.md`; this file is the logic.

# Part 1: bare engine (Set 1)

## About

- **Purpose:** read, write, flush and compare-I/O on one device or image file, by byte offset.
- **Non-goals:** allocator, grants, counters, checksums, fault injection (all Set 2). No locks. No atomic compare-then-write (later). No O_DIRECT and no alignment handling (later, AS-023).
- **Depends on:** OS file API only. Black box to callers (AS-001).
- **Used by:** Set 2 wrappers, anchors, allocator, tests.
- **State:** `handle`, `size` (u128, read once at open), `read_only` (bool), `sector_sizes` (logical and physical, u128 each, read once at open), `scratch` (bytes, reused by `ensure_at`).
- **Concurrency:** `read_at`, `write_at`, `flush` and `ensure_at` take the engine shared (`&self` in Rust), so they may run at the same time. The engine promises nothing about overlapping ranges: the caller (the allocator, through slips) keeps writers apart (AS-013, AS-030). `ensure_at` uses a buffer per call, not the shared `scratch`; `max_ensure_len` is still its limit.
- **Platform differences:**
  - Linux: `open`, `pread`, `pwrite`, `fdatasync`, `fstat` or `ioctl BLKGETSIZE64`.
  - Windows (deferred, Linux only for now): `CreateFileW`, `ReadFile` and `WriteFile` with an offset, `FlushFileBuffers`, `GetFileSizeEx` or `IOCTL_DISK_GET_LENGTH_INFO` (unverified).
- **Assumptions used:** AS-001, AS-024 (short transfers), AS-025 (no overflow), AS-031 (u128 to u64), AS-052 (close).

Shared terms:
- `OS_READ(handle, buf, offset)` and `OS_WRITE(handle, data, offset)` mean one OS call. Each returns the number of bytes moved, or an OS error code.
- Errors: `NotFound`, `Permission`, `Busy`, `SizeUnknown`, `OutOfRange`, `ReadOnly`, `TooLong`, `BadLength`, `UnexpectedEof`, `WriteZero`, `Io(code)`.

---

## fn open
- Input: `path` (text), `read_only` (bool, default false), `exclusive` (bool, default false), `max_ensure_len` (u128, default 1 MiB)
- Output: `engine`, or Error
- PURPOSE: start the engine on a device or image file. This is the library's `Minput`; its paired output is the engine or the Error.
- PRE: `path` names an existing device or file.
- POST: `handle` is open (read-write unless `read_only`); if `exclusive`, the device is claimed until the engine is closed; `size` is known; `scratch` is allocated with `max_ensure_len` bytes.
- ERRORS: `NotFound`, `Permission`, `Busy`, `SizeUnknown`
- ASSUME: AS-001
- Steps:
  1. OS open the path, read-only or read-write. If `exclusive`, claim the device in the same call (Linux block device: `O_EXCL`; Windows deferred).
     - `# why:` the mode is fixed for the life of the engine; no reopen (see `tried.md`).
     - `# why:` the claim stops a second CAFS mount, or `mkfs`, on a device in use. An image file has no `O_EXCL`, so it takes an advisory `flock` instead (agreed "for now", to be justified later). The allocator always holds the claim. Workers open with `exclusive` false and are not blocked by it (probes B3 and B4, real partition).
     - `# QUESTION: Q4` a plain image file has no `O_EXCL`. Claim it with an advisory lock (`flock`) instead? Probes P5 and P6.
  2. If the OS says no file, return `NotFound`; if denied, `Permission`; if `exclusive` and the claim is refused, `Busy`.
  3. Ask the OS for the size in bytes (file: `fstat`; block device: `ioctl`). If it cannot be found, close and return `SizeUnknown`.
     - `# BUG?:` a directory opens read-only without error and reports a size, then every read fails. After `fstat`, accept only a regular file or a block device. Probes P4 and P4b.
  4. Widen the size to u128 and store it. Then find the sector sizes (block device: `ioctl`); if the OS has none (plain file), store 4096 and 4096.
     - `# why:` default 4 KiB for now. `io_engine.md` section 6 compares them with the Superblock at mount.
  5. Allocate `scratch`.
     - `# why:` allocating inside `ensure_at` would put memory allocation on the write path. A pagefile on this filesystem would need that path to never allocate.
     - `# QUESTION: Q2` is a fixed scratch size at open acceptable? 1 MiB is my guess. Deferred (Sen): the stub and the beta tests do not use `ensure_at`, so 1 MiB of RAM stays for now.
- Return: `engine`
- Error: any of the above

## fn size
- Input: none
- Output: `u128`
- PURPOSE: report the device size in bytes.
- PRE: engine is open.
- POST: nothing changes.
- ERRORS: none
- Steps:
  1. Return `size`.
     - `# why:` read once at open; a resize while open is not tracked (`decisions.md` K1).
- Return: `size`

## fn sector_sizes
- Input: none
- Output: (logical, physical), both u128 bytes
- PURPOSE: report the sector sizes found at open.
- PRE: engine is open.
- POST: nothing changes.
- ERRORS: none
- Steps:
  1. Return `sector_sizes`.
     - `# why:` read once at open, like `size`. A plain file has none, so it reports 4096 and 4096 (default for now).
- Return: (logical, physical)

## fn read_at
- Input: `offset` (u128), `buf` (bytes, **out**; the length of `buf` is the count)
- Output: ok, or Error
- PURPOSE: fill `buf` with the bytes stored at `offset`.
- PRE: engine is open.
- POST: `buf` holds exactly `len(buf)` bytes from the device.
- ERRORS: `OutOfRange`, `UnexpectedEof`, `Io(code)`
- ASSUME: AS-024, AS-025
- Steps:
  1. If `offset > size`, error `OutOfRange`.
  2. If `len(buf) > size - offset`, error `OutOfRange`.
     - `# why:` subtract, never add, so the check cannot overflow (AS-025).
     - After steps 1 and 2, `offset + len(buf) <= size`, and `size` came from the OS as a u64, so every later u128 to u64 conversion in this function is safe. This is the single place AS-031 is enforced.
  3. `done = 0`
  4. While `done < len(buf)`:
     1. `n = OS_READ(handle, buf[done..], offset + done)`
        - `# why:` the OS may return fewer bytes than asked (AS-024), so loop.
     2. If the OS call was interrupted, repeat the loop without changing `done`.
     3. If the OS gave an error code, error `Io(code)`.
     4. If `n == 0`, error `UnexpectedEof`.
        - `# why:` without this check a device that shrank would loop forever.
     5. `done = done + n`
- Return: ok
- Error: as listed

## fn write_at
- Input: `offset` (u128), `data` (bytes, **in**)
- Output: ok, or Error
- PURPOSE: store `data` at `offset`.
- PRE: engine is open read-write.
- POST: all of `data` has been handed to the OS (not necessarily on the platter; see `flush`).
- ERRORS: `ReadOnly`, `OutOfRange`, `WriteZero`, `Io(code)`
- ASSUME: AS-024, AS-025
- Steps:
  1. If `read_only`, error `ReadOnly`.
  2. Same range checks as `read_at` steps 1 and 2.
     - `# why:` never grow the file and never write past the end of a device.
  3. Loop exactly as `read_at` step 4, with `OS_WRITE`. A return of 0 bytes is `WriteZero` here, not `UnexpectedEof`.
     - `# BUG?:` (settled in v2) a write that returns 0 forever must not spin, so 0 is an error. It has no OS code, so it gets its own name.
- Return: ok
- Error: as listed

## fn flush
- Input: none
- Output: ok, or Error
- PURPOSE: ask the OS to push all written data to the device.
- PRE: engine is open.
- POST: every earlier `write_at` and `ensure_at` write is on stable storage, if the device tells the truth (`00-open-questions.md` N12).
- ERRORS: `Io(code)`
- ASSUME: AS-022
- Steps:
  1. If `read_only`, return ok.
     - `# why:` nothing can be dirty.
  2. `fdatasync(handle)`, or `FlushFileBuffers` on Windows.
     - `# why:` `fdatasync` skips file metadata such as the modified time, which is not needed for a raw device or a fixed-size image.
- Return: ok
- Error: `Io(code)`

## fn ensure_at   `# QUESTION: Q1` better name? Candidates: `ensure_at` (afterwards the device holds these bytes), `cmpio_at`, `update_at`
- Input:
  - `offset` (u128)
  - `data` (bytes, **in**: what the device should hold afterwards)
  - `expected` (bytes or none, **in**: if given, the device must hold these now before `data` is written)
  - `dry` (bool, default false)
- Output: `Same`, `Written`, `WouldWrite`, or `Mismatch`; or Error
- PURPOSE: compare what the device holds with what the caller gives, in one call, and write only when needed. Saves a write when nothing changed, and does the check right after the read while the bytes are still in the CPU cache.
- PRE: engine is open; `len(data) <= max_ensure_len`; if `expected` is given, `len(expected) == len(data)`; the caller holds the range alone (AS-030).
- POST (not dry): `Same` and `Written` mean the device now holds `data`. `Mismatch` means nothing was written. (dry): nothing was written ever.
- ERRORS: `ReadOnly`, `OutOfRange`, `TooLong`, `BadLength`, `UnexpectedEof`, `WriteZero`, `Io(code)`
- ASSUME: AS-024, AS-025, AS-030
- Steps:
  1. If `len(data) > max_ensure_len`, error `TooLong`.
     - `# why:` `scratch` is fixed size; the caller splits larger ranges.
  2. If `expected` is given and `len(expected) != len(data)`, error `BadLength`.
  3. If not `dry` and `read_only`, error `ReadOnly`.
     - `# why:` a dry check on a read-only engine is useful and harmless.
     - `# QUESTION:` or fail early even when dry, for simplicity?
  4. `read_at(offset, scratch[0..len(data)])`. Any error is returned as is, including `OutOfRange`.
     - `# why:` this single read is the whole cost of the call when the bytes are equal.
  5. `reference = expected` if given, otherwise `data`.
  6. `equal = (scratch[0..len] == reference)`, the whole range at once.
     - `# QUESTION:` whole-range compare only in v1 (a write is skipped only when everything matches). Per-byte and per-bit modes would change only what is reported, not what is written (the device writes whole sectors), so I left them out of v1.
  7. If `expected` is none:
     1. If `equal`, return `Same`.
        - `# why:` this is the "if the same, skip the write" case.
     2. If `dry`, return `WouldWrite`.
     3. `write_at(offset, data)`, then return `Written`.
  8. If `expected` is given:
     1. If not `equal`, return `Mismatch`.
        - `# why:` the device does not hold what the caller expects; writing now could destroy newer data.
     2. If `dry`, return `WouldWrite`.
     3. `write_at(offset, data)`, then return `Written`.
        - `# BUG?:` this is a compare-and-swap that is NOT atomic (AS-030). Another writer can change the range between step 4 and step 8.3.
- Return: `Same`, `Written`, `WouldWrite` or `Mismatch`
- Error: as listed

## fn close_flush   `# QUESTION: Q3` names? `close_flush` and `close` are placeholders.
- Input: none (consumes the engine)
- Output: ok, or Error
- PURPOSE: the graceful stop, the first Ctrl+C: flush, then close the handle. The allocator runs it at the end of the start-up chain (AS-052).
- PRE: engine is open.
- POST: the handle is closed whatever happened, and the engine cannot be used again. ok means everything written is on stable storage, as in `flush`.
- ERRORS: `Io(code)` (from the flush or from the OS close)
- ASSUME: AS-052
- Steps:
  1. `flush()`. Keep the result.
     - `# why:` this blocks until the drive reports done, and it cannot be interrupted. The process that listens for Ctrl+C (the manager) never runs it on its own listening thread, so the manager always stays responsive.
  2. OS close of the handle, always, even if step 1 failed.
     - `# why:` a failed flush must not leak the handle.
  3. If step 1 failed, return its error. Else if the close failed, return that. Else ok.
- Return: ok
- Error: as listed

## fn close
- Input: none (consumes the engine)
- Output: ok, or Error
- PURPOSE: the hard stop, the second Ctrl+C: close the handle with no flush.
- PRE: engine is open.
- POST: the handle is closed and the engine cannot be used again. Nothing says the written data is on stable storage.
- ERRORS: `Io(code)`
- ASSUME: AS-052
- Steps:
  1. OS close of the handle.
     - `# why:` this is also what happens if the engine is dropped without either call, so a forgotten close cannot hang anything.
     - `# BUG?:` this is not a kill. The OS usually still writes out data it already holds after the handle closes. What is lost is the guarantee, not necessarily the data. After a crash or power cut, written but unflushed data may or may not be there.
- Return: ok
- Error: `Io(code)`

---

## Test goals, Part 1 (one line each, for later)
1. `read_at` and `write_at` agree with an in-memory model (`RamDevice`) for random offsets and lengths, including 0 length, the last byte and one byte past the end.
2. A device that returns short reads and writes (AS-024) still gives correct results.
3. `ensure_at` on equal data causes 0 device writes (counting device); on different data exactly 1 write of the full range.
4. `expected` mismatch writes nothing; `dry` never writes in any case.
5. Offsets near `u64::MAX` and above return `OutOfRange` and never panic.
6. `close_flush` calls the flush, then closes, even when the flush fails; `close` never calls the flush (counting device).
7. A plain file or image reports sector sizes 4096 and 4096.
8. A device whose write returns 0 gives `WriteZero` and does not loop.

---

# Part 2: wrappers (Set 2)

Each wrapper holds the layer below as `inner`, offers the same operations, and passes through what it does not change. They are built one at a time; 2a is first. Slips come from the allocator; the `allocator_stub` crate hands them out for tests.

Part 2a: grant wrapper. Every `fn` below, up to the table of later wrappers, belongs to it.

## About (Part 2a: grant wrapper)

- **Purpose:** wrap a Set 1 engine so every read or write needs a valid slip (a lease). The check runs in the handler's own process. It never calls the allocator (AS-045, AS-048).
- **Non-goals:** issuing and releasing slips (allocator). Early revoke (method b, later). Counting, checksums, fault injection (other Set 2 wrappers). The real tag algorithm. Security against a hostile handler (AS-047).
- **Depends on:** a Set 1 engine (Part 1: `read_at`, `write_at`, `ensure_at`, `flush`, `size`, `sector_sizes`, `close_flush`, `close`), a `Clock` (monotonic, ms), the `Slip` type from the allocator crate.
- **Used by:** FUSE worker, WAL, cleaner, anything that touches the device.
- **State:** `inner` (the Set 1 engine), `clock`, `key` (for the tag), `chunk_len` (u128).
- **Concurrency:** same as Set 1 (`&self`). The wrapper owns `inner`, so nothing can reach the device without a slip. It lives in its own crate, `Src/slip`.
- **Assumptions used:** AS-045 (lease), AS-046 (allocator dies, slips lapse), AS-048 (checks live here), AS-049 (method a), AS-050 (check per chunk), AS-051 (margin lives on the allocator side).

Shared terms:
- `now` means `clock.now_ms()`, read once per `check` call.
- Slip fields used: `id`, `file_id`, `extent` (`start`, `len`), `writes` (bool), `deadline_ms` (none = never expires), `tag`.
- Errors added here: `BadTag`, `Expired`, `Revoked` (reserved, never returned in method a), `NotWritable`, `OutOfSlip`, `WrongFile`, `BadChunk`. Every Set 1 error passes through unchanged.

---

## fn new
- Input: `inner` (engine), `clock`, `key`, `chunk_len` (u128)
- Output: wrapper, or Error
- PURPOSE: put the slip checks in front of an engine.
- PRE: `inner` is open.
- POST: the wrapper owns `inner`; callers have no other path to the device.
- ERRORS: `BadChunk`
- Steps:
  1. If `chunk_len == 0`, error `BadChunk`.
     - `# why:` a zero chunk would loop forever.
     - `# QUESTION: G2` default `chunk_len`? 1 MiB matches `max_ensure_len`. Bigger means fewer checks, but a lease can run out in the middle of a bigger chunk.
- Return: wrapper

## fn check
- Input: `slip`, `file_id`, `need_write` (bool), `offset` (u128), `len` (u128)
- Output: ok, or Error
- PURPOSE: decide if this slip allows this one operation, right now. Touches no device.
- PRE: none.
- POST: nothing changes.
- ERRORS: `BadTag`, `Expired`, `Revoked`, `NotWritable`, `OutOfSlip`, `WrongFile`
- ASSUME: AS-049, AS-025
- Steps (the first failure wins, in this order):
  1. Genuine: recompute the tag from the slip fields and `key`. If it differs from `slip.tag`, `BadTag`.
     - `# why:` first, so a damaged slip is never trusted for the later checks.
     - `# QUESTION: G4` the tag algorithm. The stub uses a test-only keyed hash. Security is not a concern now (AS-047), so the tag only catches mix-ups and corruption.
  2. Alive: if `deadline_ms` is some `d` and `now >= d`, `Expired`.
     - `# why:` `now == d` already counts as expired, so a lease never gets one tick extra.
  3. Not revoked: method a has no early revoke, nothing to check.
     - `# why:` the slot stays so method b can fill it without reordering the others.
  4. Kind: if `need_write` and not `slip.writes`, `NotWritable`.
  5. Range: `end = offset + len`; if it would overflow `u128`, `OutOfSlip`. `slip_end = extent.start + extent.len`; if it would overflow, `OutOfSlip`. Then if `offset < extent.start` or `end > slip_end`, `OutOfSlip`.
     - `# why:` checked arithmetic, never wrapping (AS-025).
  6. File: if `slip.file_id != file_id`, `WrongFile`.
     - `# QUESTION: G1` does the caller pass `file_id` on every call? It catches "right range, wrong file" mix-ups. Costs one argument.
- Return: ok
- Error: as listed

## fn read_granted
- Input: `slip`, `file_id`, `offset` (u128), `buf` (bytes, **out**)
- Output: ok, or Error
- PURPOSE: `read_at`, but only inside the slip.
- PRE: wrapper is open.
- POST: `buf` is full, or an error was returned. Nothing was read outside the extent.
- ERRORS: all of `check`, plus `OutOfRange`, `UnexpectedEof`, `Io(code)`
- ASSUME: AS-050
- Steps:
  1. `done = 0`.
  2. Repeat at least once, until `done == len(buf)`:
     1. `n = min(chunk_len, len(buf) - done)`.
     2. `check(slip, file_id, false, offset + done, n)`.
        - `# why:` once per chunk, so a lease that runs out in the middle of a big copy stops the copy (AS-050). At least one pass runs even for `len(buf) == 0`, so a bad slip fails even when there is nothing to read.
     3. `inner.read_at(offset + done, buf[done .. done + n])`. Any error is returned as is.
     4. `done = done + n`.
- Return: ok
- Error: as listed

## fn write_granted
- Input: `slip`, `file_id`, `offset` (u128), `data` (bytes, **in**)
- Output: ok, or (Error, `written`)
- PURPOSE: `write_at`, but only inside a write slip.
- PRE: wrapper is open.
- POST: ok means all of `data` was handed to the OS. On error, at least `written` leading bytes were handed over; treat the rest of the range as unknown.
- ERRORS: all of `check`, plus `ReadOnly`, `OutOfRange`, `Io(code)`
- ASSUME: AS-050, AS-051
- Steps: as `read_granted`, with `need_write = true` and `inner.write_at`. On any error, return it together with `done`.
  - `# why:` the caller (the WAL most of all) must know how far a cut-off write got.
  - `# BUG?:` check and write are not atomic. The lease can end between step 2.2 and step 2.3. The allocator side covers that with a quarantine after the deadline (AS-051), so this wrapper adds no margin of its own.
  - `# QUESTION: G3` should the handler also stop a little before the deadline (by the worst-case time of one chunk), so a slow chunk does not end after the lease? It costs a second knob. Today the allocator's quarantine is the only cover.
- Return: ok
- Error: as listed

## fn ensure_granted
- Input: `slip`, `file_id`, `offset` (u128), `data` (bytes, **in**), `expected` (bytes or none), `dry` (bool, default false)
- Output: `Same`, `Written`, `WouldWrite`, `Mismatch`, or Error
- PURPOSE: Set 1 `ensure_at`, but only inside the slip.
- PRE: as Set 1 `ensure_at`.
- POST: as Set 1 `ensure_at`.
- ERRORS: all of `check`, plus the Set 1 `ensure_at` errors
- Steps:
  1. `check(slip, file_id, not dry, offset, len(data))`, once for the whole range.
     - `# why:` Set 1 limits one call to `max_ensure_len`, so one check is enough. A non-dry call needs a write slip even when the result turns out to be `Same`, because the wrapper cannot know that before reading.
  2. `inner.ensure_at(offset, data, expected, dry)`.
- Return: whatever `inner` returned
- Error: as listed

## fn size, sector_sizes, flush, close_flush, close
- Pass straight through to `inner`, no slip. `close_flush` and `close` consume the wrapper and the engine inside it.
- `# QUESTION: G5` is an unguarded `flush` fine? It writes nothing new and is not tied to a range. `close_flush` and `close` are the allocator's job in the start-up chain (AS-052).

---

## Later Set 2 wrappers (one card each; the order is open)

| Wrapper | One line |
|---|---|
| counting | origin tag per operation, internal and user buckets (design note, Set 2) |
| checksum verify | per-structure algorithm from `config.fs`, mismatch is an I/O error |
| fault injection | short reads and writes, `EIO`, torn writes, for the tests Set 1 cannot run |
| early revoke (method b) | a shared revocation word read inside step 3 of `check` |

## Test goals, Part 2a (each starts with its goal; one line each, for later)
1. Goal: a good slip works. Read and write inside the extent succeed against `RamDevice`.
2. Goal: each check fails with its own error. A damaged tag gives `BadTag`; `now == deadline` gives `Expired`; a read slip writing gives `NotWritable`; one byte before the start and one byte past the end give `OutOfSlip`; a wrong file gives `WrongFile`.
3. Goal: the order holds. A slip that is both expired and out of range reports `Expired`.
4. Goal: no overflow. Offsets and lengths near `u128::MAX` give `OutOfSlip` and never panic.
5. Goal: a lease can end in the middle of a copy. A device that advances the fake clock mid-write makes `write_granted` stop with `written` equal to a whole number of chunks, and the rest of the range is untouched.
6. Goal: a failed check touches nothing. A counting inner device shows 0 calls.
7. Goal: `deadline_ms = none` never expires, however far the fake clock goes.
8. Goal: `ensure_granted` with `dry` works on a read slip; without `dry` it gives `NotWritable` and 0 device calls.
9. Goal: a zero-length operation with a bad slip still fails.
