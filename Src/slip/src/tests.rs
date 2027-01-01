// SPDX-License-Identifier: BSD-3-Clause
// SPDX-FileCopyrightText: 2026-2027 Imran Bin Gifary

//! [PROPOSAL] Tests. Each starts with its goal (from the pseudo code).

use std::cell::RefCell;
use std::io;

use io_engine::{Device, Engine, Ensure, Error};

use crate::{Extent, FakeClock, GrantError, Granted, Slip};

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
        if let Some((c, ms)) = &r.tick {
            c.advance(*ms);
        }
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

fn granted(r: &mut Ram, clock: FakeClock, chunk: usize) -> Granted<Dev<'_>, FakeClock> {
    Granted::new(engine(r), clock, KEY, chunk).unwrap()
}

/// Goal: each check has its own error, in order, and a failed check touches nothing.
#[test]
fn each_check_fails_alone_and_touches_nothing() {
    let mut r = ram();
    let clock = FakeClock::new(100);
    let g = granted(&mut r, clock, 8);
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
    let g = granted(&mut r, FakeClock::new(u64::MAX), 8);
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
