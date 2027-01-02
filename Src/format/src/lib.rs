// SPDX-License-Identifier: BSD-3-Clause
// SPDX-FileCopyrightText: 2026-2027 Imran Bin Gifary

//! What `mk` writes besides the file table, and how it is read back. Bytes in,
//! bytes out: the caller does the I/O. Follows `Docs/fs.info`, except:
//! version 8, every pointer slot is 4096 bytes, and the superblock has
//! `block_size` at 88. All numbers are little-endian.
//!
//! ```text
//! slot 0 -> superblock         slot 3    -> User/Meta table -> file table
//! slot 1    (config, unused)   slot 4, 5 -> Function Table
//! ```
//! Each table has a copy near the front and one at the end of the device.

use std::fmt::Write as _;

/// Pointer slot and table size. [PROPOSAL] Also the only block size for now.
pub const BLOCK: u64 = 4096;
pub const VERSION: u32 = 8;
/// `namespace_structure_id`: 1 is the B-tree, 2 the simple file table.
pub const STORE_SIMPLE_TABLE: u32 = 2;
/// Blocks kept free at the end of the device for the second copies.
const TAIL_BLOCKS: u64 = 256;
const PTR_MAGIC: &[u8; 8] = b"CAFSPTR\0";
const SB_MAGIC: u32 = 0x5355_5042;
/// Front copies: superblock, User/Meta, Function Table.
const FRONT: [u64; 3] = [16, 17, 18];

/// Bytes the file data may use: the device without the reserved end.
pub fn data_end(device_bytes: u128) -> u128 {
    let block = u128::from(BLOCK);
    (device_bytes / block).saturating_sub(u128::from(TAIL_BLOCKS)) * block
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Volume {
    pub uuid: [u8; 16],
    pub block_size: u32,
    pub flags: u32,
    pub store_id: u32,
    /// Block where the file table starts (User/Meta `btree_root_lba`).
    pub store_root: u64,
    /// The seven Function Table pointers; 0 = not there yet.
    pub function: [u64; 7],
    /// Structures whose first copy was bad.
    pub fallbacks: Vec<&'static str>,
}

/// `(byte offset, bytes)`. Write all `tables`, flush, then `pointers`, so a
/// pointer never leads to a table that is not there.
pub struct Writes {
    pub tables: Vec<(u64, Vec<u8>)>,
    pub pointers: Vec<(u64, Vec<u8>)>,
}

fn put(b: &mut [u8], at: usize, v: &[u8]) {
    b[at..at + v.len()].copy_from_slice(v);
}
fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}
fn u64_at(b: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(b[at..at + 8].try_into().unwrap())
}

/// Put BLAKE3-128 of `b[..end]` at `end`.
fn seal(b: &mut [u8], end: usize) {
    let sum = blake3::hash(&b[..end]);
    put(b, end, &sum.as_bytes()[..16]);
}
fn sealed(b: &[u8], end: usize) -> bool {
    blake3::hash(&b[..end]).as_bytes()[..16] == b[end..end + 16]
}

fn pointer(front: u64, back: u64) -> Vec<u8> {
    let mut b = vec![0; BLOCK as usize];
    for (at, block) in [(0, front), (2048, back)] {
        put(&mut b, at, PTR_MAGIC);
        put(&mut b, at + 8, &block.to_le_bytes());
        put(&mut b, at + 16, &BLOCK.to_le_bytes());
        let sum = crc32c::crc32c(&b[at..at + 24]);
        put(&mut b, at + 24, &sum.to_le_bytes());
    }
    b
}

/// Everything for a new, empty volume.
pub fn new_volume(device_bytes: u128, uuid: [u8; 16], store_root: u64) -> Writes {
    let blocks = u64::try_from(device_bytes).expect("device below 16 EiB") / BLOCK;
    let back = [blocks - 3, blocks - 2, blocks - 1];

    let mut sb = vec![0; BLOCK as usize];
    put(&mut sb, 0, &SB_MAGIC.to_le_bytes());
    put(&mut sb, 4, &VERSION.to_le_bytes());
    put(&mut sb, 8, &uuid);
    put(&mut sb, 32, &4u64.to_le_bytes()); // function_table_anchor_lba
    put(&mut sb, 64, &1u32.to_le_bytes()); // anchor checksum: BLAKE3-128
    put(&mut sb, 68, &1u32.to_le_bytes()); // pointer checksum: CRC32C
    put(&mut sb, 84, &STORE_SIMPLE_TABLE.to_le_bytes());
    put(&mut sb, 88, &(BLOCK as u32).to_le_bytes());
    seal(&mut sb, 4080);

    let mut meta = vec![0; BLOCK as usize];
    put(&mut meta, 0, &1u64.to_le_bytes()); // generation
    put(&mut meta, 16, &store_root.to_le_bytes());
    seal(&mut meta, 128);

    let mut function = vec![0; BLOCK as usize];
    seal(&mut function, 64);

    let mut tables = Vec::new();
    for (i, t) in [sb, meta, function].into_iter().enumerate() {
        tables.push((FRONT[i] * BLOCK, t.clone()));
        tables.push((back[i] * BLOCK, t));
    }
    let pointers = [(0, 0), (3, 1), (4, 2), (5, 2)]
        .into_iter()
        .map(|(slot, i)| (slot * BLOCK, pointer(FRONT[i], back[i])))
        .collect();
    Writes { tables, pointers }
}

/// Read one table: try each slot, and both of its pointers.
fn find(
    read: &mut impl FnMut(u64, &mut [u8]) -> bool,
    slots: &[u64],
    valid: impl Fn(&[u8]) -> bool,
    name: &'static str,
    fallbacks: &mut Vec<&'static str>,
) -> Result<Vec<u8>, String> {
    let mut first_try = true;
    let mut slot_bytes = vec![0; BLOCK as usize];
    let mut table = vec![0; BLOCK as usize];
    for &slot in slots {
        let got = read(slot * BLOCK, &mut slot_bytes);
        for at in [0, 2048] {
            let p = &slot_bytes[at..at + 28];
            let good = got && &p[..8] == PTR_MAGIC && crc32c::crc32c(&p[..24]) == u32_at(p, 24);
            let offset = good.then(|| u64_at(p, 8).checked_mul(BLOCK)).flatten();
            if offset.is_some_and(|o| read(o, &mut table)) && valid(&table) {
                if !first_try {
                    fallbacks.push(name);
                }
                return Ok(table);
            }
            first_try = false;
        }
    }
    Err(format!("no valid {name}: not a CAFS volume, or damaged"))
}

/// `read` fills the buffer from a byte offset and says whether it could.
pub fn open(mut read: impl FnMut(u64, &mut [u8]) -> bool) -> Result<Volume, String> {
    let mut fallbacks = Vec::new();
    let sb = find(
        &mut read,
        &[0],
        |b| u32_at(b, 0) == SB_MAGIC && sealed(b, 4080),
        "superblock",
        &mut fallbacks,
    )?;
    let version = u32_at(&sb, 4);
    if version != VERSION {
        return Err(format!(
            "format version {version}, this build reads {VERSION}"
        ));
    }
    let (block_size, flags, store_id) = (u32_at(&sb, 88), u32_at(&sb, 56), u32_at(&sb, 84));
    if u64::from(block_size) != BLOCK || flags != 0 || store_id != STORE_SIMPLE_TABLE {
        return Err(format!(
            "unsupported: block_size {block_size}, flags {flags:#x}, store {store_id}"
        ));
    }
    let meta = find(
        &mut read,
        &[3],
        |b| sealed(b, 128),
        "User/Meta table",
        &mut fallbacks,
    )?;
    let ft = find(
        &mut read,
        &[4, 5],
        |b| sealed(b, 64),
        "Function Table",
        &mut fallbacks,
    )?;
    Ok(Volume {
        uuid: sb[8..24].try_into().unwrap(),
        block_size,
        flags,
        store_id,
        store_root: u64_at(&meta, 16),
        function: std::array::from_fn(|i| u64_at(&ft, i * 8)),
        fallbacks,
    })
}

impl Volume {
    /// `key=value` lines, for `ck` and `query`.
    pub fn describe(&self) -> String {
        let mut out = format!("version={VERSION}\nuuid=");
        for (i, b) in self.uuid.iter().enumerate() {
            let dash = if [4, 6, 8, 10].contains(&i) { "-" } else { "" };
            let _ = write!(out, "{dash}{b:02x}");
        }
        let names = [
            "wal",
            "smart_main",
            "smart_backup",
            "scratch",
            "temp_cache",
            "hash_table",
            "recent_zero_queue",
        ];
        let _ = write!(
            out,
            "\nblock_size={}\nflags={}\nstore_id={}\nstore_root_block={}\n",
            self.block_size, self.flags, self.store_id, self.store_root
        );
        for (name, block) in names.iter().zip(self.function) {
            let _ = writeln!(out, "ft_{name}={block}");
        }
        let _ = writeln!(out, "bad_first_copies={}", self.fallbacks.join(","));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: usize = 4 << 20;

    fn disk() -> Vec<u8> {
        let w = new_volume(SIZE as u128, [7; 16], 256);
        let mut d = vec![0; SIZE];
        for (at, b) in w.tables.iter().chain(&w.pointers) {
            put(&mut d, *at as usize, b);
        }
        d
    }

    fn read(d: &[u8]) -> Result<Volume, String> {
        open(|at, buf| {
            d.get(at as usize..at as usize + buf.len())
                .map(|s| buf.copy_from_slice(s))
                .is_some()
        })
    }

    #[test]
    fn a_new_volume_reads_back() {
        let v = read(&disk()).unwrap();
        assert_eq!((v.uuid, v.store_root, v.fallbacks.len()), ([7; 16], 256, 0));
    }

    #[test]
    fn a_bad_front_copy_falls_back() {
        let mut d = disk();
        d[(FRONT[0] * BLOCK) as usize + 100] ^= 1;
        d[(4 * BLOCK) as usize..(5 * BLOCK) as usize].fill(0);
        let v = read(&d).unwrap();
        assert_eq!(v.fallbacks, ["superblock", "Function Table"]);
    }

    #[test]
    fn an_empty_disk_is_refused() {
        assert!(read(&vec![0; SIZE]).is_err());
    }
}
