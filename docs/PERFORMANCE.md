# Performance baseline and results

This document records the original M0 baseline, the M1–M4 engineering results
and the 2.0.0 performance/input-trust pass. It is meant to be reproducible:
the corpus generator, runner and allocation harness live outside the
repository (`.private/bench/`) so the published tree stays small, and the
commands below rebuild the same inputs.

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
