// SPDX-License-Identifier: BSD-3-Clause
// SPDX-FileCopyrightText: 2026 Imran Bin Gifary

//! The one entry point for CAFS binaries. Built from `Src/`.
//! Today it only holds [PROPOSAL] manual test commands:
//!   cafs mk    <path> --yes    mkfs: new empty volume (DESTROYS <path>)
//!   cafs ck    <path>          fsck: check the volume, read-only
//!   cafs put   <path> <MiB>    store one test file through stub + engine
//!   cafs mount <path> <dir>    mount in the background
//!   cafs mount -f <path> <dir> mount in the foreground
//!   cafs query <dir> <stat|free|files|handles|layout|all>
//!   cafs query <dir> raw <offset> <len>
//!                              what a mount holds in RAM, or device bytes
//! The path is always given by hand; no device name is built in.

use std::path::Path;
use std::time::Instant;

use allocator_stub::{DiskAlloc, STORE_START};
use cafs_slip::{Granted, Mono};
use io_engine::{Engine, Ensure, FileDevice};

/// [PROPOSAL] Test-only slip key.
const KEY: u64 = 0x5eed;
const CHUNK: usize = 1 << 20;

type Disk = Engine<FileDevice>;

/// The volume structures, or why `path` is not one of ours.
fn volume(disk: &Disk) -> Result<cafs_format::Volume, String> {
    cafs_format::open(|at, buf| disk.read_at(at.into(), buf).is_ok())
}

/// Order: wipe the front, file table, tables, flush, pointers, flush. A crash
/// part-way leaves no valid volume rather than half of one.
fn mk(disk: &mut Disk) -> Result<(), String> {
    let fail = |e: &dyn std::fmt::Debug| format!("{e:?}");
    let size = disk.size();
    if cafs_format::data_end(size) <= allocator_stub::DATA_START {
        return Err("too small for a CAFS volume".into());
    }
    let mut uuid = [0; 16];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut uuid))
        .map_err(|e| fail(&e))?;
    // A random (version 4) UUID.
    uuid[6] = uuid[6] & 0x0f | 0x40;
    uuid[8] = uuid[8] & 0x3f | 0x80;
    // Also removes an older filesystem's signature, so the OS forgets it.
    disk.write_at(0, &vec![0; STORE_START as usize])
        .and_then(|()| disk.flush())
        .map_err(|e| fail(&e))?;
    DiskAlloc::<Disk, Mono>::mk(disk).map_err(|e| fail(&e))?;
    let store_root = STORE_START as u64 / cafs_format::BLOCK;
    let writes = cafs_format::new_volume(size, uuid, store_root);
    for part in [writes.tables, writes.pointers] {
        for (at, bytes) in part {
            disk.write_at(at.into(), &bytes).map_err(|e| fail(&e))?;
        }
        disk.flush().map_err(|e| fail(&e))?;
    }
    Ok(())
}

/// Unlike `print!`, does not panic when piped into `head`.
#[cfg(target_os = "linux")]
fn print_raw(text: &str) {
    let _ = std::io::Write::write_all(&mut std::io::stdout(), text.as_bytes());
}

fn main() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let fail = |e: &dyn std::fmt::Debug| format!("{e:?}");
    // ck only reads; everything else holds the exclusive claim.
    let open = |path: &str, read_only| {
        Disk::open(Path::new(path), read_only, !read_only, CHUNK).map_err(|e| fail(&e))
    };
    match args[..] {
        ["mk", path, "--yes"] => {
            let mut disk = open(path, false)?;
            mk(&mut disk)?;
            disk.close_flush().map_err(|e| fail(&e))?;
            println!("mk done");
        }
        ["ck", path] => {
            let mut disk = open(path, true)?;
            let volume = volume(&disk)?;
            let end = cafs_format::data_end(disk.size());
            let report = DiskAlloc::<Disk, Mono>::ck(&mut disk, end).map_err(|e| fail(&e))?;
            print!("{}", volume.describe());
            println!("{report:?}");
        }
        ["put", path, mib] => {
            let len = mib.parse::<usize>().map_err(|e| fail(&e))? << 20;
            let clock = Mono(Instant::now());
            let disk = open(path, false)?;
            volume(&disk)?;
            let size = cafs_format::data_end(disk.size());
            let mut alloc =
                DiskAlloc::load(disk, size, None, clock.clone(), KEY).map_err(|e| fail(&e))?;
            let id = (1..).find(|&i| alloc.find(i).is_none()).unwrap();
            // The worker's own engine, without the claim.
            let worker = Disk::open(Path::new(path), false, false, CHUNK).map_err(|e| fail(&e))?;
            let io = Granted::new(worker, clock, KEY, CHUNK).map_err(|e| fail(&e))?;
            let data: Vec<u8> = (0..len).map(|i| (i as u64 + id) as u8).collect();
            let slip = alloc.allocate(id, len as u128).map_err(|e| fail(&e))?;
            let start = slip.extent.start;
            io.write_granted(&slip, id, start, &data)
                .map_err(|e| fail(&e))?;
            io.flush().map_err(|e| fail(&e))?;
            // Verify. This can be answered from the OS cache, not the platter.
            for (i, part) in data.chunks(CHUNK).enumerate() {
                let at = start + (i * CHUNK) as u128;
                let seen = io.ensure_granted(&slip, id, at, part, None, true);
                if seen != Ok(Ensure::Same) {
                    return Err(format!("verify failed at {at}: {seen:?}"));
                }
            }
            let name = format!("test-{id}");
            alloc
                .commit(&slip, len as u128, name.as_bytes())
                .map_err(|e| fail(&e))?;
            println!("{name}: {len} bytes at offset {start}");
            io.close_flush().map_err(|e| fail(&e))?;
            alloc.into_disk().close_flush().map_err(|e| fail(&e))?;
        }
        #[cfg(target_os = "linux")]
        ["mount", "-f", path, dir] => cafs_mount::mount(Path::new(path), Path::new(dir))?,
        #[cfg(target_os = "linux")]
        ["mount", path, dir] => cafs_mount::daemonize(Path::new(path), Path::new(dir))?,
        #[cfg(target_os = "linux")]
        ["query", dir, ref request @ ..] if !request.is_empty() => {
            print_raw(&cafs_mount::query(Path::new(dir), &request.join(" "))?)
        }
        _ => {
            return Err(
                "usage: cafs mk <path> --yes | ck <path> | put <path> <MiB> | \
                 mount [-f] <path> <dir> | query <dir> <topic> [args]"
                    .into(),
            )
        }
    }
    Ok(())
}
