// SPDX-License-Identifier: BSD-3-Clause
// SPDX-FileCopyrightText: 2026 Sen

//! [PROPOSAL] Manual test tool.
//!   stubctl mk  <path> --yes    write an empty table (DESTROYS the start of <path>)
//!   stubctl ck  <path>          check the table, read-only
//!   stubctl put <path> <MiB>    store one test file through stub + engine
//! The path is always given by hand; no device name is built in.

use std::path::Path;
use std::time::Instant;

use allocator_stub::{Clock, DiskAlloc};
use io_engine::{Engine, Ensure, FileDevice, Granted};

/// Milliseconds since the tool started (monotonic).
#[derive(Clone)]
struct Mono(Instant);
impl Clock for Mono {
    fn now_ms(&self) -> u64 {
        self.0.elapsed().as_millis() as u64
    }
}

const KEY: u64 = 0x5eed;
const CHUNK: usize = 1 << 20;
type Disk = Engine<FileDevice>;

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
            DiskAlloc::<Disk, Mono>::mk(&mut disk).map_err(|e| fail(&e))?;
            disk.close_flush().map_err(|e| fail(&e))?;
            println!("mk done");
        }
        ["ck", path] => {
            let mut disk = open(path, true)?;
            let size = disk.size();
            let report = DiskAlloc::<Disk, Mono>::ck(&mut disk, size).map_err(|e| fail(&e))?;
            println!("{report:?}");
        }
        ["put", path, mib] => {
            let len = mib.parse::<usize>().map_err(|e| fail(&e))? << 20;
            let clock = Mono(Instant::now());
            let disk = open(path, false)?;
            let size = disk.size();
            let mut alloc =
                DiskAlloc::load(disk, size, None, clock.clone(), KEY).map_err(|e| fail(&e))?;
            let id = (1..).find(|&i| alloc.find(i).is_none()).unwrap();
            // The worker's own engine, without the claim.
            let worker = Disk::open(Path::new(path), false, false, CHUNK).map_err(|e| fail(&e))?;
            let mut io = Granted::new(worker, clock, KEY, CHUNK).map_err(|e| fail(&e))?;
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
            alloc.commit(&slip, len as u128).map_err(|e| fail(&e))?;
            println!("file {id}: {len} bytes at offset {start}");
            io.close_flush().map_err(|e| fail(&e))?;
            alloc.into_disk().close_flush().map_err(|e| fail(&e))?;
        }
        _ => return Err("usage: stubctl mk <path> --yes | ck <path> | put <path> <MiB>".into()),
    }
    Ok(())
}
