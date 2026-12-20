<!--
SPDX-License-Identifier: BSD-3-Clause
SPDX-FileCopyrightText: 2026 Sen
-->

# IO Engine, Set 1: one-operation-at-a-time engine (Claude's draft v1, for Sen to modify)

Tags: `# ASSUME AS-xxx`, `# QUESTION:`, `# BUG?:`. Types: `u128` for offsets, sizes and lengths (AS-031).
Name `ensure_at` is a placeholder (see QUESTION Q1).

## About

- **Purpose:** read, write, flush and compare-I/O on one device or image file, by byte offset.
- **Non-goals:** allocator, grants, counters, checksums, fault injection (all Set 2). No locks. No atomic compare-then-write (later). No O_DIRECT and no alignment handling (later, AS-023).
- **Depends on:** OS file API only. Black box to callers (AS-001).
- **Used by:** Set 2 wrappers, anchors, allocator, tests.
- **State:** `handle`, `size` (u128, read once at open), `read_only` (bool), `scratch` (bytes, reused by `ensure_at`).
- **Concurrency:** one operation at a time. Every operation takes the engine as `inout`; in Rust that is `&mut self`, so the compiler refuses two operations at once. The caller serialises if it shares the engine (AS-013, AS-030).
- **Platform differences:**
  - Linux: `open`, `pread`, `pwrite`, `fdatasync`, `fstat` or `ioctl BLKGETSIZE64`.
  - Windows: `CreateFileW`, `ReadFile` and `WriteFile` with an offset, `FlushFileBuffers`, `GetFileSizeEx` or `IOCTL_DISK_GET_LENGTH_INFO` (unverified).
- **Assumptions used:** AS-001, AS-024 (short transfers), AS-025 (no overflow), AS-031 (u128 to u64).

Shared terms:
- `OS_READ(handle, buf, offset)` and `OS_WRITE(handle, data, offset)` mean one OS call. Each returns the number of bytes moved, or an OS error code.
- Errors: `NotFound`, `Permission`, `Busy`, `SizeUnknown`, `OutOfRange`, `ReadOnly`, `TooLong`, `BadLength`, `UnexpectedEof`, `Io(code)`.

---

## fn open
- Input: `path` (text), `read_only` (bool, default false), `max_ensure_len` (u128, default 1 MiB)
- Output: `engine`, or Error
- PURPOSE: start the engine on a device or image file. This is the library's `Minput`; its paired output is the engine or the Error.
- PRE: `path` names an existing device or file.
- POST: `handle` is open (read-write unless `read_only`); `size` is known; `scratch` is allocated with `max_ensure_len` bytes.
- ERRORS: `NotFound`, `Permission`, `Busy`, `SizeUnknown`
- ASSUME: AS-001
- Steps:
  1. OS open the path, read-only or read-write.
     - `# why:` the mode is fixed for the life of the engine; no reopen (see `tried.md`).
  2. If the OS says no file, return `NotFound`; if denied, `Permission`; if already claimed by another writer, `Busy`.
  3. Ask the OS for the size in bytes (file: `fstat`; block device: `ioctl`). If it cannot be found, close and return `SizeUnknown`.
  4. Widen the size to u128 and store it.
  5. Allocate `scratch`.
     - `# why:` allocating inside `ensure_at` would put memory allocation on the write path. A pagefile on this filesystem would need that path to never allocate.
     - `# QUESTION: Q2` is a fixed scratch size at open acceptable? 1 MiB is my guess.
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
- ERRORS: `ReadOnly`, `OutOfRange`, `Io(code)`
- ASSUME: AS-024, AS-025
- Steps:
  1. If `read_only`, error `ReadOnly`.
  2. Same range checks as `read_at` steps 1 and 2.
     - `# why:` never grow the file and never write past the end of a device.
  3. Loop exactly as `read_at` step 4, with `OS_WRITE`. A return of 0 bytes is `Io(code)` here, not `UnexpectedEof`.
     - `# BUG?:` a write that returns 0 forever must not spin; confirm 0 is an error for writes.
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
- ERRORS: `ReadOnly`, `OutOfRange`, `TooLong`, `BadLength`, `UnexpectedEof`, `Io(code)`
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

---

## Test goals (one line each, for later)
1. `read_at` and `write_at` agree with an in-memory model (`RamDevice`) for random offsets and lengths, including 0 length, the last byte and one byte past the end.
2. A device that returns short reads and writes (AS-024) still gives correct results.
3. `ensure_at` on equal data causes 0 device writes (counting device); on different data exactly 1 write of the full range.
4. `expected` mismatch writes nothing; `dry` never writes in any case.
5. Offsets near `u64::MAX` and above return `OutOfRange` and never panic.
