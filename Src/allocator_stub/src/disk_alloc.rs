// SPDX-License-Identifier: BSD-3-Clause
// SPDX-FileCopyrightText: 2026 Imran Bin Gifary

//! [STAND-IN] Allocator with a file table that survives restarts.
//!
//! Tags used in comments:
//!   [FINAL]    decided; a replacement allocator must keep it.
//!   [STAND-IN] works, but is meant to be swapped out.
//!   [PROPOSAL] test code, or a choice Claude made that Sen has not agreed.
//!
//! [FINAL] A file exists only if it is in the table.
//! Order: `allocate` -> write -> verify (caller) -> `commit`.
//! A crash before `commit` finishes leaves no file, and its space is free
//! again at the next `load`.
//! [FINAL] The I/O Engine knows nothing about this table; it sees slips only.
//!
//! [PROPOSAL] Disk layout: table copy 0 | table copy 1 | file data.
//! Each commit or remove writes the OTHER copy with a higher generation, so a
//! write torn by power loss damages only the new copy and the old one still
//! loads.
//!
//! [STAND-IN] Limits: the whole table is rewritten on every change; a file is
//! one continuous range; a stored file is never modified in place, only
//! replaced. A removed file keeps its space while a read slip is out.

use std::io;

use crate::clock::Clock;
use crate::slip::{Extent, Slip};
use crate::stub::{Stub, StubError};

/// [STAND-IN] Table unit in bytes. "LBA" here counts 4096-byte blocks, NOT the
/// drive's 512-byte logical sectors.
pub const BLOCK: u128 = 4096;
/// [PROPOSAL] Bytes reserved for one table copy (about 74 000 files).
pub const SLOT: u128 = 4 << 20;
/// Where the two table copies start; before it are the volume structures.
pub const STORE_START: u128 = 1 << 20;
/// Where file data starts.
pub const DATA_START: u128 = STORE_START + 2 * SLOT;

const MAGIC: &[u8; 8] = b"CAFSTAB2";
const HEADER: usize = 32; // magic, generation, count, checksum
/// Longest file name, in bytes.
pub const NAME_MAX: usize = 255;
const ENTRY: usize = 56 + 1 + NAME_MAX; // file_id, first_lba, last_lba, len, name
const MAX_ENTRIES: usize = (SLOT as usize - HEADER) / ENTRY;

/// [STAND-IN] What the table needs from a disk. The I/O Engine takes this
/// place once its Rust crate exists.
pub trait TableDisk {
    fn read_at(&mut self, offset: u128, buf: &mut [u8]) -> io::Result<()>;
    fn write_at(&mut self, offset: u128, data: &[u8]) -> io::Result<()>;
    /// Returns only when earlier writes are on the device.
    fn flush(&mut self) -> io::Result<()>;
}

/// [STAND-IN] An image file or a block device, so restarts can be tried for real.
#[cfg(unix)]
impl TableDisk for std::fs::File {
    fn read_at(&mut self, offset: u128, buf: &mut [u8]) -> io::Result<()> {
        let at = u64::try_from(offset).map_err(|_| io::ErrorKind::InvalidInput)?;
        std::os::unix::fs::FileExt::read_exact_at(self, buf, at)
    }
    fn write_at(&mut self, offset: u128, data: &[u8]) -> io::Result<()> {
        let at = u64::try_from(offset).map_err(|_| io::ErrorKind::InvalidInput)?;
        std::os::unix::fs::FileExt::write_all_at(self, data, at)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.sync_data()
    }
}

/// One table row: a file occupies blocks `first_lba..=last_lba`.
/// [PROPOSAL] `len` is the real size in bytes, since the last block may be
/// only partly used.
/// QUESTION: `file_id` is u64 to match `Slip`; CAFS UUIDs are 128-bit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub file_id: u64,
    pub first_lba: u128,
    pub last_lba: u128,
    pub len: u128,
    /// 1 to `NAME_MAX` bytes. One flat folder for now.
    pub name: Vec<u8>,
}

impl Entry {
    fn extent(&self) -> Extent {
        Extent {
            start: self.first_lba * BLOCK,
            len: (self.last_lba - self.first_lba + 1) * BLOCK,
        }
    }
}

#[derive(Debug)]
pub enum AllocError {
    Io(io::Error),
    Stub(StubError),
    /// Neither table copy is valid. `load` never formats by itself.
    NoTable,
    /// A valid copy whose rows overlap or leave the data area.
    BadTable,
    /// The device cannot hold the two table copies and one block.
    TooSmall,
    Exists,
    NotFound,
    /// The file already has a writer.
    Busy,
    BadName,
    NotWritable,
    Expired,
    /// `len` is larger than the slip.
    BadLength,
    TableFull,
    /// A table write failed, so what is on disk is unknown. Load again.
    Broken,
}

impl From<io::Error> for AllocError {
    fn from(e: io::Error) -> Self {
        AllocError::Io(e)
    }
}
impl From<StubError> for AllocError {
    fn from(e: StubError) -> Self {
        AllocError::Stub(e)
    }
}

/// What `ck` found. `copies` is (generation, files) per table copy; `None` =
/// that copy is not valid, which is normal for copy 0 right after `mk`.
#[derive(Debug, PartialEq, Eq)]
pub struct CkReport {
    pub copies: [Option<(u64, usize)>; 2],
    pub files: usize,
}

/// The gaps between the files. Fails if rows overlap or leave the data area.
fn free_runs(table: &[Entry], end: u128) -> Result<Vec<Extent>, AllocError> {
    let mut rows: Vec<&Entry> = table.iter().collect();
    rows.sort_by_key(|e| e.first_lba);
    let mut free = Vec::new();
    let mut at = DATA_START;
    for e in rows {
        // Range check before `extent()`, so it cannot overflow.
        if e.first_lba > e.last_lba || e.last_lba >= end / BLOCK {
            return Err(AllocError::BadTable);
        }
        let x = e.extent();
        if x.start < at || e.len > x.len || e.name.is_empty() {
            return Err(AllocError::BadTable);
        }
        if x.start > at {
            free.push(Extent {
                start: at,
                len: x.start - at,
            });
        }
        at = x.start + x.len;
    }
    if end > at {
        free.push(Extent {
            start: at,
            len: end - at,
        });
    }
    Ok(free)
}

/// [STAND-IN] The free space is derived from the table at `load`; it is never
/// stored, so the two cannot disagree.
pub struct DiskAlloc<D: TableDisk, C: Clock> {
    disk: D,
    stub: Stub<C>,
    table: Vec<Entry>,
    generation: u64,
    broken: bool,
    /// Space of removed files that a reader still holds. Not in the table, so
    /// a restart frees it too.
    orphans: Vec<(u64, Extent)>,
}

impl<D: TableDisk, C: Clock> DiskAlloc<D, C> {
    /// Write an empty table. DESTROYS any table already there.
    pub fn format(disk: &mut D) -> Result<(), AllocError> {
        // Wipe all of copy 0 first. An old table with a higher generation would
        // win, and an old filesystem signature (ext4 sits at 1 KiB) would make
        // the OS still see, and maybe mount, the old filesystem.
        disk.write_at(STORE_START, &vec![0; SLOT as usize])?;
        disk.write_at(STORE_START + SLOT, &encode(1, &[]))?;
        disk.flush()?;
        Ok(())
    }

    /// `mkfs`: the same as `format`.
    pub fn mk(disk: &mut D) -> Result<(), AllocError> {
        Self::format(disk)
    }

    /// `fsck`: check the newest table. Only reads; never repairs.
    pub fn ck(disk: &mut D, device_size: u128) -> Result<CkReport, AllocError> {
        let end = device_size / BLOCK * BLOCK;
        if end < DATA_START + BLOCK {
            return Err(AllocError::TooSmall);
        }
        let a = decode(disk, STORE_START)?;
        let b = decode(disk, STORE_START + SLOT)?;
        let copies = [&a, &b].map(|c| c.as_ref().map(|(g, t)| (*g, t.len())));
        let (_, table) = [a, b]
            .into_iter()
            .flatten()
            .max_by_key(|(g, _)| *g)
            .ok_or(AllocError::NoTable)?;
        free_runs(&table, end)?;
        Ok(CkReport {
            copies,
            files: table.len(),
        })
    }

    /// Read the newest valid table and rebuild the free space from it.
    pub fn load(
        mut disk: D,
        device_size: u128,
        ttl_ms: Option<u64>,
        clock: C,
        key: u64,
    ) -> Result<Self, AllocError> {
        let end = device_size / BLOCK * BLOCK;
        if end < DATA_START + BLOCK {
            return Err(AllocError::TooSmall);
        }
        let a = decode(&mut disk, STORE_START)?;
        let b = decode(&mut disk, STORE_START + SLOT)?;
        let (generation, table) = [a, b]
            .into_iter()
            .flatten()
            .max_by_key(|(g, _)| *g)
            .ok_or(AllocError::NoTable)?;

        let free = free_runs(&table, end)?;
        let stub = Stub::new(free, device_size, ttl_ms, clock, key)?;
        Ok(DiskAlloc {
            disk,
            stub,
            table,
            generation,
            broken: false,
            orphans: Vec::new(),
        })
    }

    /// A write slip for a new file of `len` bytes, rounded up to whole blocks.
    /// Nothing is written to the table yet.
    pub fn allocate(&mut self, file_id: u64, len: u128) -> Result<Slip, AllocError> {
        self.usable()?;
        if self.find(file_id).is_some() {
            return Err(AllocError::Exists);
        }
        // One writer per file (AS-033).
        if self.stub.has_live(file_id) {
            return Err(AllocError::Busy);
        }
        let rounded = len
            .div_ceil(BLOCK)
            .checked_mul(BLOCK)
            .ok_or(StubError::NoSpace)?;
        Ok(self.stub.allocate(file_id, rounded, true)?)
    }

    /// A write slip for the largest free run, for a file whose size is not yet
    /// known. `commit` gives the unused tail back.
    pub fn allocate_largest(&mut self, file_id: u64) -> Result<Slip, AllocError> {
        let most = self
            .stub
            .free_runs()
            .iter()
            .map(|r| r.len)
            .max()
            .unwrap_or(0);
        if most == 0 {
            return Err(StubError::NoSpace.into());
        }
        self.allocate(file_id, most)
    }

    /// Put the file in the table under `name` and end the write slip. A file
    /// already called `name` is replaced by the same table write.
    /// PRE: the caller has written the data and verified it.
    pub fn commit(&mut self, slip: &Slip, len: u128, name: &[u8]) -> Result<(), AllocError> {
        self.usable()?;
        let own = self.stub.live_slip(slip)?.clone();
        if !own.writes {
            return Err(AllocError::NotWritable);
        }
        if self.stub.expired(&own) {
            return Err(AllocError::Expired);
        }
        if len > own.extent.len {
            return Err(AllocError::BadLength);
        }
        check_name(name)?;
        // An empty file still owns one block, so every row has a range.
        let keep = len.div_ceil(BLOCK).max(1) * BLOCK;
        let old = self.find_name(name).cloned();
        let mut next: Vec<Entry> = self
            .table
            .iter()
            .filter(|e| e.name != name)
            .cloned()
            .collect();
        next.push(Entry {
            file_id: own.file_id,
            first_lba: own.extent.start / BLOCK,
            last_lba: (own.extent.start + keep) / BLOCK - 1,
            len,
            name: name.to_vec(),
        });
        // Data must be on the device BEFORE a row points at it, or a crash
        // can leave a file full of garbage.
        self.disk.flush()?;
        self.store(next)?;
        self.stub.end_slip(&own)?;
        if own.extent.len > keep {
            self.stub.free(Extent {
                start: own.extent.start + keep,
                len: own.extent.len - keep,
            });
        }
        if let Some(e) = old {
            self.retire(&e);
        }
        Ok(())
    }

    /// Rename in ONE table write, so it happens fully or not at all.
    pub fn rename(&mut self, file_id: u64, to: &[u8], replace: bool) -> Result<(), AllocError> {
        self.usable()?;
        check_name(to)?;
        self.find(file_id).ok_or(AllocError::NotFound)?;
        let old = self.find_name(to).filter(|e| e.file_id != file_id).cloned();
        if old.is_some() && !replace {
            return Err(AllocError::Exists);
        }
        let gone = old.as_ref().map(|e| e.file_id);
        let mut next: Vec<Entry> = self
            .table
            .iter()
            .filter(|e| Some(e.file_id) != gone)
            .cloned()
            .collect();
        for e in next.iter_mut().filter(|e| e.file_id == file_id) {
            e.name = to.to_vec();
        }
        self.store(next)?;
        if let Some(e) = old {
            self.retire(&e);
        }
        Ok(())
    }

    /// A read slip for a stored file, and the file's length in bytes.
    pub fn open_read(&mut self, file_id: u64) -> Result<(Slip, u128), AllocError> {
        self.usable()?;
        let e = self.find(file_id).ok_or(AllocError::NotFound)?;
        let (extent, len) = (e.extent(), e.len);
        Ok((self.stub.grant_existing(file_id, extent, false), len))
    }

    /// End a slip. A write slip that was never committed frees its space.
    pub fn release(&mut self, slip: &Slip) -> Result<(), AllocError> {
        let own = self.stub.end_slip(slip)?;
        if let Some(i) = self.orphans.iter().position(|(id, _)| *id == own.file_id) {
            if !self.stub.has_live(own.file_id) {
                let (_, extent) = self.orphans.remove(i);
                self.stub.free(extent);
            }
        } else if self.find(own.file_id).is_none() {
            self.stub.free(own.extent);
        }
        Ok(())
    }

    /// Delete a file: take its row out, then free its space (later, if a
    /// reader still holds it).
    pub fn remove(&mut self, file_id: u64) -> Result<(), AllocError> {
        self.usable()?;
        let e = self.find(file_id).ok_or(AllocError::NotFound)?.clone();
        let next = self
            .table
            .iter()
            .filter(|r| r.file_id != file_id)
            .cloned()
            .collect();
        self.store(next)?;
        self.retire(&e);
        Ok(())
    }

    /// Free a range whose row is gone, unless a slip is still out on it.
    fn retire(&mut self, e: &Entry) {
        if self.stub.has_live(e.file_id) {
            self.orphans.push((e.file_id, e.extent()));
        } else {
            self.stub.free(e.extent());
        }
    }

    pub fn find(&self, file_id: u64) -> Option<&Entry> {
        self.table.iter().find(|e| e.file_id == file_id)
    }

    pub fn find_name(&self, name: &[u8]) -> Option<&Entry> {
        self.table.iter().find(|e| e.name == name)
    }

    pub fn files(&self) -> &[Entry] {
        &self.table
    }

    /// Unused stretches, in bytes. Space under an open write is not listed.
    pub fn free_runs(&self) -> &[Extent] {
        self.stub.free_runs()
    }

    pub fn free_bytes(&self) -> u128 {
        self.stub.free_runs().iter().map(|r| r.len).sum()
    }

    /// The disk, for the caller's data I/O until the engine replaces it.
    pub fn disk(&mut self) -> &mut D {
        &mut self.disk
    }

    pub fn into_disk(self) -> D {
        self.disk
    }

    fn usable(&self) -> Result<(), AllocError> {
        if self.broken {
            Err(AllocError::Broken)
        } else {
            Ok(())
        }
    }

    /// Write `next` to the older copy; adopt it only once it is flushed.
    fn store(&mut self, next: Vec<Entry>) -> Result<(), AllocError> {
        if next.len() > MAX_ENTRIES {
            return Err(AllocError::TableFull);
        }
        let generation = self.generation + 1;
        let at = STORE_START + u128::from(generation % 2) * SLOT;
        let written = self
            .disk
            .write_at(at, &encode(generation, &next))
            .and_then(|()| self.disk.flush());
        if let Err(e) = written {
            self.broken = true;
            return Err(e.into());
        }
        self.generation = generation;
        self.table = next;
        Ok(())
    }
}

fn check_name(name: &[u8]) -> Result<(), AllocError> {
    if name.is_empty() || name.len() > NAME_MAX || name.contains(&b'/') || name.contains(&0) {
        Err(AllocError::BadName)
    } else {
        Ok(())
    }
}

/// [PROPOSAL] FNV-1a: catches torn or damaged tables, not attackers.
fn checksum(generation: u64, body: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in generation.to_le_bytes().iter().chain(body) {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn encode(generation: u64, table: &[Entry]) -> Vec<u8> {
    let mut body = Vec::with_capacity(table.len() * ENTRY);
    for e in table {
        body.extend_from_slice(&e.file_id.to_le_bytes());
        body.extend_from_slice(&e.first_lba.to_le_bytes());
        body.extend_from_slice(&e.last_lba.to_le_bytes());
        body.extend_from_slice(&e.len.to_le_bytes());
        body.push(e.name.len() as u8); // `check_name` keeps it <= 255
        body.extend_from_slice(&e.name);
        body.resize(body.len() + NAME_MAX - e.name.len(), 0);
    }
    let mut out = MAGIC.to_vec();
    out.extend_from_slice(&generation.to_le_bytes());
    out.extend_from_slice(&(table.len() as u64).to_le_bytes());
    out.extend_from_slice(&checksum(generation, &body).to_le_bytes());
    out.extend_from_slice(&body);
    // Whole blocks, so a raw device accepts the write.
    out.resize(out.len().next_multiple_of(BLOCK as usize), 0);
    out
}

/// `Ok(None)` = this copy is not a valid table. A read error is returned as is.
fn decode<D: TableDisk>(disk: &mut D, at: u128) -> io::Result<Option<(u64, Vec<Entry>)>> {
    let mut head = vec![0; BLOCK as usize];
    disk.read_at(at, &mut head)?;
    let word = |i: usize| u64::from_le_bytes(head[i..i + 8].try_into().unwrap());
    let (generation, count, sum) = (word(8), word(16), word(24));
    if &head[..8] != MAGIC || count > MAX_ENTRIES as u64 {
        return Ok(None);
    }
    let body_len = count as usize * ENTRY;
    let mut all = vec![0; (HEADER + body_len).next_multiple_of(BLOCK as usize)];
    disk.read_at(at, &mut all)?;
    let body = &all[HEADER..HEADER + body_len];
    if checksum(generation, body) != sum {
        return Ok(None);
    }
    let table = body
        .as_chunks::<ENTRY>()
        .0
        .iter()
        .map(|r| {
            let wide = |i: usize| u128::from_le_bytes(r[i..i + 16].try_into().unwrap());
            Entry {
                file_id: u64::from_le_bytes(r[..8].try_into().unwrap()),
                first_lba: wide(8),
                last_lba: wide(24),
                len: wide(40),
                name: r[57..57 + usize::from(r[56])].to_vec(),
            }
        })
        .collect();
    Ok(Some((generation, table)))
}

/// [PROPOSAL] Tests. Goal of each is its name.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::FakeClock;

    const SIZE: u128 = DATA_START + 64 * BLOCK;

    /// RAM disk; `tear` cuts the next write short, like a power loss.
    #[derive(Debug)]
    struct Ram {
        bytes: Vec<u8>,
        tear: bool,
    }
    impl TableDisk for Ram {
        fn read_at(&mut self, o: u128, buf: &mut [u8]) -> io::Result<()> {
            buf.copy_from_slice(&self.bytes[o as usize..o as usize + buf.len()]);
            Ok(())
        }
        fn write_at(&mut self, o: u128, data: &[u8]) -> io::Result<()> {
            let n = if self.tear { 40 } else { data.len() };
            self.bytes[o as usize..o as usize + n].copy_from_slice(&data[..n]);
            if self.tear {
                return Err(io::ErrorKind::Other.into());
            }
            Ok(())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn load(disk: Ram) -> DiskAlloc<Ram, FakeClock> {
        DiskAlloc::load(disk, SIZE, None, FakeClock::new(0), 1).unwrap()
    }
    fn fresh() -> DiskAlloc<Ram, FakeClock> {
        let mut d = Ram {
            bytes: vec![0; SIZE as usize],
            tear: false,
        };
        DiskAlloc::<Ram, FakeClock>::format(&mut d).unwrap();
        load(d)
    }
    fn put(a: &mut DiskAlloc<Ram, FakeClock>, id: u64, len: u128) -> Extent {
        let s = a.allocate(id, len).unwrap();
        a.commit(&s, len, format!("f{id}").as_bytes()).unwrap();
        s.extent
    }

    #[test]
    fn committed_file_and_data_survive_restart() {
        let mut a = fresh();
        let s = a.allocate(7, 5).unwrap();
        a.disk().write_at(s.extent.start, b"hello").unwrap();
        let mut back = [0; 5];
        a.disk().read_at(s.extent.start, &mut back).unwrap(); // verify
        assert_eq!(&back, b"hello");
        a.commit(&s, 5, b"a").unwrap();
        let mut a = load(a.into_disk());
        let (r, len) = a.open_read(7).unwrap();
        assert_eq!((r.extent, len, r.writes), (s.extent, 5, false));
    }

    #[test]
    fn uncommitted_file_does_not_exist_after_restart() {
        let mut a = fresh();
        let s = a.allocate(7, 100).unwrap();
        let mut a = load(a.into_disk());
        assert!(a.find(7).is_none());
        assert_eq!(a.allocate(8, 100).unwrap().extent, s.extent);
    }

    #[test]
    fn torn_table_write_keeps_the_old_table() {
        let mut a = fresh();
        put(&mut a, 1, 10);
        let s = a.allocate(2, 10).unwrap();
        a.disk().tear = true;
        assert!(matches!(a.commit(&s, 10, b"b"), Err(AllocError::Io(_))));
        assert!(matches!(a.allocate(3, 10), Err(AllocError::Broken)));
        let mut d = a.into_disk();
        d.tear = false;
        let a = load(d);
        assert!(a.find(1).is_some() && a.find(2).is_none());
    }

    #[test]
    fn remove_frees_space_only_after_the_last_reader() {
        let mut a = fresh();
        let first = put(&mut a, 1, 10);
        let (r, _) = a.open_read(1).unwrap();
        let free = a.free_bytes();
        a.remove(1).unwrap();
        assert_eq!(a.free_bytes(), free);
        a.release(&r).unwrap();
        assert_eq!(a.free_bytes(), free + first.len);
    }

    #[test]
    fn commit_trims_replaces_and_rename_survives_restart() {
        let mut a = fresh();
        let free = a.free_bytes();
        let s = a.allocate_largest(1).unwrap();
        a.commit(&s, 10, b"x").unwrap();
        assert_eq!(a.free_bytes(), free - BLOCK);
        let s = a.allocate_largest(2).unwrap();
        a.commit(&s, 0, b"f2").unwrap(); // an empty file
        let s = a.allocate(3, 20).unwrap();
        a.commit(&s, 20, b"x").unwrap(); // replaces file 1
        assert!(a.find(1).is_none());
        assert!(matches!(a.rename(3, b"f2", false), Err(AllocError::Exists)));
        a.rename(3, b"f2", true).unwrap();
        let a = load(a.into_disk());
        assert_eq!(
            (a.files().len(), a.find_name(b"f2").unwrap().file_id),
            (1, 3)
        );
        assert_eq!(a.free_bytes(), free - BLOCK);
    }

    #[test]
    fn releasing_a_read_slip_does_not_free_the_file() {
        let mut a = fresh();
        let first = put(&mut a, 1, 10);
        let (r, _) = a.open_read(1).unwrap();
        a.release(&r).unwrap();
        assert_ne!(a.allocate(2, 10).unwrap().extent.start, first.start);
    }

    #[test]
    fn refuses_duplicates_bad_lengths_expiry_and_blank_disks() {
        let mut a = fresh();
        put(&mut a, 1, 10);
        assert!(matches!(a.allocate(1, 10), Err(AllocError::Exists)));
        let s = a.allocate(2, 10).unwrap();
        assert!(matches!(a.allocate(2, 10), Err(AllocError::Busy)));
        assert!(matches!(
            a.commit(&s, BLOCK + 1, b"b"),
            Err(AllocError::BadLength)
        ));
        let clock = FakeClock::new(0);
        let mut a = DiskAlloc::load(a.into_disk(), SIZE, Some(10), clock.clone(), 1).unwrap();
        let s = a.allocate(3, 10).unwrap();
        clock.advance(10);
        assert!(matches!(a.commit(&s, 10, b"b"), Err(AllocError::Expired)));
        let blank = Ram {
            bytes: vec![0; SIZE as usize],
            tear: false,
        };
        let r = DiskAlloc::load(blank, SIZE, None, FakeClock::new(0), 1);
        assert!(matches!(r, Err(AllocError::NoTable)));
    }

    #[test]
    fn ck_reports_and_never_writes() {
        let mut a = fresh();
        put(&mut a, 1, 10);
        let mut d = a.into_disk();
        let before = d.bytes.clone();
        let r = DiskAlloc::<Ram, FakeClock>::ck(&mut d, SIZE).unwrap();
        assert_eq!((r.copies, r.files), ([Some((2, 1)), Some((1, 0))], 1));
        assert_eq!(d.bytes, before);
    }

    #[cfg(unix)]
    #[test]
    fn survives_reopening_a_real_file() {
        let path = std::env::temp_dir().join(format!("disk_alloc_{}", std::process::id()));
        let open = || {
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .open(&path)
        };
        let mut f = open().unwrap();
        f.set_len(SIZE as u64).unwrap();
        DiskAlloc::<std::fs::File, FakeClock>::format(&mut f).unwrap();
        let mut a = DiskAlloc::load(f, SIZE, None, FakeClock::new(0), 1).unwrap();
        let s = a.allocate(9, 10).unwrap();
        a.commit(&s, 10, b"b").unwrap();
        drop(a);
        let a = DiskAlloc::load(open().unwrap(), SIZE, None, FakeClock::new(0), 1).unwrap();
        assert!(a.find(9).is_some());
        std::fs::remove_file(path).unwrap();
    }
}
