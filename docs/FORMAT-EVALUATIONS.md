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
