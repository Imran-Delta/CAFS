# What other filesystems do: allocation sharding, space grants, log recovery

**Date:** 2026-12-11
**Purpose:** ideas for the CAFS allocator, permission slips (grants) and WAL. Design documents only. No code was read, per the clean-room rule (`OPEN_ITEMS` E7).
**Method:** standard web searches, then page fetches summarised by a small model. The summaries are not verbatim, and some pages were only partly read. Anything marked **not verified** comes from memory or was cut off.

## 1. Sharding allocation so work runs in parallel

- **XFS allocation groups (AGs).** Allocation and deallocation run concurrently when they fall in different AGs and touch no shared objects. With only four AGs, parallel metadata work scales to four CPUs, so small filesystems should match AG count to the system's concurrency. A single directory can't be modified concurrently, and new directories are spread across AGs. Source is an old RHEL 6 tuning guide, so check it against current XFS before relying on it. [Red Hat](https://docs.redhat.com/en/documentation/Red_Hat_Enterprise_Linux/6/html/performance_tuning_guide/ch07s03s02s02s03)
- **ZFS metaslabs.** Each device is split into about 200 metaslabs. Each keeps free space in memory as range trees (by address and by size), and persists it as an append-only space map log. Freed space waits a few transaction groups before reuse. [Delphix](https://delphix.com/blog/openzfs-code-walk-metaslabs-and-space-maps)
- **ZFS block picking.** About 1 MB is allocated on one device, then it moves round-robin to the next. Each device has one active metaslab per transaction group (about 1% of the device), so writes stay dense. If a metaslab must be loaded, allocating threads go to other devices instead of blocking. This is an older design post. [Oracle](https://blogs.oracle.com/solaris/block-picking)

**For CAFS:** the zone model is consistent with all of these. Two lessons: the zone count is a tuning knob (too few zones limits parallelism), and a hotspot such as one directory still serialises within its zone, so placement policy ("Parallel-Spread") matters.

## 2. Handing out space ahead of writes (closest to slips)

- **bcachefs open buckets.** An open bucket "represents a bucket currently being allocated from". It is reference counted to prevent double allocation. A write takes a reference when it allocates and releases it after it creates the extent that points to the space. A flag marks a bucket as owned by the allocator while any open bucket references it. [bcachefs.org](https://bcachefs.org/Allocator/)
- **bcachefs buckets.** The disk is split into buckets of about 512 KiB to 2 MiB, written sequentially, with a generation number bumped on reuse. The fast path is a bump allocator. Copy GC needs an 8-12% reserve. [bcachefs docs](https://bcachefs-docs.readthedocs.io/en/latest/bucketbased.html)
- **Gap:** neither page says what happens to handed-out but unused space after a crash. This is the key question for slips. My own reasoning, not from a source: with copy-on-write, a block written under a slip but never committed is unreferenced, so recovery can free it.
- **Not verified:** ext4 multiblock-allocator preallocation, XFS delayed allocation, btrfs reservations (reserve before write). These are from memory only.
- **Not checked:** whether bcachefs is still in the mainline kernel tree. The design pages stay useful either way.

## 3. Log location and recovery

- **ext4 journal.** The journal is normally a hidden inode (usually inode 8), and the first 68 bytes of that inode are copied into the superblock. An external journal is identified by UUID. The journal superblock holds the length, first block, expected sequence, start and head. A start of zero does not mean the journal is clean. [kernel.org](https://www.kernel.org/doc/Documentation/filesystems/ext4/journal.rst)
- **ext4 recovery.** Each transaction starts with a descriptor or revocation block and ends with a commit block carrying the transaction's sequence ID. A transaction with no commit record or mismatched checksums is discarded. With checksum v2/v3, block tags checksum the journal UUID, sequence number and data block. Replay runs up to the latest valid commit. **Revocation records** stop replay from rewriting blocks that were freed and later reused as file data.
- **XFS.** A checkpoint must be slightly under half the log so at least one complete transaction remains for finding the log's head and tail. The log sequence number (LSN) directly encodes a location in the log. Superblock log fields and cycle numbers are **not verified** (the PDF text was cut off at 100,000 of 365,000 characters). [XFS docs](https://cdn.kernel.org/pub/linux/utils/fs/xfs/docs/xfs_filesystem_structure.pdf)
- **ZFS intent log:** not retrieved.

**For CAFS:**
- The WAL region is recorded in a persisted anchor, and recovery scans only that region (agreed).
- Putting a volume identifier and epoch into each record's checksum is the stale-block defence. Blocks from an earlier life of the volume then fail the check. This is ext4's journal-UUID idea.
- The end of the log is the last valid commit, and a half-written transaction is discarded.
- **New open question:** ext4's revocation exists because replay can overwrite a block that has since been freed and reused. Does CAFS WAL replay have the same hazard? Add it to `OPEN_ITEMS`.

## 4. A separate allocator process or lease-style grants

Nothing found in this pass. The ntfs-3g "serialise everything" precedent is already cited in `allocator.md`. Still open.

## Gaps for a later pass

- XFS superblock log fields and cycle numbers.
- The ZFS intent log.
- ext4 preallocation and btrfs reservations, from primary sources.
- Lease-with-TTL designs from distributed filesystems, for the slip TTL.
