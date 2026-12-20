# Set 1 design note: the bare I/O Engine (read/write)

**Date:** 2026-12-11
**Status:** DRAFT, waiting for approval. No code yet.

## Decisions made so far

- Terms: "on-disk" means CAFS's own data and counters. "SMART" means the drive's attributes.
- **Set 1** is the bare engine: backends behind a `Device` trait. **Set 2** is wrappers around it (counting, checksum verify, fault injection, grants). Set 2 is subject to change and is built one wrapper at a time. The allocator is not being worked on, so Set 1 has no grant hooks.
- The allocator is a process. Library mode is forgone for now. It splits the drive into zones: different zones run in parallel, the same zone serially. Parallel or serial is a user-overridable mount-time toggle, and the request model follows it (`allocator.md` §2).
- The WAL's grant is persisted in an anchor. Recovery scans only that region.
- Counting: every operation carries an origin tag (user data, metadata, counter flush, probe). Internal and user operations are counted in separate buckets, and `config.fs` decides how they are summed. Counting lives in a Set 2 wrapper.
- Python never touches data. It talks over stdio or a socket only.

## Set 1 trait (plain data, byte offsets)

```
Device
  size()                      -> bytes
  sector_sizes()              -> (logical, physical), if known
  read_at(offset, buf)        -> fills the whole buffer or returns an error
  write_at(offset, buf)       -> writes the whole buffer or returns an error
  flush()                     -> makes written data durable

Errors: OutOfRange, UnexpectedEof, ReadOnly, Io(errno)
```

Offsets are in bytes. Sector and block arithmetic lives in the layer above (closes open item B12).

## Pseudo code for the file-backed backend

```
open(path, writable):
    fd   = open(path, O_RDWR or O_RDONLY, O_CLOEXEC)
    size = block device ? ioctl(BLKGETSIZE64) : fstat().st_size
    sectors = ioctl(BLKSSZGET, BLKPBSZGET)        (none for plain files)

read_at(offset, buf):
    if offset + len(buf) > size: OutOfRange
    done = 0
    while done < len(buf):
        n = pread(fd, buf[done..], offset + done)
        if n < 0: if errno == EINTR: continue, else Io(errno)
        if n == 0: UnexpectedEof
        done += n

write_at(offset, buf):    same shape using pwrite; ReadOnly if opened read-only
flush():                  fdatasync(fd)
close():                  close(fd)
```

Syscalls: `open`, `pread64`, `pwrite64`, `fdatasync`, `fstat`, `ioctl` (three kinds), `close`. No retry policy beyond `EINTR` and short I/O. Retrying on `EIO` is a Set 2 policy.

## First test card

```
Goal:     fix the Device trait and measure each method's software overhead in RAM.
          Real-device ranking waits for the new drive.
Methods:  floor   RamDevice (in-memory byte array)
          low     pread/pwrite              <- first patch
          middle  mmap                      <- later patch
          high    io_uring                  <- later patch
Medium:   RAM image in tmpfs, 2 GiB default, 4 GiB maximum
Metric:   ns per operation at 4 KiB, 64 KiB, 1 MiB, sequential and random
```

**Contract tests**, written once and run against every backend:
- Round trip at aligned and unaligned offsets.
- Zero-length operations.
- Exactly at the end of the device, and one byte past it (`OutOfRange`).
- A write to a read-only device (`ReadOnly`).
- Truncated file (`UnexpectedEof`).

**Not testable in RAM:** flush durability, torn writes, `O_DIRECT` alignment, `EINTR`, and real read retries. These need the fault device or the new drive.

**Benchmark output:** a small Rust bench binary prints CSV to stdout, and a Python script tabulates it. That keeps Python off the data path and keeps the per-operation timing free of Python overhead.

## Proposed layout (one crate, one file per module)

```
IO-Engine/
  Cargo.toml
  src/lib.rs        module list
  src/device.rs     the trait and error type
  src/ram.rs        RamDevice
  src/file.rs       FileDevice (pread/pwrite)
  tests/device_contract.rs
  src/bin/bench.rs  prints CSV
```

## Rust you will meet in this patch (explained before the code)

Traits, `Result` and `?`, borrowing (`&[u8]` versus `&mut [u8]`), generics over `D: Device`, `rustix` syscall wrappers, `#[cfg(test)]`.

## Needs approval before code

1. Byte offsets in the trait.
2. Staged build: trait, `RamDevice`, `FileDevice` and tests first. `mmap` and `io_uring` come as separate later patches.
3. New crate directory name `IO-Engine`, with the old one renamed `IO-Engine (OLD)`.
4. `flush` uses `fdatasync` (not `fsync`).

## Open for later (Set 2)

- The `config.fs` key and default for summing internal versus user counters. The key is not chosen yet, and I have not re-read the counters section of `config.fs`.
- Naming: "slip" or "grant", since "permission" already means file permissions.
- Whether WAL replay can overwrite blocks that were freed and reused (see the findings note).
