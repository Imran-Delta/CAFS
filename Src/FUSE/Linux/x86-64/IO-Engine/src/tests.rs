// SPDX-License-Identifier: BSD-3-Clause
// SPDX-FileCopyrightText: 2026 Sen

//! [PROPOSAL] Tests. Each starts with its goal (from the pseudo code).

use std::io;

use allocator_stub::{Extent, FakeClock, Slip};

use crate::{Device, Engine, Ensure, Error, GrantError, Granted};

/// A device in RAM that counts calls and can misbehave.
#[derive(Default)]
struct Ram {
    bytes: Vec<u8>,
    max_move: usize, // short transfers when smaller than asked
    reads: u32,
    writes: u32,
    flushes: u32,
    fail_flush: bool,
    stuck: bool,                    // writes return 0
    fail_after: Option<u32>,        // EIO once this many writes succeeded
    tick: Option<(FakeClock, u64)>, // every write advances the clock
}

impl Device for &mut Ram {
    fn read(&mut self, buf: &mut [u8], o: u64) -> io::Result<usize> {
        self.reads += 1;
        let n = buf.len().min(self.max_move);
        buf[..n].copy_from_slice(&self.bytes[o as usize..o as usize + n]);
        Ok(n)
    }
    fn write(&mut self, data: &[u8], o: u64) -> io::Result<usize> {
        if self.stuck {
            return Ok(0);
        }
        if self.fail_after == Some(self.writes) {
            return Err(io::Error::from_raw_os_error(libc::EIO));
        }
        self.writes += 1;
        let n = data.len().min(self.max_move);
        self.bytes[o as usize..o as usize + n].copy_from_slice(&data[..n]);
        if let Some((c, ms)) = &self.tick {
            c.advance(*ms);
        }
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.flushes += 1;
        if self.fail_flush {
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
fn engine(r: &mut Ram) -> Engine<&mut Ram> {
    let size = r.bytes.len() as u128;
    Engine::from_parts(r, size, (4096, 4096), false, 64)
}
const KEY: u64 = 1;
fn slip(start: u128, len: u128, writes: bool, deadline_ms: Option<u64>) -> Slip {
    let mut s = Slip {
        id: 1,
        file_id: 7,
        extent: Extent { start, len },
        writes,
        deadline_ms,
        tag: 0,
    };
    s.sign(KEY);
    s
}

/// Goal: reads and writes match a model, even with short transfers.
#[test]
fn matches_a_model_with_short_transfers() {
    let mut r = ram();
    r.max_move = 3;
    let mut e = engine(&mut r);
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
    let mut e = engine(&mut r);
    for o in [64, 65, u128::from(u64::MAX), u128::MAX] {
        assert_eq!(e.write_at(o, &[1]), Err(Error::OutOfRange));
        assert_eq!(e.read_at(o, &mut [0]), Err(Error::OutOfRange));
    }
}

/// Goal: `ensure_at` writes only when needed, and never on `dry` or mismatch.
#[test]
fn ensure_writes_only_when_needed() {
    let mut r = ram();
    let mut e = engine(&mut r);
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
    drop(e);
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

fn granted(r: &mut Ram, clock: FakeClock, chunk: usize) -> Granted<&mut Ram, FakeClock> {
    Granted::new(engine(r), clock, KEY, chunk).unwrap()
}

/// Goal: each check has its own error, in order, and a failed check touches nothing.
#[test]
fn each_check_fails_alone_and_touches_nothing() {
    let mut r = ram();
    let clock = FakeClock::new(100);
    let mut g = granted(&mut r, clock, 8);
    let w = slip(8, 16, true, None);
    let mut damaged = w.clone();
    damaged.extent.len = 64;
    let ro = slip(8, 16, false, None);
    let old = slip(8, 16, true, Some(100)); // now == deadline
    let cases = [
        (&damaged, 7, 8, GrantError::BadTag),
        (&old, 7, 0, GrantError::Expired), // also out of range: Expired wins
        (&ro, 7, 8, GrantError::NotWritable),
        (&w, 7, 7, GrantError::OutOfSlip),
        (&w, 7, 24, GrantError::OutOfSlip),
        (&w, 7, u128::MAX, GrantError::OutOfSlip),
        (&w, 8, 8, GrantError::WrongFile),
    ];
    for (s, id, o, want) in cases {
        assert_eq!(g.write_granted(s, id, o, &[1]), Err((want, 0)));
    }
    assert_eq!(
        g.write_granted(&damaged, 7, 8, &[]),
        Err((GrantError::BadTag, 0))
    );
    assert_eq!(
        g.ensure_granted(&ro, 7, 8, &[0], None, false),
        Err(GrantError::NotWritable)
    );
    drop(g);
    assert_eq!((r.reads, r.writes), (0, 0));
    let mut g = granted(&mut r, FakeClock::new(u64::MAX), 8);
    g.write_granted(&w, 7, 8, &[3; 16]).unwrap(); // no deadline never expires
    assert_eq!(
        g.ensure_granted(&ro, 7, 8, &[3], None, true),
        Ok(Ensure::Same)
    );
    let mut back = [0; 16];
    g.read_granted(&ro, 7, 8, &mut back).unwrap();
    assert_eq!(back, [3; 16]);
}

/// Goal: a lease can end mid-copy, and `written` says how far it got.
#[test]
fn lease_ends_mid_copy() {
    let mut r = ram();
    let clock = FakeClock::new(0);
    r.tick = Some((clock.clone(), 10));
    let s = slip(0, 32, true, Some(20));
    let got = granted(&mut r, clock, 8).write_granted(&s, 7, 0, &[1; 32]);
    assert_eq!(got, Err((GrantError::Expired, 16)));
    assert_eq!(
        (&r.bytes[..16], &r.bytes[16..32]),
        (&[1; 16][..], &[0; 16][..])
    );
}

/// Goal: show that after an engine error `written` is only a lower bound.
#[test]
fn engine_error_mid_chunk_leaves_extra_bytes() {
    let mut r = ram();
    r.max_move = 4;
    r.fail_after = Some(3); // 8 bytes chunk 1, then 4 bytes of chunk 2
    let s = slip(0, 16, true, None);
    let got = granted(&mut r, FakeClock::new(0), 8).write_granted(&s, 7, 0, &[1; 16]);
    assert_eq!(got, Err((GrantError::Engine(Error::Io(libc::EIO)), 8)));
    assert_eq!(&r.bytes[8..13], &[1, 1, 1, 1, 0]);
}
