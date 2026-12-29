# Performance baseline and results

This document records the original M0 baseline, the M1–M4 engineering results
and the 2.0.0 performance/input-trust and 2.0.2 allocation/dispatch passes.
It is meant to be reproducible:
the corpus generator, runner and allocation harness live outside the
repository (`.private/bench/`) so the published tree stays small, and the
commands below rebuild the same inputs.

## 2.0.2 chunk greedy anchor and allocation pass (December 2026)

Reworked `diff-engine`'s content-defined chunking after auditing its greedy
anchor assignment and candidate allocation. Byte and token splitting now use
bounded candidate storage, run-verified monotone anchor selection with diagonal
consistency, and gated recursive descent on zero-anchor gaps. The baseline was
recreated from commit `8ada4a0` and run through the same `diff-engine-bench`
binary (`cargo run --release --locked -p diff-engine --bin diff-engine-bench`)
on the same host:

| Case | Before | After | Result |
|---|---:|---:|---|
| byte sparse 512 KiB (`auto`) | 526.44 us | 523.47 us | parity / 1.01x |
| byte dense 64 KiB (`auto`) | 41.64 us | 45.10 us | +3.5 us after overlap gate (within run noise) |
| token periodic 100k (exact budget off) | 2,455.21 us, edit=10,588, truncated | 999.73 us, edit=198, complete | 2.46x faster, minimal edits |
| token sparse 100k (edits every 1k) | 3,317.25 us, edit=200 | 319.24 us, edit=200 | 10.39x faster |
| token dense 100k (unrelated) | 2,661.04 us, edit=200,000 | 406.55 us, edit=200,000 | 6.55x faster |
| token every-17 edits 100k | 3,862.18 us, edit=11,766 | 1,686.50 us, edit=11,766 | 2.29x faster |

Completeness fixes verified separately: 64 KiB random bytes edited every 65
bytes changed from `truncated=true`, edit cost 131,042 to `truncated=false`,
exact edit cost 2,018 (`1,009` byte changes); repeated-token periodic inputs no
longer emit a far-tail single-chunk anchor that discards the rest of the
alignment; inserting 300 tokens into a 50k constant run plus one replacement
now yields the exact edit cost 302; and dense edits finer than chunk boundaries
are recovered through the zero-anchor recursion path.

Allocation changes: the byte splitter uses its whole-input lane pass only up to
1 MiB and switches to bounded 64 KiB blocks above that, so candidate memory no
longer scales with input size; token splitting no longer builds a whole-input
hash vector and uses fixed stack rings/deques for its fallback; duplicate
chunk-hash locations use an inline two-location variant before spilling to a
`Vec`; recursive descent only runs after a cheap chunk-prefix/token overlap
probe (or for small slices), so unrelated dense inputs stop at depth zero.

## 2.0.2 embedded-data compression pass (December 2026)

Recompressed the embedded grammar and helper assets without changing CLI
features, report schema, exit codes or diff semantics:

| Artifact | Before | After | Delta |
|---|---:|---:|---:|
| 23 tree-sitter grammar blobs (`diff-packed-syntax/blobs/*.xz`) | 4,041,078 B (3.85 MiB, zlib) | 2,227,520 B (2.12 MiB, XZ/LZMA2) | -1,813,558 B (-44.9%) |
| Embedded Windows aria2c 1.37.0 (`diff-cli/assets/aria2c.exe.xz`) | 2,065,035 B (1.97 MiB, zstd) | 1,807,432 B (1.72 MiB, XZ/LZMA2 + x86 BCJ) | -257,603 B (-12.5%) |
| All embedded compressed assets | 6,106,113 B (5.82 MiB) | 4,034,952 B (3.85 MiB) | -2,071,161 B (-33.9%) |
| Full Windows x86_64 release binary (`--all-features`) | 53,145,600 B (50.68 MiB) | 51,209,728 B (48.84 MiB) | -1,935,872 B (-3.64%) |

Current minimal (`--no-default-features`) and standard (`syntax-core`) Windows
x86_64 release binaries measure 36,780,032 B (35.08 MiB) and 37,181,440 B
(35.46 MiB). Grammar blobs use the encoder's LZMA2 `preset 9e` with a 4 MiB
dictionary and table-tuned literal context bits (`lc=0, lp=1, pb=2`), keeping
one-time decode memory modest; each language is still decompressed lazily on
first use and cached for the process lifetime. The aria2 asset uses LZMA2 with
the x86 BCJ filter and is verified against the same extracted size and SHA-256
after decoding.

## 2.0.2 allocation and dispatch optimization pass (December 2026)

Measured on the same machine and 13-case synthetic corpus against the saved
2.0.2 release binary (`.private/bench/baseline-2.0.2.exe`) with the unchanged
CLI flags (`--quiet --jobs 4 --max-entries 20000`). The candidate is the
all-features working tree built with `cargo build --release --locked -p
diff-cli --all-features`. Host load varied between runs, so startup-dominated
Office cases vary by a few milliseconds; times below are best observed across
repeated alternating warm-cache runs (6 runs per side, 3 for
`directory-10k`), peak working set is the maximum observed
`PeakWorkingSetSize` from `GetProcessMemoryInfo`, and read bytes come from
`GetProcessIoCounters` (`ReadTransferCount`). All 13 JSON reports are identical
to the baseline after removing `elapsed_ms`, including warnings and
`expanded_bytes`; `--help` output is unchanged (`--version` differs only in its
commit/build stamp for the working tree).

| Case | 2.0.2 ms | Optimized ms | Speedup | 2.0.2 peak MB | Optimized peak MB | Read MB (old/new) | Expanded MB (old/new) |
|---|---:|---:|---:|---:|---:|---:|---:|
| `text-prefix` | 23.5 | 20.9 | 1.12x | 8.5 | 8.2 | 9.6 / 9.6 | 0 / 0 |
| `text-prefix-large` | 57.7 | 55.0 | 1.05x | 8.5 | 8.2 | 93.5 / 93.5 | 0 / 0 |
| `text-insert` | 22.6 | 20.6 | 1.10x | 12.7 | 12.1 | 4.8 / 4.8 | 0 / 0 |
| `json-large` | 36.7 | 32.8 | 1.12x | 16.8 | 16.2 | 6.5 / 6.5 | 0 / 0 |
| `directory-10k` | 444.4 | 414.6 | 1.07x | 20.7 | 21.4 | 0.4 / 0.4 | 0 / 0 |
| `zip-10k` | 54.7 | 46.7 | 1.17x | 39.5 | 37.4 | 3.6 / 3.6 | 0.13 / 0.13 |
| `tar-10k` | 100.2 | 90.4 | 1.11x | 28.2 | 26.4 | 107.8 / 107.8 | 0.06 / 0.06 |
| `pdf-1000` | 37.1 | 29.0 | 1.28x | 21.3 | 20.5 | 0.5 / 0.5 | 0 / 0 |
| `docx-1000` | 17.7 | 18.1 | 0.98x | 8.9 | 8.9 | 0.0 / 0.0 | 0.13 / 0.13 |
| `docx-multipart` | 21.3 | 20.0 | 1.06x | 9.5 | 9.5 | 0.2 / 0.2 | 1.12 / 1.12 |
| `odt-multipart` | 20.7 | 19.1 | 1.08x | 9.1 | 9.1 | 0.1 / 0.1 | 1.41 / 1.41 |
| `pptx-500` | 19.3 | 18.1 | 1.06x | 9.5 | 9.6 | 0.3 / 0.3 | 0.01 / 0.01 |
| `xlsx-100` | 75.9 | 38.3 | 1.98x | 15.0 | 12.1 | 0.3 / 0.3 | 3.16 / 3.16 |

Allocation volume moves much more than RSS because the executable image and
runtime startup dominate peak working set on the short cases. The local
counting-allocator harness (`jobs = 4`, `max_zip_entries = 20000`, same
dependencies for both revisions, fast harness profile) reports:

| Case | 2.0.2 allocations | Optimized allocations | Change | 2.0.2 allocated MB | Optimized allocated MB | Change |
|---|---:|---:|---:|---:|---:|---:|
| `text-prefix` | 671 | 523 | -22% | 2.1 | 0.7 | -67% |
| `text-prefix-large` | 671 | 523 | -22% | 2.1 | 0.7 | -67% |
| `text-insert` | 230 | 56 | -76% | 4.7 | 4.7 | +0% |
| `json-large` | 296 | 128 | -57% | 10.4 | 10.4 | +0% |
| `directory-10k` | 535,584 | 125,383 | -77% | 54.6 | 37.0 | -32% |
| `zip-10k` | 213,040 | 141,030 | -34% | 54.0 | 33.8 | -37% |
| `tar-10k` | 164,426 | 92,418 | -44% | 38.5 | 18.4 | -52% |
| `pdf-1000` | 204,892 | 163,969 | -20% | 34.4 | 27.0 | -22% |
| `docx-1000` | 11,260 | 10,232 | -9% | 5.4 | 2.2 | -59% |
| `docx-multipart` | 66,302 | 62,417 | -6% | 77.6 | 8.7 | -89% |
| `odt-multipart` | 19,586 | 15,146 | -23% | 60.4 | 5.8 | -90% |
| `pptx-500` | 46,698 | 35,189 | -25% | 111.9 | 4.4 | -96% |
| `xlsx-100` | 1,040,456 | 11,751 | -99% | 92.9 | 17.1 | -82% |

What moved the numbers:

- **Dispatch and scheduling**: worker pools are created lazily, cached by
  worker count, and installed only around real fan-out (`parallel::join`,
  `parallel::run`, `par_iter`). Single-file text/JSON comparisons that never
  fan out no longer start rayon threads, while `--jobs 1` and lazy mode stay
  sequential. `InflightGate` uses an optimistic atomic CAS fast path and a
  waiter-aware condvar slow path instead of locking the mutex on every acquire;
  chunk/archive batching and the shared expanded-bytes budget are unchanged.
- **Detection and directory walking**: `detect_bytes` borrows lowercase and
  extension hints instead of allocating per file, reads only the metadata-sized
  header up to the detection window, and checks cheap magic prefixes before
  validators that format error strings (NTFS/FAT/exFAT/UDF/FITS/MAT/Android LP,
  .NET PE, native executables). RocksDB protected-content detection is skipped
  unless the SSTable tail magic matched. Small directory files are read through
  4096-byte stack buffers with `read_up_to`; byte-identical files with matching
  names are detected once; filenames and entry keys are borrowed,
  `DirEntry::into_path` avoids a path clone, directory state is one
  `BTreeMap<bool>`, and archive path normalization allocates once.
- **Archive and Office packaging**: streaming archive entries borrow names,
  store nodes by index instead of cloning keys into a map, and preallocate the
  result vector. `Package` opens entries through the raw ZIP index to collect
  names, preserves open-time errors for encrypted/unsupported entries, and
  reads/hashes ordinary Stored/Deflated entries with one reusable raw-deflate
  state, reusable 64 KiB buffer and CRC-32 verification; other methods,
  encryption or validation failures fall back to the `zip` reader. The
  declared-size charge path reads only raw metadata.
- **Workbooks**: `CellGrid` stores cell text once in a string arena with flat
  spans, and formulas use a flat grid; per-cell `String`/`Vec` clones are gone.
  Style/formula-free XLSX worksheets parse worksheet XML directly into
  `CellGrid` (shared/inline strings, rich text, numbers and booleans), skipping
  calamine's dense `Range`; shared-string cells reference one workbook table,
  and styles, formulas, dates, errors, unknown entities/escapes and unknown
  types fall back to calamine unchanged. Row/column/fingerprint signatures are
  compact 128-bit digests with cached shared-string digests instead of
  materializing full row strings, and direct parsing tracks implicit row/cell
  positions plus bounded text/cell budgets. Formula XML is parsed only when
  formulas are compared (or during the rare rename reparse when both sheets are
  added and removed), equal matched cells are rejected before allocating
  `CellChange`s, ignored columns become a `BTreeSet<u32>`, cell origins and
  addresses are preserved, LCS tables are flat and trim equal prefixes, and
  XLSX metadata parses cell references from borrowed attribute text and skips
  conditional-format scans when no rule is present.
- **PDF and document parsing**: page geometry uses a fixed struct instead of a
  per-page `BTreeMap`, stable-ID font metadata is cached, font/XObject maps and
  inherited page chains borrow parser names, space-separated operands use a
  stack array, text blocks reuse their allocation, `normalize_text` trims in
  place, and PDF/DOCX/PPTX alignment uses flat LCS tables with common-prefix
  trimming. PDF page extraction runs across the scoped worker pool with a
  bounded four-page decompression throttle, preserving page/block order and
  the sequential path for `--jobs 1`/lazy mode; lopdf's own rayon feature is
  disabled so `--jobs` remains authoritative. Attribute matching no longer
  builds `format!(":{local}")`.
- **Large text streaming**: the 256 KiB scan/suffix/line-count buffers are
  allocated once per comparison and reused across the window scan and
  boundary lookups instead of allocating fresh buffers for each helper.

Trade-offs and limits:

- `text-insert` and `json-large` allocate the same cumulative MB as 2.0.2 even
  though their allocation counts drop sharply; their remaining memory is the
  decoded input/diff structures, not repeated small allocations.
- `directory-10k` peak working set is effectively flat (the +0.7 MB is
  run-to-run variation on a ~21 MB process); the win is 77% fewer allocations
  and 32% fewer cumulative allocated MB while preserving the same 0.4 MB read
  volume and report.
- Multi-part Office cumulative allocation volume falls by up to 96% while
  wall time is startup-dominated (0.99-1.06x). The larger wall-time wins are
  in XLSX (`1.98x`), PDF (`1.28x`) and ZIP (`1.17x`), where per-cell or
  per-entry parsing/allocation was a larger share of the run. PDF peak working
  set varies within sampling noise (21.3 vs 20.5 MB).
- Reports, warnings, expanded-byte accounting and exit behavior are unchanged;
  the fast ZIP path only handles ordinary Stored/Deflated entries and validates
  exact size and CRC-32 before returning.

Reproduce the 2.0.2 pass with the saved baseline binary and the all-features
candidate:

```powershell
cargo build --release --locked -p diff-cli --all-features
powershell -File .private/bench/run_bench.ps1 `
  -Exe .private/bench/baseline-2.0.2.exe -Label baseline-2.0.2
powershell -File .private/bench/run_bench.ps1 `
  -Exe target/release/diff-everything.exe -Label candidate-2.0.2-perf
```

The counting allocator harness is under `.private/bench/alloc_harness/` (and
`.private/bench/alloc_harness_baseline/` against commit `4d49b9a`). Compare
report JSON after stripping `elapsed_ms` to confirm semantic equality.

## 2.0.0 performance and input-trust pass (December 2026)

Measured on the same machine and corpus as the 1.2.x baseline. The baseline is
the saved all-features binary built from tag `v2.0.0-indev1222`
(`.private/bench/baseline-2.0.1222.exe`); the candidate is the all-features
working tree built with `cargo build --release --locked -p diff-cli
--all-features`. CLI flags are unchanged (`--quiet --jobs 4 --max-entries
20000`). Times and peak RSS are the best observed across repeated best-of-five
harness runs; startup-dominated Office cases vary by several milliseconds and
a few MB of peak RSS between runs.

| Case | Baseline ms | Candidate ms | Time vs baseline | Baseline peak MB | Candidate peak MB | Peak vs baseline | Read MB (old/new) | Expanded MB (old/new) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `text-prefix` | 79.6 | 47.9 | 60% | 37.0 | 8.7 | 24% | 9.1 / 23.0 | 0 / 0 |
| `text-prefix-large` | 315.0 | 139.7 | 44% | 291.9 | 8.9 | 3% | 93.1 / 232.9 | 0 / 0 |
| `text-insert` | 51.9 | 43.6 | 84% | 21.6 | 4.0 | 19% | 4.6 / 4.6 | 0 / 0 |
| `json-large` | 228.0 | 66.9 | 29% | 109.4 | 16.3 | 15% | 6.3 / 6.3 | 0 / 0 |
| `directory-10k` | 4070.3 | 894.8 | 22% | 20.7 | 21.0 | 101% | 0.8 / 0.4 | 0 / 0 |
| `zip-10k` | 271.7 | 95.0 | 35% | 37.9 | 33.2 | 88% | 3.6 / 3.6 | 164 / 0.13 |
| `tar-10k` | 237.0 | 186.8 | 79% | 154.9 | 25.1 | 16% | 97.7 / 107.8 | 80.09 / 0.06 |
| `pdf-1000` | 61.2 | 61.6 | 101% | 16.3 | 18.8 | 115% | 0.5 / 0.5 | 0 / 0 |
| `docx-1000` | 34.9 | 34.2 | 98% | 3.7 | 4.0 | 108% | 0 / 0 | 0 / 0.13 |
| `docx-multipart` | 36.1 | 46.3 | 128% | 4.0 | 3.9 | 98% | 0.2 / 0.2 | 0 / 1.12 |
| `odt-multipart` | 37.8 | 42.3 | 112% | 8.6 | 9.8 | 114% | 0.1 / 0.1 | 0 / 1.41 |
| `pptx-500` | 33.8 | 36.2 | 107% | 4.0 | 3.9 | 98% | 0.3 / 0.3 | 0 / 0.01 |
| `xlsx-100` | 139.5 | 140.0 | 100% | 15.6 | 15.3 | 98% | 0.3 / 0.3 | 0 / 3.16 |

Selected real-world inputs (same flags except where noted, sequential runs):

| Input | Baseline ms | Candidate ms | Time vs baseline | Baseline peak MB | Candidate peak MB | Peak vs baseline |
|---|---:|---:|---:|---:|---:|---:|
| JAR 31k entries, default 2k entries cap (`26.2.jar`/`26.3.jar`) | 13293 | 751 | 6% | 266.7 | 111.3 | 42% |
| JAR full 30k entries cap (`--max-entries 30000`) | 18433 | 2775 | 15% | 314.6 | 174.0 | 55% |
| Weixin APK (`--max-file-bytes 400000000 --max-expanded-bytes 2000000000 --max-entries 30000`) | 11023 | 5492 | 50% | 938.9 | 169.4 | 18% |

What moved the numbers:

- **Text line diff**: large modified middles now use a proper Patience anchor
  pass (LIS over lines unique on both sides) instead of a Myers pass over
  every unique line. The `MANIFEST.MF`/`MOJANGCS.SF` comparison in the JAR
  dropped from about 13 s to under 1 s. Large plain text files above 8 MiB
  compare through a bounded UTF-8 window: chunked validation, exact line
  counts, common prefix/suffix alignment and byte-ratio scan, materializing
  only the changed middle plus context (capped at 4 MiB per side).
- **Archives**: large top-level ZIP/APK/JAR files use file-backed random
  access instead of loading both archives; raw-equal compressed entries are
  skipped only when method, compressed size and uncompressed size match and
  the entry is unencrypted. Large plain TAR files use a seek-readable catalog
  and a 512 KiB read cache over on-demand entry ranges instead of holding both
  archives in memory. Equal ZIP/TAR entries no longer charge `expanded_bytes`.
- **Files and directories**: `compare_files` reads each file once (bounded
  loop, exact capacity hint) and detects from the bytes already read; small
  directory entries use a single open/read per side without extra metadata or
  header-open syscalls; structured/ARSC left/right parses run via
  `rayon::join`; structured array diffs skip equal subranges. Directory
  left/right walks run in parallel and entry chunks are larger.
- **ZIP decoding**: Stored/Deflate entries are decoded directly with size and
  CRC-32 validation, falling back to the `zip` reader for other methods,
  encryption or validation failures. File-backed ZIPs use positional reads,
  open left/right in parallel, and load compatible changed-entry batches in
  parallel only when the shared expanded-bytes budget pre-check proves all
  charges fit.
- **Structured formats**: similarity tokens are built once per array element
  and borrow strings from the value tree instead of allocating per pair;
  object diffs merge sorted maps without a key set; disjoint-fingerprint
  arrays take a linear Replace path; large Myers runs carry a 100 ms deadline
  and truncation stops traversal early. Android binary XML parsing borrows
  pool strings and decodes UTF-16 directly. Executable exports sort compact
  records before materializing JSON values, section/segment hashing uses a
  fast 64-bit digest (same 16-hex field format), and left/right executable
  and 7z parses run in parallel.
- **Large JSON arrays**: valid top-level JSON arrays with at least 1k
  elements and only a sparse set of changed raw elements are scanned in
  place; syntax is checked with a zero-allocation serde visitor, raw duplicate
  checks only track changed-value hashes, and only differing elements are
  parsed into `Value`s for the normal recursive diff. Length changes, large
  edit counts, duplicate/moved changed values and JSON5/invalid inputs fall
  back to the full tree parser. `json-large` drops from 175.6 ms / 108.5 MB
  to 66.9 ms / 16.3 MB, with a byte-for-byte identical JSON report.
- **Input trust fixes found in the audit**: PDF page count (10,000) and
  operand array nesting (32) caps; RTF group nesting (4,096) and MIME part
  count (10,000) caps; pickle conversion depth (256) and YAML document count
  (10,000) caps; CAB entry cap enforced while collecting names; image headers
  over 64,000,000 pixels or 65,535 per side fall back to binary comparison;
  existing squashfs/unzip/CBOR/MessagePack/WOFF/ORC/serialization guards kept
  and covered by tests.

Honest trade-offs and remaining gaps:

- The bounded text window trades extra sequential reads (93.1 MB -> 232.9 MB
  for the 49 MB pair) for the 97% peak-memory reduction.
- Plain TAR is now faster (186.8 ms vs 237.0 ms) with 16% of baseline peak
  memory; the file-backed cache still reads slightly more bytes (97.7 MB ->
  107.8 MB) to avoid retaining the archives. The 10k ZIP case was already
  low-memory in the baseline (37.9 MB -> 33.2 MB).
- JSON arrays with insertions/deletions, many changed elements or ambiguous
  duplicate/moved changed values still fall back to full `serde_json::Value`
  trees, so their memory remains proportional to the parsed document.
  PDF/Office timings are dominated by process startup/parsing noise and are
  effectively at parity (single-part Office values vary by several ms and a
  few MB between runs).
- Executable section/segment/code `digest` fields stay 16-hex strings but are
  now produced by a fast 64-bit hash instead of the previous byte-at-a-time
  FNV-1a; the actual digest values therefore differ from earlier releases.
- The text window falls back to the full-read path for invalid UTF-8,
  normalization options, or changed middles above 4 MiB per side, so those
  cases still scale with file size.

## Lazy mode (`--lazy` / `-lazy`)

Lazy mode targets minimum live memory and initialization while keeping reports
and exit codes identical to the default mode. Rust links all format parsers
into the executable, so "lazy" here means avoiding runtime initialization and
allocations for modules the inputs do not need, not dynamic library loading:
only the parser selected for the detected kind is invoked, plain line diffs do
not query tree-sitter grammars, ProGuard/R8 mappings are loaded only when a DEX
entry is actually compared, packer sampling in the CLI is bounded to 8 MiB,
and the default lazy run uses one worker (`--jobs 1`) so no rayon pool is
created for single-file comparisons. Module-level side joins and DEX
decompilation iterators also run sequentially in that scope. Explicit
`--jobs N` still enables parallel container work while keeping the streaming
file paths.

Measured on the same machine with the all-features release binary
(`2.0.0-indev1222-fastup`), `--max-entries 20000`, best wall time and peak
working set over three runs. Default runs used `--jobs 4`; lazy runs used
`--lazy` without an explicit `--jobs` (so one worker). Binary cases are two
synthetic 48 MiB files with four byte edits (`binary-48mb-diff`) and an
identical pair (`binary-48mb-equal`).

| Case | Default ms | Lazy ms | Default peak MB | Lazy peak MB | Peak change |
|---|---:|---:|---:|---:|---:|
| `binary-48mb-diff` | 123.2 | 153.4 | 104.3 | 8.2 | -92% |
| `binary-48mb-equal` | 96.8 | 63.1 | 104.3 | 7.8 | -93% |
| `text-prefix-large` | 154.3 | 175.7 | 8.8 | 8.4 | -5% |
| `json-large` | 84.8 | 79.8 | 14.6 | 16.5 | +13% (noise) |
| `directory-10k` | 1027.9 | 2709.0 | 21.1 | 20.5 | -3% |
| `zip-10k` | 106.7 | 344.5 | 35.6 | 32.6 | -8% |
| `tar-10k` | 185.9 | 233.6 | 26.2 | 24.8 | -5% |
| `pdf-1000` | 61.1 | 92.2 | 19.4 | 17.7 | -9% |

What lazy mode changes:

- **Files**: equal files are confirmed with fixed 64 KiB streaming buffers
  before either side is materialized; `Binary`/`Unknown`/`Office` inputs use a
  file-backed 16-byte-row binary diff through two 64 KiB readers; UTF-8 text
  pairs above 1 MiB use the bounded text window regardless of extension; and
  audio/video/PDF-OCR path-based comparators run before loading file bytes.
  Metadata/length races fall back to the bounded full-read path.
- **Archives**: top-level ZIP/APK/JAR and plain TAR inputs use the file-backed
  catalog/entry readers at any size, not only above the default 8 MiB
  threshold.
- **Runtime setup**: the parser registry is a static slice (no one-time `Vec`
  allocation), syntax grammars are only queried when the mode needs them,
  lazy mode defers eager mapping validation until a DEX comparison, and the
  bounded packer detector avoids pulling large executables into memory for
  section-name evidence.
- **Trade-offs**: reports stay identical (covered by a CLI test comparing JSON
  reports after removing `elapsed_ms` across text, JSON, binary, ZIP, TAR,
  audio, image, PDF, DOCX, PPTX, XLSX, SQLite and APK fixtures), but lazy mode is intentionally
  sequential by default. Metadata/report-bound containers see only modest
  memory savings (about 3-9%) and run slower: `directory-10k` 1.03 s -> 2.71 s
  and `zip-10k` 107 ms -> 345 ms. Pass `--lazy --jobs 4` (or another value) to
  keep parallel container throughput; the streaming single-file memory savings
  remain. `json-large` is parser-bound and its small peak-memory difference is
  run-to-run noise. Building the binary still links every compiled format
  module; lazy mode avoids invoking and allocating their state unless needed.

Reproduce the 2.0.0 pass with the saved baseline binary and the all-features
candidate:

```powershell
cargo build --release --locked -p diff-cli --all-features
powershell -File .private/bench/run_bench.ps1 `
  -Exe .private/bench/baseline-2.0.1222.exe -Label baseline-2.0.1222
powershell -File .private/bench/run_bench.ps1 `
  -Exe target/release/diff-everything.exe -Label candidate-2.0.1222
```

The saved CSVs from this pass are under `.private/bench/results/`.

## Built-in official benchmark (`--bench`)

`diff-everything --bench` runs the same 13-case synthetic corpus used by the
official harness without requiring Python or PowerShell:

- It uses `.private/bench/corpus` when run from the repository checkout and
  every official pair is present, or `DIFF_EVERYTHING_BENCH_CORPUS` when set.
  Otherwise it generates the deterministic corpus (text pairs, 50k-record JSON,
  10k-file directory, 10k-entry ZIP/TAR, 1000-page PDF, office documents,
  multipart DOCX/ODT, PPTX and XLSX) into a temporary directory.
- Each case runs one warmup and five measured CLI subprocesses with the
  official flags (`--quiet --jobs 4 --max-entries 20000`); the table reports
  the best wall time in milliseconds and the JSON report `expanded_bytes` (MiB).
- Results are printed to stdout and can be written to a file with `--output`.

## Environment

| Item | Value |
|---|---|
| OS | Windows 11 Pro for Workstations (10.0.26300) |
| CPU | Intel Core i9-13900H, 14 cores / 20 logical processors |
| Memory | 96 GiB |
| Toolchain | rustc/cargo 1.100.1 |
| Binary | `cargo build --release` |
| Baseline | `1.2.0 (Toyger)`, commit `959cf7c` |
| Candidate | 1.2.23 working tree |
| CLI | `--quiet --jobs 4 --max-entries 20000` |

Wall time is the best of five warm-cache runs. Peak working set is sampled
every 5 ms while the process runs. Read bytes come from
`GetProcessIoCounters` (`ReadTransferCount`) on the measured run; expanded
bytes are the JSON report's `expanded_bytes`. The baseline executable was the
published 1.2.0 release binary; the candidate was rebuilt from this tree.

## Synthetic corpus

| Case | Shape |
|---|---|
| `text-prefix` | 200k lines (~4.8 MB), last 10 lines changed |
| `text-prefix-large` | 2M lines (~49 MB), last 10 lines changed |
| `text-insert` | 100k lines, one line inserted in the middle |
| `json-large` | 50k records (~3.3 MB), one field and one array tail changed |
| `directory-10k` | 10k small files, 10 changed, 100 renamed |
| `zip-10k` | 10k deflated entries, 82 MB unpacked, 10 changed |
| `tar-10k` | 10k uncompressed entries, 42 MB payload, 10 changed |
| `pdf-1000` | 1000 pages, one changed page |
| `docx-1000` | 1000 paragraphs in one document part |
| `docx-multipart` | 2000 paragraphs + 80 header/footer parts + 160 media entries |
| `odt-multipart` | 2000 paragraphs + 200 `Pictures/` entries |
| `pptx-500` | 500 slides, one changed |
| `xlsx-100` | 100 sheets × 30 × 10 cells, one cell changed |

The corpus generator uses only the Python standard library (ZIP/TAR/XML for
Office and archives, hand-written PDF objects), so it does not depend on
Office or a PDF toolchain.

## Results

| Case | 1.2.0 ms | 1.2.23 ms | Speedup | 1.2.0 peak MB | 1.2.23 peak MB | Δ memory | Read MB (old/new) | Expanded MB (old/new) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `text-prefix` | 83.3 | 28.3 | 2.94× | 55.8 | 4.2 | −92% | 9.1 / 9.1 | 0 / 0 |
| `text-prefix-large` | 1390.9 | 169.7 | 8.20× | 548.3 | 291.0 | −47% | 93.1 / 93.1 | 0 / 0 |
| `text-insert` | 42.3 | 19.0 | 2.23× | 37.8 | 4.1 | −89% | 4.6 / 4.6 | 0 / 0 |
| `json-large` | 177.3 | 115.7 | 1.53× | 123.3 | 108.6 | −12% | 6.3 / 6.3 | 0 / 0 |
| `directory-10k` | 1720.6 | 1775.3 | 0.97× | 18.9 | 19.4 | +3% | 0.8 / 0.8 | 0 / 0 |
| `zip-10k` | 226.0 | 145.4 | 1.55× | 334.8 | 37.6 | −89% | 3.6 / 3.6 | 164 / 164 |
| `tar-10k` | 177.4 | 131.2 | 1.35× | 295.6 | 153.1 | −48% | 97.7 / 97.7 | 80.1 / 80.1 |
| `pdf-1000` | 248.1 | 29.9 | 8.30× | 15.3 | 19.5 | +27% | 0.5 / 0.5 | 0 / 0 |
| `docx-1000` | 11.6 | 17.8 | 0.65× | 3.8 | 3.7 | −3% | 0 / 0 | 0 / 0.13 |
| `docx-multipart` | 55.9 | 14.7 | 3.80× | 9.1 | 4.1 | −55% | 0.2 / 0.2 | 0 / 1.12 |
| `odt-multipart` | 48.4 | 13.2 | 3.67× | 9.3 | 4.3 | −54% | 0.1 / 0.1 | 0 / 1.41 |
| `pptx-500` | 29.8 | 13.7 | 2.18× | 9.1 | 3.6 | −60% | 0.3 / 0.3 | 0 / 0.01 |
| `xlsx-100` | 96.2 | 72.4 | 1.33× | 14.6 | 15.2 | +4% | 0.3 / 0.3 | 0 / 3.16 |

Office `expanded_bytes` now includes decompressed document parts and media,
which the 1.2.0 baseline did not charge. Read bytes count OS-level file reads,
while expanded bytes count the shared comparison budget.

Representative real fixtures (best of five):

| Fixture | 1.2.0 ms | 1.2.23 ms | 1.2.0 peak MB | 1.2.23 peak MB |
|---|---:|---:|---:|---:|
| APK (`native-old`/`native-new`) | 18.3 | 16.5 | 4.6 | 4.6 |
| PDF (`old`/`new`) | 37.3 | 24.9 | 13.9 | 15.4 |
| DOCX (`old`/`new`) | 11.6 | 13.8 | 4.5 | 3.6 |
| XLSX (`workbook/old`/`new`) | 23.3 | 14.8 | 4.3 | 4.6 |
| ZIP (`zip/old`/`new`) | 14.7 | 11.5 | 4.2 | 4.1 |

## Allocation metrics

Allocation counts come from a local `#[global_allocator]` harness that calls
`DiffEngine::compare` directly with `jobs = 4` and `max_zip_entries = 20000`.
It counts every allocation/reallocation and the cumulative bytes requested;
this is allocation volume, not peak RSS. The harness is in
`.private/bench/alloc_harness/` and is built against either the current tree or
a detached `959cf7c` worktree for the baseline.

| Case | 1.2.0 allocations | 1.2.23 allocations | 1.2.0 allocated MB | 1.2.23 allocated MB |
|---|---:|---:|---:|---:|
| `text-prefix-large` | 4,000,584 | 471 | 1300.7 | 477.1 |
| `json-large` | 2,230,095 | 925,216 | 147.2 | 101.0 |
| `pdf-1000` | 484,805 | 149,747 | 132.0 | 30.9 |
| `docx-multipart` | 912,515 | 66,591 | 229.9 | 79.5 |
| `odt-multipart` | 366,437 | 19,643 | 157.4 | 61.0 |
| `zip-10k` | 481,843 | 522,576 | 1729.3 | 1749.2 |
| `tar-10k` | 358,125 | 240,866 | 586.7 | 375.0 |
| `directory-10k` | 401,977 | 405,856 | 52.6 | 55.1 |

ZIP allocates slightly more small objects in the streaming path, but holds far
less live memory (peak RSS −89%). TAR allocates 1.5× fewer objects and 36%
fewer cumulative bytes while cutting peak RSS by 48%.

## M1 acceptance

The previous candidate used the original one-part DOCX benchmark and only
avoided repeated document loads. It measured PDF 1.85× and DOCX 1.05×, missing
the M1 targets. This round removes the remaining duplicate PDF content-stream
decode and adds realistic multipart Office corpora:

- PDF: text extraction and positioned blocks now share one decoded
  `Content` stream per page. **8.30×** on the 1000-page corpus (target ≥2×).
- DOCX: **3.80×** on the 2000-paragraph / 80-part / 160-media corpus
  (target ≥1.5×). The single-part 1000-paragraph file is at parity because it
  is only 3 KB and process startup dominates.
- ODT: **3.67×** on the 2000-paragraph / 200-media corpus (target ≥1.5×).
- PPTX: **2.18×**, XLSX: **1.33×**.

## M4 streaming coverage

- ZIP: central-directory scan once, on-demand payloads, 32 MiB changed-pair
  batches. Peak RSS −89% on 10k entries / 82 MB unpacked.
- Uncompressed TAR: header catalog stores byte ranges; payloads are sliced on
  demand. Compressed TAR streams still use the materialising reader because
  seeking inside gzip/bzip2/xz/zstd/lz4 is not generally possible.
- CPIO (newc/crc) and AR/DEB: byte-range catalogs with on-demand slices.
- 7z, RPM, CAB, ISO and XAR still materialise entries; their readers are
  random-access/decoder-specific and remain future work.
- Office/OpenDocument `Package` hashes media through one reused 64 KiB buffer
  (`Package::hash_entry`) instead of allocating a `Vec` per media part.

## What changed

- **PDF**: one `lopdf::Document` per side supplies text, positioned blocks,
  metadata and page geometry; the page content stream is decoded once and
  reused for both text and blocks; left and right parse with `rayon::join`.
- **Office/OpenDocument**: a shared `Package` keeps one open ZIP per side for
  DOCX/PPTX/ODT/ODP and XLSX metadata. Media hashing streams through a reused
  buffer. Left/right parsing runs in parallel.
- **Text**: common line prefix/suffix trimming, patience mode for large
  middles, early hunk stopping, a word-highlight threshold, and no full-text
  normalization copy when whitespace/case options are off.
- **Structured data**: equal subtrees short-circuit; array edges are trimmed;
  large arrays align on stable 128-bit content fingerprints instead of
  serialising every value.
- **Archives**: ZIP/TAR/CPIO/AR scan only metadata and read payloads on demand;
  changed ZIP pairs are materialised in bounded batches.
- **Intelligence**: directories and archives pair unmatched files by
  `(size, SHA-256)` as `renamed_from`; CSV/TSV infer a unique implicit key when
  no `--key` is given; worksheets detect moved rows/columns and normalise
  formula signatures.

## Resource-safety hardening

The post-review hardening pass closes the resource-safety gaps found around
the 1.2.23 engine:

- **Recursive in-flight gate**: container comparisons release their read
  permit before expanding nested entries. Leaf reads stay gated; a parent
  archive can no longer wait for children that need capacity the parent holds.
  Expanded entries remain charged to `ResourceBudget`.
- **Office ZIP budget**: `Package` now has a per-entry bound and the shared
  `ResourceBudget`. DOCX/PPTX/ODT/ODP part reads and media hashing are charged;
  exceeding the budget returns a truncated document node instead of falling
  back to an unbudgeted text extractor. XLSX metadata, worksheet preflight and
  declared shared strings are charged before Calamine parses them.
- **Sparse XLSX ranges**: the worksheet XML scan records the actual used-cell
  bounding box during metadata parsing. A sheet at `A1` plus `XFD1048576` is
  skipped before Calamine's dense `Range` allocation, and the report is marked
  `Truncated` via `WorkbookDiff.input_truncated`.
- **Global workbook cell cap**: `max_workbook_cells` is now one shared budget
  across all sheets instead of a fresh cap per sheet.
- **7z completeness**: entry counting uses a `seen_entries` counter (oversized
  entries included) and calls `ctx.omit()` at the cap.
- **Directory consistency**: `DirectoryDiff.truncated` now receives the merged
  comparison/scan truncation flag.
- **CSV/DOCX table input caps**: CSV parsing stops at a bounded input-row cap
  and marks `TableDiff.input_truncated`; DOCX tables stop retaining rows at the
  table limit and propagate the existing document truncation flag.

## Known trade-offs

- Directory comparisons pay a small cost (within run-to-run noise, about 0–6%)
  for hashing only unmatched entries. This removes add+remove noise for renames
  and moves.
- The single-pass PDF reader keeps one document alive while deriving text,
  blocks and metadata, which can raise peak RSS slightly on small PDFs while
  cutting parse time by an order of magnitude.
- `docx-1000` and the small real fixtures are dominated by process startup and
  cache effects; the single-part DOCX case is effectively at parity.
- ZIP changed entries are read twice when their sizes collide: once to detect
  inequality and once for the detailed diff. Memory stays bounded by the batch
  budget; archives with very few changes benefit most.
- Text memory is still proportional to input size because decoded strings and
  line indexes are retained for the report. The large-text case now avoids a
  second full normalization copy.
- Uncompressed TAR catalogs still scan the whole archive once to find headers;
  streaming reduces retained payload memory, not the initial header-scan I/O.

## Reproduce

```powershell
python .private/bench/generate_corpus.py
powershell -File .private/bench/run_bench.ps1 `
  -Exe .private/bench/baseline-1.2.0.exe -Label baseline-1.2.0
powershell -File .private/bench/run_bench.ps1 `
  -Exe target/release/diff-everything.exe -Label candidate
```

The runner prints a CSV under `.private/bench/results/` with `ms`, `peak_mb`,
`read_mb`, `write_mb` and `expanded_mb`. Allocation counts are produced by the
local harness described above. On another machine, absolute times will differ;
compare the same-case ratio, read/expanded bytes and memory direction.
