# Warmup RAM estimates (Claude, 2026-12-19) - ESTIMATES, not measurements

## Inputs
- Verified in docs (`DECISIONS-FORMAT-8.md` G1): identifier row = 256 B by default (`row_size`, format-time). The table is indexed by identifier: `identifier_table_lba + identifier * row_size`.
- Verified in docs (`fs.info` 15a): every B-tree node ends with a 16 B checksum trailer.
- NOT in the docs (assumed here): node size = 4 KiB, internal entry about 32 B (fan-out about 127), leaf entry about 80 B (about 50 per leaf), nodes 70% full.
- Not counted: names, extent lists and ACLs (variable length, blob region).

## Result
| Files | Identifier table (256 B each) | Leaves | Internal nodes (all levels above leaves) | Tree height |
|---:|---:|---:|---:|---:|
| 100,000 | 24 MB | 2,858 nodes, 11 MB | 34 nodes, 0.1 MB | 3 |
| 1,000,000 | 244 MB | 28,572 nodes, 112 MB | 327 nodes, 1.3 MB | 4 |
| 5,000,000 | 1,221 MB | 142,858 nodes, 558 MB | 1,627 nodes, 6.4 MB | 4 |
| 20,000,000 | 4,883 MB | 571,429 nodes, 2,232 MB | 6,502 nodes, 25 MB | 4 |

## Reading
- Caching the first 3 levels (all internal nodes for these sizes) costs 0.1 to 25 MB: negligible. A lookup then needs one disk read (the leaf).
- The identifier table is the big number if it is loaded whole: 244 MB at 1M files, 1.2 GB at 5M.
- Replace the assumed node and entry sizes with real ones when the B-tree format is fixed.
