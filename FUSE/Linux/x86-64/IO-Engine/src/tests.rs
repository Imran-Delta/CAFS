// SPDX-License-Identifier: BSD-3-Clause
// SPDX-FileCopyrightText: 2026-2027 Imran Bin Gifary

//! [PROPOSAL] Tests. Each starts with its goal (from the pseudo code).

use std::cell::RefCell;
use std::io;

use crate::{Device, Engine, Ensure, Error};

/// A device in RAM that counts calls and can misbehave.
#[derive(Default)]
struct Ram {
    bytes: Vec<u8>,
    max_move: usize, // short transfers when smaller than asked
    reads: u32,
    writes: u32,
    flushes: u32,
    fail_flush: bool,
    stuck: bool,             // writes return 0
    fail_after: Option<u32>, // EIO once this many writes succeeded
}

/// `Device` takes `&self`, so the fake keeps its state in a `RefCell`.
struct Dev<'a>(RefCell<&'a mut Ram>);

impl Device for Dev<'_> {
    fn read(&self, buf: &mut [u8], o: u64) -> io::Result<usize> {
        let mut r = self.0.borrow_mut();
        r.reads += 1;
        let n = buf.len().min(r.max_move);
        buf[..n].copy_from_slice(&r.bytes[o as usize..o as usize + n]);
        Ok(n)
    }
    fn write(&self, data: &[u8], o: u64) -> io::Result<usize> {
        let mut r = self.0.borrow_mut();
        if r.stuck {
            return Ok(0);
        }
        if r.fail_after == Some(r.writes) {
            return Err(io::Error::from_raw_os_error(libc::EIO));
        }
        r.writes += 1;
        let n = data.len().min(r.max_move);
        r.bytes[o as usize..o as usize + n].copy_from_slice(&data[..n]);
        Ok(n)
    }
    fn flush(&self) -> io::Result<()> {
        let mut r = self.0.borrow_mut();
        r.flushes += 1;
        if r.fail_flush {
            return Err(io::Error::from_raw_os_error(libc::EIO));
        }
        Ok(())
    }
    fn close(self) -> io::Result<()> {
        Ok(())
    }
}

fn ram() -> Ram {
    Ram {
        bytes: vec![0; 64],
        max_move: usize::MAX,
        ..Ram::default()
    }
}
fn engine(r: &mut Ram) -> Engine<Dev<'_>> {
    let size = r.bytes.len() as u128;
    Engine::from_parts(Dev(RefCell::new(r)), size, (4096, 4096), false, 64)
}
/// Goal: reads and writes match a model, even with short transfers.
#[test]
fn matches_a_model_with_short_transfers() {
    let mut r = ram();
    r.max_move = 3;
    let e = engine(&mut r);
    let mut model = [0u8; 64];
    for (o, len) in [(0, 10), (5, 0), (63, 1), (17, 33), (64, 0)] {
        let data: Vec<u8> = (0..len).map(|i| (o + i + 1) as u8).collect();
        e.write_at(o as u128, &data).unwrap();
        model[o..o + len].copy_from_slice(&data);
        let mut all = [0; 64];
        e.read_at(0, &mut all).unwrap();
        assert_eq!(all, model);
    }
}

/// Goal: out-of-range offsets are refused and never panic.
#[test]
fn refuses_out_of_range() {
    let mut r = ram();
    let e = engine(&mut r);
    for o in [64, 65, u128::from(u64::MAX), u128::MAX] {
        assert_eq!(e.write_at(o, &[1]), Err(Error::OutOfRange));
        assert_eq!(e.read_at(o, &mut [0]), Err(Error::OutOfRange));
    }
}

/// Goal: `ensure_at` writes only when needed, and never on `dry` or mismatch.
#[test]
fn ensure_writes_only_when_needed() {
    let mut r = ram();
    let e = engine(&mut r);
    assert_eq!(e.ensure_at(0, &[0; 4], None, false), Ok(Ensure::Same));
    assert_eq!(e.ensure_at(0, &[9; 4], None, true), Ok(Ensure::WouldWrite));
    assert_eq!(
        e.ensure_at(0, &[9; 4], Some(&[5; 4]), false),
        Ok(Ensure::Mismatch)
    );
    assert_eq!(
        e.ensure_at(0, &[9; 4], Some(&[0; 4]), true),
        Ok(Ensure::WouldWrite)
    );
    assert_eq!(e.ensure_at(0, &[9; 65], None, false), Err(Error::TooLong));
    assert_eq!(
        e.ensure_at(0, &[9; 4], Some(&[0]), false),
        Err(Error::BadLength)
    );
    assert_eq!(
        e.ensure_at(62, &[9; 4], None, false),
        Err(Error::OutOfRange)
    );
    assert_eq!(
        e.ensure_at(0, &[9; 4], Some(&[0; 4]), false),
        Ok(Ensure::Written)
    );
    assert_eq!((r.writes, &r.bytes[..5]), (1, &[9, 9, 9, 9, 0][..]));
}

/// Goal: `close_flush` flushes even if that fails; `close` never flushes.
#[test]
fn closes() {
    let mut r = ram();
    r.fail_flush = true;
    assert_eq!(engine(&mut r).close_flush(), Err(Error::Io(libc::EIO)));
    assert_eq!(engine(&mut r).close(), Ok(()));
    assert_eq!(r.flushes, 1);
}

/// Goal: a write that returns 0 is an error, not an endless loop.
#[test]
fn stuck_write_is_an_error() {
    let mut r = ram();
    r.stuck = true;
    assert_eq!(engine(&mut r).write_at(0, &[1]), Err(Error::WriteZero));
}

/// Goal: `open` refuses a directory and a missing path; a file reports 4096.
#[test]
fn open_checks_the_file_type() {
    let dir = std::env::temp_dir();
    assert_eq!(
        Engine::open(&dir, true, false, 0).err(),
        Some(Error::SizeUnknown)
    );
    let path = dir.join(format!("ioe_open_{}", std::process::id()));
    assert_eq!(
        Engine::open(&path, true, false, 0).err(),
        Some(Error::NotFound)
    );
    std::fs::write(&path, [0; 10]).unwrap();
    let e = Engine::open(&path, false, true, 0).unwrap();
    assert_eq!((e.size(), e.sector_sizes()), (10, (4096, 4096)));
    e.close_flush().unwrap();
    std::fs::remove_file(path).unwrap();
}

/// Goal: threads writing different ranges through one engine do not mix.
#[test]
fn parallel_writers_on_separate_ranges() {
    let path = std::env::temp_dir().join(format!("ioe_par_{}", std::process::id()));
    std::fs::write(&path, vec![0; 4 * 4096]).unwrap();
    let e = Engine::open(&path, false, false, 4096).unwrap();
    std::thread::scope(|s| {
        for i in 0..4u8 {
            let e = &e;
            s.spawn(move || {
                let at = u128::from(i) * 4096;
                for _ in 0..50 {
                    e.write_at(at, &[i + 1; 4096]).unwrap();
                    assert_eq!(
                        e.ensure_at(at, &[i + 1; 4096], None, true),
                        Ok(Ensure::Same)
                    );
                }
            });
        }
    });
    e.close_flush().unwrap();
    let got = std::fs::read(&path).unwrap();
    for (i, part) in got.chunks(4096).enumerate() {
        assert_eq!(part, [i as u8 + 1; 4096]);
    }
    std::fs::remove_file(path).unwrap();
}

/// Goal: a second exclusive open of an image file is refused until the first
/// closes; opens without the claim still work.
#[test]
fn exclusive_locks_an_image_file() {
    let path = std::env::temp_dir().join(format!("ioe_lock_{}", std::process::id()));
    std::fs::write(&path, [0; 10]).unwrap();
    let first = Engine::open(&path, false, true, 0).unwrap();
    assert_eq!(Engine::open(&path, false, true, 0).err(), Some(Error::Busy));
    Engine::open(&path, false, false, 0)
        .unwrap()
        .close()
        .unwrap();
    first.close().unwrap();
    Engine::open(&path, false, true, 0)
        .unwrap()
        .close()
        .unwrap();
    std::fs::remove_file(path).unwrap();
}
