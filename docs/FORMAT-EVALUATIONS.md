# Format Evaluations: RAR and Filesystem Images

This note records the design decisions, parsing depth, safety limits and
follow-up work for the RAR archive and FAT/NTFS/HFS filesystem-image
comparators. All four formats are implemented as bounded pure-Rust metadata
parsers and are dispatched through the normal structured-diff pipeline
(`diff/rar.rs` and `diff/filesystems.rs`).

## Summary

| Format | Detection | Parsing depth | External tool | Fallback |
|---|---|---|---|---|
| RAR4 / RAR5 | `Rar!\x1a\x07\x00` / `Rar!\x1a\x07\x01\x00` magic, `.rar` extension | Main header, file/service header count, names, sizes, CRC32, flags, timestamps, attributes, RAR5 extra records (BLAKE2sp hash, times, version, redirection, owner), RAR4/5 packed payload SHA-256, archive SHA-256 | None required; no process is spawned | Malformed/truncated headers, bad CRCs or encrypted headers return an error and the engine compares the archive as binary with a warning |
| FAT12/16/32 | `0x55AA` boot signature + BPB sanity + jump/OEM/geometry; `FAT` FS-type label or image extension (`.fat`, `.ima`, `.img`, `.vhd`, `.dd`) | Boot sector/BPB, volume label/serial, FAT12/16/32 classification, bounded FAT entry summary, free/used/EOF/bad/reserved counts, invalid links, cycle detection, fixed root or FAT32 cluster-chain root directory with VFAT LFN names and entry digests, image SHA-256 | None | Invalid boot sector/BPB returns an error and falls back to binary diff |
| NTFS | OEM `"NTFS    "` + `0x55AA` + valid boot geometry | Boot sector/BPB (cluster/record/index sizes, MFT/MFTMirr location, volume serial), first bounded `$MFT` records, `FILE` signature and update-sequence array validation (512-byte stride), `$STANDARD_INFORMATION`, `$FILE_NAME`, resident/non-resident `$DATA` metadata, resident digest, image SHA-256 | None | Bad OEM/geometry, invalid fixup arrays or out-of-bounds records return an error and fall back to binary diff |
| HFS / HFS+ / HFSX | `BD` MDB at offset 1024 or `H+`/`HX` volume header with version/block/extent consistency checks | HFS+ volume header (block size/count, free blocks, timestamps, attributes, finder info, encodings), fork descriptors for allocation/extents/catalog/attributes/startup, bounded B-tree header nodes for the catalog/extents/attributes forks, journal info block, image SHA-256; HFS classic MDB fields, volume name, extents-overflow and catalog extents | None | Implausible headers (invalid block size, allocation fork mismatch, bad extents, non-printable MDB name) are rejected; malformed input falls back to binary diff |
| UDF / ECMA-167 | Volume Recognition Sequence (`BEA01`/`NSR02`/`NSR03`/`TEA01` at 2048-byte sectors 16+), or validated Anchor Volume Descriptor Pointer (tag id 2 at sector 256 or 16, checksum/location checked); `.udf` extension fallback | Anchor main/reserve descriptor sequence, Primary/Partition/Logical Volume/Implementation Use/Unallocated/Terminating descriptors with tag identifier/checksum/location validation, volume/volume-set/logical-volume identifiers, logical block size, partition starts/lengths, domain/implementation IDs, timestamps, bounded best-effort FSD/root File Entry/FID root directory entries (extent caps, visited-block cycle detection), image SHA-256 | None | Invalid tag checksum/location, missing PVD/LVD, out-of-range descriptor sequence or malformed blocks return an error and fall back to binary diff; root metadata errors are reported in-band without losing volume metadata |
| exFAT | OEM `"EXFAT   "` + `0x55AA` + zero MustBeZero bytes + sane shift/BPB geometry; `.exfat` extension fallback | Boot/BPB fields (volume length, FAT offset/length, cluster heap, cluster count, root cluster, serial, revision, flags, shifts, FAT count, percent-in-use), bounded active-FAT summary (free/used/EOF/bad/reserved/invalid links, cycle detection), bounded root cluster chain and directory entry sets (file 0x85, stream 0xC0, filename 0xC1 UTF-16LE, volume label 0x83) with attributes, timestamps, set checksum validation and digests, image SHA-256 | None | Invalid boot fields/geometry return an error and fall back to binary diff; bounded FAT/root scans mark `truncated`/`cycle` |
| Android LP / `super.img` | Geometry magic `0x616c4467` (little-endian) at offset 4096 or backup 8192 with struct size and SHA-256 checksum, or validated metadata header magic `0x414c5030` at offset 12288; `.lp`/`.super.img` extension fallback | Primary/backup geometry, metadata slot offsets (`12288 + metadata_max_size * slot` and backup region), v1.0 128-byte / v1.2 256-byte metadata header with header/table SHA-256 checksums, table descriptors/offsets/entry sizes, partition entries (name/attributes/extent range/group), extent entries (sectors/target type/data/source), group entries (name/flags/max size), block-device entries (first sector/alignment/size/name/flags), image SHA-256 | None | Bad magic/checksum/version/header size/table bounds or out-of-range references invalidate a slot (backup slot tried) and fall back to binary diff if no valid metadata slot exists |

## Post-2.0.0-pre3 Depth Extension Update

The parsers above remain bounded pure-Rust metadata parsers, and the
`post-2.0.0-pre3` format-depth batch adds bounded content traversal without
changing their fail-closed rules:

- **FAT12/16/32**: recursively walks subdirectories and hashes file payloads
  through FAT chains (depth 16, 1,024 entries, 512 KiB/file, 4 MiB total).
- **NTFS**: decodes signed non-resident `$DATA` runlists, merges
  `$ATTRIBUTE_LIST` extension records and traverses bounded
  `$INDEX_ROOT`/`$INDEX_ALLOCATION` entries (with MFT `$FILE_NAME` parent
  fallback), hashing resident/non-resident payloads within caps.
- **HFS+/HFSX**: traverses catalog B-tree leaves, resolves extents-overflow
  extents, compares decmpfs compression metadata and hashes bounded data and
  resource forks; HFS classic remains metadata-only.
- **UDF / exFAT**: recursively walk subdirectories and hash file payloads
  (UDF via FID ICBs/File Entry allocation descriptors; exFAT via FAT chains and
  NoFatChain contiguous runs) with path/cycle/depth/entry/byte caps.
- **RAR**: stored-method entries (RAR4/RAR5 method 0) add bounded content
  SHA-256/previews and explicit content status markers
  (`encrypted`/`split_volume`/`unsupported_compression`/`unavailable`); no
  decompressor or external tool is used.
- **Android LP**: adds checked extent byte ranges and overflow/bounds summaries;
  partition payloads remain unread (`payload_analysis: metadata_only`).

Remaining out-of-scope items include compressed RAR methods, full UDF indirect
entries/decompression, HFS classic catalog traversal, exFAT up-case/allocation
bitmaps, NTFS named-stream traversal and payload caps beyond the documented
bounds.

## RAR: External Tool Decision

`unrar`, `7z` and `rar` were evaluated as an optional listing/extraction
scheme. An external-tool path could expose full decompressed payload semantics
when a tool is installed, but it also introduces:

- a hard-to-verify dependency on user-installed binaries, licensing and platform
  differences;
- subprocess attack surface (argument handling, hostile file names, environment
  inheritance, working-directory writes);
- timeout/output-limit/process-tree cleanup requirements and temporary
  extraction files that must be deleted safely;
- decompression-bomb/resource-budget risks if extraction is enabled by default.

The chosen implementation therefore **does not spawn external tools**. RAR
support is a deterministic, bounded header parser: it reads archive main
headers, file/service headers, names, sizes, CRC32, timestamps, flags, RAR5
extra metadata and hashes, and computes packed-payload and archive SHA-256
digests without decompressing anything. This is enough for meaningful
structured diffs (entry additions/removals/renames, size/CRC/hash/timestamp
changes, encryption/split flags, RAR5 BLAKE2sp hashes) and never requires
`unrar`/`7z`/`rar` to be installed.

If extraction-backed semantics are added later, they should remain strictly
opt-in and separate from the default path, with an explicit executable path,
shell-free `Command` arguments, a timeout, bounded stdout/stderr, a temporary
directory removed on drop, and the existing shared expanded-bytes budget. It
must never be required for basic RAR comparison.

## Filesystem Depth and Full-Extraction Follow-up

The filesystem parsers intentionally stop at metadata:

- **FAT**: boot/BPB geometry and FAT summary are parsed, and only the root
  directory is walked (fixed root area for FAT12/16, root cluster chain for
  FAT32, capped). Regular file data clusters and subdirectories are not read.
- **NTFS**: the boot sector and a bounded prefix of `$MFT` records are parsed.
  Non-resident `$DATA` runs, attribute lists, continuation records, index
  allocation trees (`$INDEX_ROOT`/`$INDEX_ALLOCATION`) and directory traversal
  are not decoded.
- **HFS/HFS+**: the volume header/MDB, fork extents, journal info and the
  bounded B-tree *header nodes* are parsed. Catalog leaf nodes (files/folders),
  extents-overflow B-trees, hard links, decmpfs compression and resource forks
  are not traversed.

Full filesystem extraction is a deliberate follow-up rather than part of this
change. Reading file payloads and recursively walking directories requires a
larger, higher-risk implementation surface: mapping-pair/VCN decoding (NTFS),
FAT cluster-chain and long-name edge cases, HFS+ catalog B-tree and extents
overflow traversal, symlink/path-traversal defenses, sparse/huge file and
decompression limits, cycle detection across attributes/catalog nodes, and
separate resource accounting for extracted bytes. Returning an image as
"equal" based on metadata alone is prevented by including an `image_sha256`
(and `archive_sha256` for RAR) over the full input, so a payload-only byte
change is still reported as structured metadata/hash difference and malformed
images fall back to binary comparison.

## Detection and False-Positive Rules

- RAR uses exact 7/8-byte signatures; the `.rar` extension is a fallback kind
  when the magic is absent or the archive is an SFX module.
- FAT requires a `0x55AA` boot sector with a valid jump (`EB`/`E9`), printable
  OEM ID, power-of-two bytes/sector and sectors/cluster, sane reserved/FAT/
  total-sector arithmetic and a nonzero data cluster count. Without a `FAT`
  FS-type label, only image-like extensions (`.fat`, `.ima`, `.img`, `.vhd`,
  `.dd`) are accepted.
- NTFS requires the exact `"NTFS    "` OEM ID, `0x55AA`, valid BPB geometry and
  an in-volume MFT cluster.
- HFS+ requires `H+`/`HX` with matching version (4/5), power-of-two block size
  in 512 B..1 MiB, nonzero total blocks, free <= total blocks, a matching
  allocation fork size/block count, and in-range fork extents. HFS classic
  requires `BD`, valid allocation block size/count, printable nonempty volume
  name and in-range extents. Arbitrary binaries with stray `H+`/`BD` bytes are
  rejected.

## Safety and Resource Limits

All parsers are pure Rust, `#![forbid(unsafe_code)]`, use checked arithmetic and
bounded reads, avoid `unwrap`/`expect`/`unreachable` in parser source, and are
wrapped by the engine's panic guard. The normal `--max-file-bytes` limit
(64 MiB default) bounds the materialized input; `--no-file-size-limit` removes
that outer bound, so each parser also has independent caps:

| Parser | Limits |
|---|---|
| RAR | SFX signature search <= 1 MiB; RAR5 header size <= 2 MiB and size-vint <= 3 bytes; <= 20,000 headers; <= 4,096 file + service headers; names/owner/link targets <= 64 KiB; <= 256 extra records per header; header CRC32 checked; every block/data offset checked against input length |
| FAT | Cluster summary scan <= 262,144 clusters; root entries <= 4,096; FAT32 root chain <= 256 clusters; cluster/record/sector arithmetic checked; FAT chain cycle detection with per-cluster state |
| NTFS | <= 128 `$MFT` records and <= 4 MiB of MFT bytes; record size 256 B..64 KiB; update-sequence count must match fixed 512-byte strides; <= 128 attributes per record; resident value hash only for values <= 64 KiB; all attribute/name/value offsets bounds-checked |
| HFS/HFS+ | Fixed 512-byte volume header / 162-byte MDB; 8 extents per fork; B-tree node size 512 B..32 KiB (header node only); journal info block 40 bytes; all fork extents and logical sizes validated against volume geometry |
| UDF | VRS scan sectors 16..31; anchor at sector 256 then 16; volume descriptor sequence capped at 64 sectors; <= 64 partition maps/partitions and <= 64 unallocated extents; tag checksum/location validated on every descriptor; root FSD/FE/FID parsing best-effort with <= 64 extents, <= 256 KiB directory data, <= 1,024 entries and visited-extent cycle detection; all block/extent arithmetic checked |
| exFAT | Boot sector exactly 512 bytes; FAT scan <= 262,144 clusters; root chain <= 256 clusters and <= 4,096 entries/128 KiB directory data; entry sets <= 18 secondary entries; UTF-16LE names <= 255 units; FAT links/cycles validated with bounded state walk |
| Android LP | Geometry struct 52 bytes; slots <= 16; metadata_max_size <= 16 MiB and 512-byte aligned; metadata tables capped at 4,096 partitions, 65,536 extents, 1,024 groups and 256 block devices; all descriptor offsets/table sizes and slot offsets checked with overflow-safe 64-bit math; v1.0/v1.2 header sizes enforced |

Malformed data always fails closed to `Err`, causing the engine to record a
warning and use its binary comparator instead of emitting a misleading
structured report. Valid-but-truncated bounded scans set `truncated: true` in
the structured value.

## Verification

- Unit tests synthesize minimal RAR4/RAR5 blocks, FAT12/16/32 boot sectors and
  directory entries (including VFAT LFN and FAT chain cycles), NTFS boot/MFT
  records with valid update-sequence fixups, and HFS+/HFS classic headers and
  B-tree header nodes.
- Integration tests cover engine dispatch, equal/different comparisons,
  magic-based detection with `.img`, malformed binary fallback and lazy mode.
- Detection tests cover signatures, extension fallbacks and rejection of
  invalid/lookalike headers.
