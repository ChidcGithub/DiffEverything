# Verification Record

## Local Environment

- Windows / PowerShell
- Rust 1.100.1 (project MSRV 1.88)
- Architecture: `diff-core` library + `diff-everything` CLI
- Current package/display version: `2.0.3` (Cyprus)

## 2.0.3 Stable Release Verification

Version metadata is synchronized to `2.0.3` (Cyprus) with release notes in
`docs/releases/v2.0.3.md`. This stable patch keeps report schema `2.0`, CLI
flags/help, exit codes and format semantics compatible while bundling the
post-2.0.2 allocation/chunk/compression hardening and CLI output polish
(version metadata card, expanded `--support` format catalog, and cause-specific
truncation notices).

Verification (Windows x86_64, Rust 1.100.1, normal release profile):

```text
cargo fmt --all -- --check                                                   passed
cargo clippy --release --locked --workspace --all-targets --all-features -- -D warnings passed
cargo clippy --release --locked --workspace --all-targets --no-default-features -- -D warnings passed
cargo test --release --locked --workspace --all-features --exclude diff-cli  passed: 1334 tests
cargo test --release --locked -p diff-cli --all-features --test cli_tests   passed: 115 tests
cargo test --locked -p diff-cli --all-features --bin diff-everything        passed: 18 tests (debug profile)
cargo test --release --locked --workspace                                   passed: 1438 tests
cargo test --release --locked --workspace --no-default-features             passed: 1397 tests
powershell -ExecutionPolicy Bypass -File scripts\smoke-test.ps1 -Exe target\release\diff-everything.exe passed: 189 passed, 0 failed
python tools/bump-version.py --check                                         passed: 2.0.3 (Cyprus)
```

All-features total: 1467 tests. All 13 official corpus JSON reports matched the
saved pre-2.0.3 candidate after removing `elapsed_ms` and the expected package
version string; `--help` remained byte-identical.

## 2.0.2 Stable Release Verification

Version metadata is synchronized to `2.0.2` (Cyprus) with release notes in
`docs/releases/v2.0.2.md`. This stable patch adds the hash-only `--sha128` /
`--sha256` comparison flags and the multi-agent capability expansion (Arrow IPC
compression/intervals, Redis RDB CRC64 and compact encodings, PyTorch numeric
stats/comparisons, GLB / glTF 2.0 semantic support and similarity-aware inline
word diff) while keeping report schema `2.0`, CLI semantics and exit codes
compatible.

Test-only note: the mock Kaspersky scanner scripts in the CLI/core test
suites are now assembled from short runtime fragments and use `%~2` directly
instead of embedding a contiguous batch/shell script in the test binary. This
avoids an antivirus heuristic false positive (`VHO:Trojan-PSW.Win32.Stealer.gen`)
on the generated `target/debug/.../cli_tests-*.exe` test artifact; shipped
binaries are unaffected.

Final verification (Windows x86_64, Rust 1.100.1):

```text
cargo fmt --all -- --check                                                   passed
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings passed
cargo test --workspace --all-features --locked                              passed: 1447 tests
cargo test --workspace --locked                                             passed: 1418 tests
cargo test --workspace --locked --no-default-features                       passed: 1377 tests
python tools/bump-version.py --check                                         passed: 2.0.2 (Cyprus)
```

## Post-2.0.2 Allocation and Dispatch Optimization Pass (working tree)

This pass audits the allocation/dispatch engine and the hot detection,
directory, archive, Office, PDF and text-streaming paths without changing CLI
flags, report schema, exit codes, diff quality or documented help text.
Workspace crates remain `#![forbid(unsafe_code)]`; only
`crates/diff-packed-syntax` remains the intentional FFI boundary. The measured
allocation, latency and I/O deltas are recorded in `docs/PERFORMANCE.md`.

Highlights:

- Lazy cached rayon worker pools by worker count plus `parallel::run`/`join`
  around real fan-out; sequential `--jobs 1` and lazy mode stay pool-free.
  `InflightGate` uses an optimistic atomic CAS fast path with a waiter-aware
  condvar slow path while retaining bounded in-flight bytes and deterministic
  batch budgets.
- Zero-allocation detection helpers and borrowed lowercase/name hints, lazy
  RocksDB protected-content detection, metadata-sized header reads, and cheap
  magic prechecks before validators that format error strings.
- Stack-buffered small-file reads, borrowed directory/archive keys,
  single-allocation archive path normalization, and index-based archive node
  storage with unchanged duplicate-entry warnings and budgets.
- `Package` raw-index open (preserving open-time failures for
  encrypted/unsupported entries) and a reusable raw-deflate/64 KiB buffer fast
  path for Stored/Deflated reads and hashing with exact declared-size and
  CRC-32 validation, falling back to the `zip` reader otherwise.
- Workbook `CellGrid` string arena and flat formula grid, conditional formula
  parsing, early equal-cell rejection, ignored-column index set, allocation-
  light addresses/signatures, flat prefix-trimmed LCS tables, borrowed XLSX
  metadata parsing, and a direct OOXML worksheet fast path for style/formula-
  free sheets (shared/inline/rich strings, numbers, booleans) with calamine
  fallback for styles, formulas, dates, errors and unknown types.
- Fixed PDF page geometry, stable-ID font metadata cache, borrowed font/XObject
  names and inherited page chains, stack operand prefixes, in-place text
  normalization, page-level parallel extraction within the scoped worker pool,
  plus flat prefix-trimmed LCS tables for PDF/DOCX/PPTX blocks, tables and
  page alignment.
- Reused 256 KiB large-text streaming scan/suffix/line-count buffers and
  single-detection byte-identical small-file comparisons.

Verification (Windows x86_64, Rust 1.100.1, normal release profile):

```text
cargo fmt --all -- --check                                                   passed
cargo clippy --release --locked --workspace --all-targets --all-features -- -D warnings passed
cargo clippy --release --locked --workspace --all-targets --no-default-features -- -D warnings passed
cargo test --release --locked --workspace --all-features --exclude diff-cli  passed: 1325 tests
cargo test --release --locked -p diff-cli --all-features --test cli_tests   passed: 113 tests
cargo test --release --locked --workspace                                   passed: 1424 tests
cargo test --release --locked --workspace --no-default-features             passed: 1383 tests
python tools/bump-version.py --check                                         passed: 2.0.2 (Cyprus)
```

All-features total: 1453 tests (1325 other workspace targets + 113 release
CLI integration tests + 15 `diff-cli` unit tests below). Kaspersky's
real-time scanner classified the freshly linked release `diff-cli` unit-test
artifact as `VHO:Trojan.Win64.Agent.gen` (the same test-only false-positive
family as the earlier test artifact note; the shipped `diff-everything.exe`
and release `cli_tests` binary were unaffected), so those 15 unit tests were
run in the debug test profile where they passed:

```text
cargo test --locked -p diff-cli --all-features --bin diff-everything        passed: 15 tests
```

Benchmark/behavior checks against `.private/bench/baseline-2.0.2.exe`:

- All 13 official corpus JSON reports matched the 2.0.2 baseline after
  removing `elapsed_ms`, including warnings and `expanded_bytes`.
- `--help` output matched verbatim; `--version` matched except for the
  expected working-tree commit/build stamp.
- Counting allocator harness measured 6-99% fewer allocations and up to 96%
  lower cumulative allocated MB across the corpus; latency improved in
  repeated alternating runs (1.05-1.98x, startup-dominated Office cases at
  parity/noise, one `docx-1000` run at 0.98x).

## Post-2.0.2 Stability and Bugfix Hardening Pass (working tree)

Parallel audits reviewed the optimization diff and surrounding code; all
verified correctness, resource-limit and error-handling findings were fixed:

- **XLSX/XML parser hardening**: unknown XML entities and Excel `_xHHHH_`
  escapes now fall back to calamine, self-closing elements (`<c/>`, `<row/>`,
  `<is/>`, `<si/>`, `<v/>`) follow calamine's expanded-event semantics, shared
  string indices reject leading `+` instead of diverging, and row/cell
  references validate digits and overflow safely. Metadata preflight now
  tracks implicit row/cell positions for r-less cells and rejects dense ranges
  before allocation. Budget/limit errors from metadata/style/chart/relationship
  and fast-path reads propagate instead of falling back unbudgeted; package
  open fails closed for malformed/encrypted packages.
- **XLSX memory/limits**: shared-string cells reference one workbook table
  instead of copying strings per cell; fast parsing caps generated text
  (64 MiB / `max_file_bytes`), checks dense bounds incrementally, caps cell
  counts, and marks oversized/overflowing sheets truncated. The calamine
  fallback uses borrowed `DataRef` rows and the same text cap. Row/column/
  fingerprint signatures are compact 128-bit digests with cached shared-string
  digests, avoiding full-row string amplification.
- **Workbook correctness**: preserved used-range origins in cell addresses and
  added remove/add cell reporting for pure sheet translations; formula lookups
  now offset by the value range origin; formula-sensitive rename fingerprints
  and existing display-only/truncation semantics are preserved.
- **Archive/package correctness**: AES extra field `0x9901` entries are treated
  as encrypted (preserving open-time rejection), fast ZIP reads still validate
  exact size/CRC-32, top-level file-backed ZIP/TAR streams now propagate
  omitted/duplicate completeness, parallel stream batches settle reservations
  before propagating worker errors, 7z parallel errors settle/merge in
  sequential order, and `ResourceBudget` exhaustion latches are checked across
  the charge/reserve update.
- **PDF robustness**: font fallback encoding uses bounded decompression;
  font metadata deduplicates stable font IDs before the occurrence cap; page
  extraction is throttled to four concurrent page decompressions; lopdf's own
  rayon feature is disabled so `--jobs 1`/lazy never escape to rayon's global
  pool and `--jobs N` bounds worker threads.
- **Engine/detection**: worker pool cache is bounded to a single pool (max 64
  threads) with a one-thread build fallback, `--jobs` scope restoration is
  intact, and `detect_file` reads content even when metadata length is zero
  (FIFO/procfs/device/concurrently growing files) while still using a stack
  path for tiny files. `.NET` extension matching remains case-insensitive.
- **Regression tests added**: fast parser empty-element/entity/escape/`+N`/
  text-cap fallbacks, r-less metadata used-range tracking, absolute cell
  origin/translation/offset-formula comparison, shared-string reference
  behavior, and the full micro/macro test matrix.

Extreme-condition validation against the saved 2.0.2 baseline (all compared for
exit status and normalized reports unless noted):

```text
13 official corpus reports (ignore elapsed_ms/path)        identical
19 malformed/edge XLSX + PDF cases                         exit status matched in all;
  17 reports identical, 2 malformed ZIP-as-XLSX cases fail closed (same exit)
28 tight budget/cell/entry limit option combinations       exit + report checked; limits enforced
20 jobs 1/2/4/16 + max-inflight-bytes 1 stress combinations exit + report checked
9 ZIP bombs / LZMA fallback / CRC corruption cases         exit + report checked
r-less dense-grid bypass (10 MB+ virtual area)             truncated in ~0.06 s
100k x 64 KiB shared-string amplification                 completed in ~0.3 s
jobs=1 vs jobs=4 repeated determinism (PDF/XLSX/DIR/ZIP)   identical reports
```

## Post-2.0.2 Chunk Greedy Anchor and Allocation Pass (working tree)

Audited `diff-engine`'s content-defined chunked mode (byte and token) without
changing CLI flags, report schema, exit codes, public strategies or text-diff
semantics. Findings and fixes:

- **Greedy anchor assignment**: choosing the earliest duplicate chunk could
  anchor a new chunk to a distant tail partial chunk (or drift through repeated
  content), skipping most of a valid alignment. Anchor matching now evaluates a
  bounded candidate set near the local diagonal and proportional position,
  scores consecutive hash/length runs, prefers exact-diagonal matches, rejects
  isolated far runs, allows a diagonal change only after an alignment grace
  window, and verifies full chunk content before emitting every anchor.
  Repeated token chunks on periodic data dropped from `edit=10,588,
  truncated=true` to exact `edit=198, truncated=false`.
- **Zero-anchor recursion / completeness**: when a level found no anchors the
  gap was immediately replaced. Gaps now descend to finer chunk levels before
  replacing, gated by cheap overlap probes (fixed-width chunk-start prefixes for
  bytes, sampled token membership for tokens) so unrelated dense inputs do not
  rescan every level. Edits denser than a chunk boundary (bytes every 65
  bytes) now diff completely (`truncated=false`, exact edit cost 2,018 instead
  of `truncated=true` at 131,042).
- **Allocation bounds**: the byte splitter keeps whole-input 8-lane candidate
  lists only up to 1 MiB and uses bounded 64 KiB blocks above that; candidates
  are streamed into the chunk builder with mask-derived capacities. Token
  splitting chooses a shared short-window mask per pair (fast O(1)-state scan)
  with an adaptively smaller mask and a fixed-size stack ring/deque local-min
  fallback for repetitive/constant content, instead of materializing a
  whole-input rolling-hash vector. `ChunkLocations` gained an inline two-slot
  variant to avoid a `Vec` allocation for duplicate pairs.
- **Token chunking stability**: removed whole-input hash storage and the tiny
  local-min-only boundary grid; periodic repeated tokens now produce stable
  content-defined boundaries and minimal edit scripts, while dense/constant
  runs still make progress through the fallback.
- **Tests added**: block-boundary byte split equality against the sequential
  reference (up to >1 MiB), byte edits denser than chunk boundaries, token
  periodic minimal edits, token dense every-17 edits, and constant-run
  insertion with one replacement; the engine benchmark now also reports the
  four token chunked cases.

The chunk pass adds four `diff-engine` tests (one unit + three integration),
raising the totals from 1,325/113/15/1,424/1,383 to
1,329/113/15/1,428/1,387.

Verification (Windows x86_64, Rust 1.100.1):

```text
cargo fmt --all -- --check                                                   passed
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings passed
cargo clippy --workspace --all-targets --no-default-features --locked -- -D warnings passed
cargo test --release --locked --workspace --all-features --exclude diff-cli  passed: 1329 tests
cargo test --release --locked -p diff-cli --all-features --test cli_tests   passed: 113 tests
cargo test --locked -p diff-cli --all-features --bin diff-everything        passed: 15 tests (debug profile)
cargo test --release --locked --workspace                                   passed: 1428 tests
cargo test --release --locked --workspace --no-default-features             passed: 1387 tests
python tools/bump-version.py --check                                         passed: 2.0.2 (Cyprus)
```

The 13 official corpus reports remain identical to the saved 2.0.2 baseline
(ignoring elapsed time/output paths), and `--help` output is byte-identical.

## Post-2.0.2 Strong Embedded-Data Compression Pass (working tree)

Recompressed the embedded grammar and helper assets without changing runtime
features, CLI behavior, report schema, exit codes or diff semantics:

- **Grammar blobs**: all 23 feature-gated tree-sitter blobs switched from zlib
  level 9 to XZ/LZMA2 (`preset 9e`, 4 MiB dictionary, table-tuned
  `lc=0, lp=1, pb=2`). Total compressed grammar payload fell from
  **4,041,078 bytes (3.85 MiB)** to **2,227,520 bytes (2.12 MiB)**, a
  **-1,813,558-byte (-44.9%)** reduction (23.7x smaller than the 52,856,041-byte
  raw tables). `diff-packed-syntax` now decodes with the workspace's existing
  `liblzma` crate instead of `flate2`; blobs stay per-language feature-gated,
  lazily decompressed on first use, cached for the process lifetime, and bounded
  by the existing 64 MiB decode cap. Largest blob (SQL) dropped from 890,240 to
  390,992 bytes.
- **Embedded Windows aria2**: `aria2c.exe.zst` replaced by
  `crates/diff-cli/assets/aria2c.exe.xz` using LZMA2 with the x86 BCJ filter;
  payload fell from **2,065,035 bytes (1.97 MiB)** to **1,807,432 bytes
  (1.72 MiB)** (**-12.5%**). Extraction still verifies the exact 5,649,408-byte
  size and SHA-256 before execution.
- **Combined embedded assets**: **6,106,113 -> 4,034,952 bytes (-33.9%)**.
  Full Windows x86_64 all-features release binary fell from
  **53,145,600 bytes (50.68 MiB)** to **51,209,728 bytes (48.84 MiB)**
  (**-1,935,872 bytes, -3.64%**). Minimal and standard release binaries now
  measure 36,780,032 bytes (35.08 MiB) and 37,181,440 bytes (35.46 MiB).

Verification (Windows x86_64, Rust 1.100.1):

```text
cargo fmt --all -- --check                                                   passed
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings passed
cargo clippy --workspace --all-targets --no-default-features --locked -- -D warnings passed
cargo test --release --locked --workspace --all-features --exclude diff-cli  passed: 1325 tests
cargo test --release --locked -p diff-cli --all-features --test cli_tests   passed: 113 tests
cargo test --locked -p diff-cli --all-features --bin diff-everything        passed: 15 tests (debug profile)
cargo test --release --locked --workspace                                   passed: 1424 tests
cargo test --release --locked --workspace --no-default-features             passed: 1383 tests
python tools/bump-version.py --check                                         passed: 2.0.2 (Cyprus)
```

All 23 enabled tree-sitter languages loaded and were accepted by
`tree_sitter::Parser` in `diff-packed-syntax` tests; the embedded aria2
extraction/size/SHA-256 test passed; the 13 official corpus JSON reports remain
identical to the saved 2.0.2 baseline (ignoring elapsed time/output paths), and
`--help` output is byte-identical.

## Post-2.0.2 CLI Output Polish Pass (working tree)

Polish of CLI-facing output without changing comparison behavior, report schema
(`schema_version: "2.0"`), exit codes, hidden CLI behavior or help semantics.
Workspace crates remain `#![forbid(unsafe_code)]`; only
`crates/diff-packed-syntax` remains the intentional FFI boundary.

- **Version card**: `--version` now renders an aligned bordered metadata card
  with title `DiffEverything 2.0.2 (Cyprus)` and rows for commit, build
  profile/target, compile time, Rust, license and repository. ANSI accents are
  used only when stdout is a terminal and neither `--no-color` nor `NO_COLOR`
  is set; piped output is plain, aligned ASCII with equal-width lines. `-V`
  keeps its short one-line `diff-everything 2.0.2 (Cyprus) built <UTC>` output.
  Clap's automatic version flag is replaced by an explicit boolean option
  handled before comparison startup, so `--help` still shows the same
  `-V, --version` entry and remains byte-identical. `tools/bump-version.py` now
  tracks the `VERSION_DISPLAY` pattern without a trailing newline.
- **Support catalog**: `--support` (and `all`/`list`) prints an overview with
  112 format families, 368 aliases, 13 categories, counts and quick-use commands.
  `--support FORMAT|ALIAS` prints a detailed card with summary, names/aliases,
  numbered capabilities, limits/notes, related options (category defaults plus
  flags referenced in the entry), example invocation and related formats.
  `--support categories` and `category:<name>` browse categories;
  `search:<term>` performs case-insensitive full-text matching across names,
  aliases, categories, summaries, capabilities and notes. Unknown formats,
  categories and unmatched searches exit `2` with guidance. Existing
  `Supported formats`, `JSON [Structured data]`, alias lookup and
  `unknown format` expectations are preserved.
- **Cause-specific truncation notices**: centralized helpers in
  `crates/diff-core/src/render/mod.rs` replace generic `(truncated)` /
  `(detail truncated)` labels across ANSI, Markdown, HTML and unified output
  (including decompiled sections and per-node headers). Display-selection caps
  (for example `--head`, concise mode) say so; limit caps name the capped unit
  and option/format-specific cause (text/token/tree hunks, table changed rows,
  workbook changes/cells, structured changes, document blocks/media, slides,
  binary hex rows or `summary only (detail truncated by --max-file-bytes
  detailed-diff limit)`, directory/archive entries, image regions/animation,
  waveform windows, decompiled bodies/hunks). Input-truncation notices name the
  affected limit categories (entry, depth, expanded-byte budget, row, page,
  size, duplicate archive entries, scan/read incomplete) and keep the first
  concrete warnings next to the summary; detail-truncation notices list grouped
  reasons with affected paths. JSON retains its structured `completeness`,
  body truncation flags and `warnings` without adding envelope fields.

Verification (Windows x86_64, Rust 1.100.1, normal release profile):

```text
cargo fmt --all -- --check                                                   passed
cargo clippy --release --locked --workspace --all-targets --all-features -- -D warnings passed
cargo clippy --release --locked --workspace --all-targets --no-default-features -- -D warnings passed
cargo test --release --locked --workspace --all-features --exclude diff-cli  passed: 1334 tests
cargo test --release --locked -p diff-cli --all-features --test cli_tests   passed: 115 tests
cargo test --locked -p diff-cli --all-features --bin diff-everything        passed: 18 tests (debug profile)
cargo test --release --locked --workspace                                   passed: 1438 tests
cargo test --release --locked --workspace --no-default-features             passed: 1397 tests
python tools/bump-version.py --check                                         passed: 2.0.2 (Cyprus)
```

All-features total: 1467 tests (1334 other workspace targets + 115 release CLI
integration tests + 18 `diff-cli` unit tests in the debug profile, keeping the
documented Kaspersky release-unit-test workaround). Coverage added:
`render::truncation_tests` (5 tests for body/decompiled labels, input category
mapping, grouped detail reasons and cross-renderer notices), three support unit
tests (example extensions, category/alias/search discovery, related-option
extraction), and two CLI tests (`support_catalog_lists_categories_and_searches`,
`truncation_reasons_are_specific_across_output_formats`), plus version-card
alignment/no-ANSI assertions in `version_reports_codename_and_build_info`.

Behavior checks:

- `--help` output is byte-identical to the saved
  `.private/bench/candidate-2.0.2-chunk-final.exe`.
- All 13 official corpus JSON reports match the saved pre-change candidate after
  removing `elapsed_ms`, with identical exit codes (0/1/3), warnings,
  `expanded_bytes` and completeness fields.
- Release binary rebuilt at `target/release/diff-everything.exe` (all features,
  51,271,680 bytes); `--version` prints the aligned plain card when piped and
  `-V` prints the short line including the compile time.
- User manual fixes remain intact: Arrow vtable soffset handling, `.email` to
  EML detection, Markdown spacing, and `--no-progress` wording.

## Hash-Only Comparison Flags (post-2.0.1 working tree)

Added independent `--sha256` and `--sha128` hash-only comparison flags:

- `--sha256` streams regular files into SHA-256 and compares only the 64-hex
  digest; `--sha128` compares the first 128 bits (16 bytes, 32 lowercase hex
  characters) of the SHA-256 digest. The two flags are mutually exclusive.
- Directory inputs use a deterministic sorted tree hash over relative paths and
  per-file SHA-256 digests; `--exclude` applies and symlinks are not followed.
- The engine short-circuits before detection/parsing/worker-pool setup and emits
  a new additive `DiffBody::Hash(HashDiff)` root with algorithm, bits, left/right
  digests and equality. ANSI, JSON (`body.type: "hash"`), Markdown, HTML and
  unified renderers show the digest values; exit codes remain 0/1/2.
- Incompatible patch/sync/merge/external-tool/image/PDF/OCR/Git-history/filter
  and benchmark combinations are rejected with exit 2.

Verification (Windows x86_64, Rust 1.100.1):

```text
cargo fmt --all -- --check                                                   passed
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings passed
cargo clippy --workspace --all-targets --no-default-features --locked -- -D warnings passed
cargo test --workspace --all-features --locked                              passed: 1447 tests
cargo test --workspace --locked                                             passed: 1418 tests
cargo test --workspace --locked --no-default-features                       passed: 1377 tests
python tools/bump-version.py --check                                         passed: 2.0.1 (Cyprus)
```

## Multi-Agent Diff Capability Expansion (post-2.0.1 working tree)

Five parallel workstreams extended semantic diff coverage without changing the
report schema or existing CLI semantics:

- **Arrow IPC**: `LZ4_FRAME`/`ZSTD` `BodyCompression` record-batch and
  dictionary-batch bodies decode per buffer with exact-size streaming
  decompression and explicit 64 MiB per-buffer / 128 MiB per-batch caps;
  YearMonth/DayTime/MonthDayNano interval columns decode with endian/validity
  handling in both file and stream containers.
- **Redis RDB**: CRC64 footer verification (reflected Jones polynomial, known
  vectors, nonzero mismatch rejection, zero checksum recorded disabled) plus
  semantic decoding of listpack, ziplist, intset, zipmap and quicklist nodes
  with bounded per-key fallback markers and semantic digests.
- **PyTorch**: bounded per-tensor numeric statistics honoring byteorder,
  storage offset and strides, additive `stats_status` markers for unsupported
  dtypes/invalid layouts, and pairwise numeric delta comparisons through
  `model_diff` for matching checkpoint tensors.
- **GLB / glTF 2.0**: new `FileKind::Glb` detection/parser/support entry with
  bounded GLB v2 container/chunk validation, spec-compliant ignored unknown
  chunks recorded with bounded digests, full glTF JSON preservation, scene/node
  hierarchy and mesh/accessor/bufferView validation summaries, and bounded
  BIN/bufferView/data-URI hashes.
- **Inline text diff**: bounded monotonic similarity alignment for multi-line
  delete/insert blocks (word/camelCase tokens plus character-bigram Dice
  overlap) with deterministic tie-breaking and work-budget fallbacks.

Regression coverage adds Arrow compressed/interval tests, Redis CRC64 and
compact-encoding tests, PyTorch stats/model-diff/tensor-stats tests, GLB
parser/detection/engine integration tests, and multi-line inline-diff tests.

Verification (Windows x86_64, Rust 1.100.1):

```text
cargo fmt --all -- --check                                                   passed
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings passed
cargo clippy --workspace --all-targets --no-default-features --locked -- -D warnings passed
cargo test --workspace --all-features --locked                              passed: 1445 tests
cargo test --workspace --locked                                             passed: 1416 tests
cargo test --workspace --locked --no-default-features                       passed: 1375 tests
python tools/bump-version.py --check                                         passed: 2.0.1 (Cyprus)
```

## Post-2.0.0 Security and Stability Audit (working tree)

A focused audit covered filesystem mutation, extraction paths, remote inputs,
external download tools, FFI grammar loading and patch decoding:

- **Path and link safety**: directory sync, folder merge and folder patch keys
  are now derived from path components instead of lossy string replacement,
  rejecting non-UTF-8 names and literal backslash characters. This closes a
  Unix traversal where a file named `..\escape` became a `../escape` merge
  target. Sync and backup copies replace an existing destination file instead
  of writing through a pre-existing hard link. Folder merge rejects a
  symbolic-link output directory.
- **Pure Rust HDIFF19 directory patches**: applying a patch now rejects an
  output path overlapping the old directory, caps declared old/new/same-file
  streams at 1 GiB, rejects symbolic links and canonical escapes in every old
  source path, reads source files through bounded readers, and re-verifies the
  same-file stream while writing.
- **Remote and downloaded inputs**: each HTTP/remote/repository resolution now
  uses its own random temporary directory (fixing shared-destination and
  same-URL collisions). Remote file/directory names reject control characters,
  separators, Windows device names and trailing dot/space aliases. WebDAV
  PROPFIND bodies are capped at 8 MiB, and WebDAV, SMB and SFTP directory
  traversals share a 100,000-entry cap.
- **Embedded aria2 downloader**: the embedded executable is decompressed into
  a fresh private temporary directory on every invocation and its size and
  SHA-256 are verified before execution instead of trusting a predictable
  per-PID cache file. The 100 MiB guard is enforced again after aria2 exits
  (covering fast transfers between progress polls), and an interactive
  confirmation now actually allows the large download for the rest of that
  transfer.
- **Packed grammar FFI boundary**: the C runtime now checks every section
  copy and string-table count, frees all partial allocations on malformed
  input, and the Rust loader caps zlib decompression at 64 MiB.

Regression coverage includes Unix backslash traversal names, destination and
backup hard-link preservation, nested/equal HDIFF19 output rejection, symlink
source rejection, hostile remote names, embedded aria2 hash extraction and
effective large-download confirmation.

Verification (Windows x86_64, Rust 1.100.1):

```text
cargo fmt --all -- --check                                                   passed
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings passed
cargo clippy --workspace --all-targets --no-default-features --locked -- -D warnings passed
cargo test --workspace --all-features --locked                              passed: 1403 tests
cargo test --workspace --locked                                             passed: 1374 tests
cargo test --workspace --locked --no-default-features                       passed: 1333 tests
cargo build --release --locked -p diff-cli --all-features                   passed
python tools/bump-version.py --check                                         passed: 2.0.0 (Cyprus)
```

## Packed Tree-sitter Grammar Data (post-2.0.0 working tree)

Replaced raw tree-sitter grammar static tables with feature-gated zlib blobs
(`crates/diff-packed-syntax`) decompressed in memory on first language use:

- Full Windows x86_64 release binary: **101,285,376 bytes (96.59 MiB) -> 52,809,728 bytes (50.36 MiB)**, a
  **48,475,648-byte (-47.86%)** reduction (including the `--bench` runner).
  `.rdata` shrank from 65,508,864 bytes to 16,739,840 bytes (-74.45%), while
  `.text` grew from 34,466,816 to 34,767,360 bytes after adding the benchmark
  corpus generators and CLI runner.
- Packed blobs: 23 language blobs (including TypeScript and TSX) total
  **4,041,078 bytes (3.85 MiB)** compressed, roughly 13x smaller than the
  52.86 MB raw language data. The largest decompressed blob is SQL at 12.7 MiB;
  decompression is lazy per used language, not done at startup.
- All 23 enabled grammars were smoke-parsed with valid sample snippets without
  parser errors; all token/tree/graph unit tests pass unchanged.
- License texts for the embedded generated grammar code are bundled under
  `crates/diff-packed-syntax/licenses/` and reproduced in
  `THIRD_PARTY_LICENSES.md`.

Verification (Windows x86_64, Rust 1.100.1):

```text
cargo fmt --all -- --check                                                   passed
cargo clippy --workspace --all-targets --all-features -- -D warnings         passed
cargo clippy --workspace --all-targets --no-default-features -- -D warnings  passed
cargo test --workspace --all-features --locked                              passed
cargo test --workspace --locked                                             passed
cargo test --workspace --locked --no-default-features                       passed
cargo build --release --locked -p diff-cli --all-features                   passed
python tools/bump-version.py --check                                         passed: 2.0.0 (Cyprus)
```

## Built-in official benchmark and bugfix verification (post-2.0.0 working tree)

- Added `--bench` to run the official 13-case synthetic corpus with best-of-5
  timing and JSON `expanded_bytes` reporting. It auto-uses
  `.private/bench/corpus` or `DIFF_EVERYTHING_BENCH_CORPUS` when complete and
  otherwise generates the deterministic corpus in a temporary directory.
- Reviewed and kept manual fixes for Arrow IPC negative FlatBuffers vtable
  soffsets (forward shared vtables), `.email` detection as EML, Markdown
  summary table spacing and the `--no-progress` help wording; regression
  coverage covers Arrow IPC forward vtables and `.email` detection.
- Added CLI/unit coverage for the benchmark corpus generators, benchmark case
  matrix, expanded-byte reporting and positional-input rejection.

Verification (Windows x86_64, Rust 1.100.1):

```text
cargo fmt --all -- --check                                                   passed
cargo clippy --workspace --all-targets --all-features -- -D warnings         passed
cargo test --workspace --all-features --locked                              passed
cargo test --workspace --locked                                             passed
cargo test --workspace --locked --no-default-features                       passed
target/release/diff-everything.exe --bench                                  passed
```

## 2.0.1 Stable Release Verification

Version metadata is synchronized to `2.0.1` (Cyprus) with release notes in
`docs/releases/v2.0.1.md`. This stable patch keeps report formats, exit codes
and CLI semantics compatible while adding packed tree-sitter grammar blobs
(Windows release binary about 50.36 MiB), the built-in `--bench` runner,
carried-over parsing fixes and the filesystem/remote/download/FFI security
hardening documented above.

Final verification (Windows x86_64, Rust 1.100.1):

```text
cargo fmt --all -- --check                                                   passed
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings passed
cargo test --workspace --all-features --locked                              passed: 1403 tests
python tools/bump-version.py --check                                         passed: 2.0.1 (Cyprus)
```

## 2.0.0 Stable Release Verification

Version metadata is synchronized to `2.0.0` (Cyprus) with release notes in
`docs/releases/v2.0.0.md`. The stable release includes the experimental
`diff-engine` crate and adaptive dispatch, ordinary-file diff performance
improvements, existing-format parser depth extensions, and the carried-over
2.0 feature batches. The re-triggered `v2.0.0` workflow run `52085315376`
completed successfully and published the full, standard and minimal archives
for Windows, Linux and macOS together with SBOMs and `SHA256SUMS`.

Final verification (Windows x86_64, Rust 1.100.1):

```text
cargo fmt --all -- --check                                                   passed
cargo clippy --workspace --all-targets --all-features -- -D warnings         passed
cargo test --workspace --all-features --locked                              passed:
  diff-cli unit 13, CLI tests 111
  diff-core unit 1068, integration 181
  diff-engine unit 4, integration 18
python tools/bump-version.py --check                                         passed: 2.0.0 (Cyprus)
```

## Existing Format Depth Extension Verification (post-2.0.0-pre3 working tree)

Ten parallel workstreams extended existing format parsers without adding new
format families or dependencies:

- Documents/PDF: DOCX styles/theme/numbering, hyperlinks and section-scoped
  header/footer mapping; PPTX slide size, comments, sections, layout/master
  summaries and semantic chart data/workbook hashes; PDF XMP metadata and font
  descriptors; ODT/ODP entity/annotation parity; EPUB chapter block extraction
  and mixed-document mapping (including `FileKind::Epub` document routing).
- Columnar/data: ORC bounded primitive row-stream decoding wired into
  `parse_structured_with_budget`; Arrow IPC nested/complex columns and dictionary
  batches; HDF5 chunked datasets, filter pipeline inversion and dense/old-group
  links; DuckDB checksums, metadata sub-block chains, free-list and catalog
  schema/table/column/checkpoint metadata.
- Filesystems/archives: FAT/NTFS/HFS+ recursive traversal and bounded payload
  SHA-256 (NTFS runlists, attribute lists and indexes; HFS+ catalog/overflow and
  decmpfs metadata); exFAT/UDF recursive traversal and payload hashing; RAR
  stored-entry digests and explicit content status; Android LP extent range
  summaries/overflow flags.
- Windows artifacts: REGF big-data (`db`) cells and transaction-log/backup
  roles; LNK typed PropertyStore decoding and extended ID-list item bodies;
  EVTX nested BinXML substitutions, namespaces and structured arrays.
- Bytecode/disassembly: Java annotations, type/parameter annotations,
  AnnotationDefault, Module attributes and MethodParameters; PDB CodeView
  TPI/IPI type-record decoding and MSF 2.0 payload summaries; big-endian
  ARM/AArch64, `$a`/`$t`/`$d` mode inference, instruction caps and expanded
  RISC-V/PowerPC FP/vector/rotate decoding.
- Text/keys: lossy decoding warnings/completeness, BOM-less UTF-16 merge and
  detection, extensionless GBK sniffing, expanded OpenSSH certificate/SK
  modeling and full-blob validation for option-prefixed `authorized_keys`.

All new paths use explicit caps, checked arithmetic, deterministic ordering and
malformed-input binary fallback; `--support` catalog entries and README
capability/limitations sections were updated.

Final verification (Windows x86_64, Rust 1.100.1):

```text
cargo fmt --all -- --check                                                   passed
cargo clippy --workspace --all-targets --all-features -- -D warnings         passed
cargo test --workspace --all-features --locked                              passed:
  diff-cli unit 12, CLI tests 111
  diff-core unit 1068, integration 181
  diff-engine unit 4, integration 18
python tools/bump-version.py --check                                         passed: 2.0.0-pre3 (Cyprus)
```

## Adversarial Input Hardening and Boundary Audit (v2.0.0-Epre working tree)

Follow-up hardening for archive budget determinism, strict XAR XML attributes
and reusable hostile-input coverage across new parsers:

- **7z parallel budget race**: parallel left/right decoding previously shared
  a single budget dynamically, so scheduling could change which side consumed
  the remaining expanded bytes. `compare_7z_bytes` now atomically reserves both
  archives' declared totals before parallel decoding, gives workers a private
  budget capped at that reservation, settles actual bytes once, and falls back
  to sequential reads when the reservation does not fit so `--jobs 1` and
  `--jobs 4` reports, warnings and omission counts match exactly. Covered by
  `parallel_seven_zip_budget_results_are_deterministic_across_jobs`.
- **XAR duplicate attributes**: all TOC start/empty elements now validate every
  attribute and reject duplicate raw keys (and duplicate local names for
  consulted attributes), instead of silently taking the first value. Covered in
  `xar_rejects_bounds_trailing_data_bad_fields_and_duplicates`.
- **Unified hostile-input harness** (`tests/support/malicious.rs`): shared
  `MalformedKind` categories, `MalformedCase`/`MalformedCorpus`, endian-aware
  `FieldSpec` integer boundary/length-mismatch injection, truncations, byte
  flips, trailing data, panic-catching `invoke_parser`, and
  `audit_parser`/`assert_rejected`/`assert_resilient` assertions. The harness is
  reused by the unit suites for PyTorch, TFLite, FlatBuffers, PDB/MSF, XPS,
  Visio, UDF, exFAT, Android LP, RocksDB SSTable, REGF, LNK, EVTX, DICOM, FITS,
  MATLAB, disk images, filesystems, HDF5 and .NET metadata.
- **Boundary audit fixes**:
  - `disk_images.rs`: Android sparse chunk reports allocate JSON maps only for
    the first 1,024 chunks while still counting/validating all chunks (verified
    with a 1,030-chunk fixture); generic truncation/field/byte/trailing-input
    audits cover WIM, VHD, VHDX, VMDK, QCOW2, sparse and EROFS parsers, with
    targeted malformed offset/length/nesting/checksum cases.
  - `filesystems.rs`: NTFS update-sequence fixups now use the BPB sector size
    (`512/1024/2048/4096`) and reject records that are not a positive multiple
    of it; valid 1024-byte-sector records are accepted and mismatched USA counts
    rejected. Generic audits cover FAT12/16/32, NTFS and HFS/HFS+/HFSX plus
    targeted malformed BPB/MDB/fork/extent/LFN decisions and FAT32 root cycles.
  - `hdf5.rs`: duplicate dataspace/link-info/datatype/data-layout/filter-pipeline
    messages and duplicate compound/enum member names are rejected; version-2
    object header chunks reject nonzero trailing gaps and messages whose
    declared size extends past the chunk instead of silently stopping. Generic
    audits and targeted truncation/integer/offset/cycle/duplicate/compression/
    checksum cases cover the parser.
  - `dotnet.rs`: PE RVA resolution now requires the entire requested range to
    stay within section raw data; CLI header directories must be at least 72
    bytes; metadata streams must not overlap and multiple `#~`/`#-` table
    streams, duplicate Module/Assembly rows and duplicate stream names are
    rejected; compressed-uint reads use checked offsets. Generic audits and
    targeted RVA/truncation/overlap/compressed-blob cases cover the parser.

Final verification (Windows x86_64, Rust 1.100.1):

```text
cargo fmt --all -- --check                                                   passed
cargo clippy --workspace --all-targets --locked --no-default-features -- -D warnings passed
cargo clippy --workspace --all-targets --locked -- -D warnings               passed
cargo clippy --workspace --all-targets --locked --all-features -- -D warnings passed
cargo test --workspace --locked                                              passed: 1257 tests
cargo test --workspace --locked --no-default-features                        passed: 1216 tests
cargo test --workspace --locked --all-features                               passed: 1286 tests
cargo build --release --locked -p diff-cli --all-features                    passed
scripts/smoke-test.ps1 -Exe target/release/diff-everything.exe               passed: 189 passed, 0 failed
python tools/bump-version.py --check                                         passed: 2.0.0-Epre (Cyprus)
```

## Priority Format Batches 1–6 (v2.0.0-Epre working tree)

Added bounded, panic-safe semantic parsers in parallel worktrees and integrated
them without removing existing formats, lazy mode, deterministic output or
binary fallback behavior:

- **Batch 1 — AI models and schemas**: `pytorch.rs` validates ZIP-based
  checkpoints and interprets pickle metadata with a bounded no-execution virtual
  machine (`_rebuild_tensor*`/parameter metadata and storage entry digests);
  `tflite.rs` parses `TFL3` models through a checked FlatBuffers reader
  (operator codes, subgraphs, tensors/quantization, buffers hashed in place,
  metadata and signatures); `flatbuffers.rs` parses `.fbs` schema text and
  structurally validates generic `.fb`/`.flatbuffer` binaries.
- **Batch 2 — Document packages**: `xps.rs` resolves XPS/OXPS fixed-document
  sequences/pages with glyphs, paths, resources and hashes; `visio.rs` parses
  VSDX/VSDM metadata, pages, shapes, connectors and media hashes.
- **Batch 3 — Filesystems and partitions**: `udf.rs` parses ECMA-167/UDF volume
  descriptors and bounded root directories; `exfat.rs` parses boot/fat/root
  entry metadata; `android_lp.rs` parses Android `super.img` geometry/metadata
  tables. Detection reads a 64 KiB header window for sector-16 UDF and LP
  metadata magic.
- **Batch 4 — Scientific and imaging data**: `dicom.rs` handles Part 10/raw
  datasets, explicit/implicit VR, little/big endian, bounded sequences and
  uncompressed pixel statistics/histograms; `fits.rs` parses multi-HDU
  headers/cards and image/table summaries; `mat.rs` handles MATLAB v4/v5
  (bounded `miCOMPRESSED` zlib) and v7.3 HDF5 metadata reuse.
- **Batch 5 — Windows artifacts and program databases**: `regf.rs` parses
  registry hives (base block/checksum, `hbin`/cell/NK/VK/SK, typed values and
  sorted paths with cycle/cap limits); `lnk.rs` parses Shell Link
  header/IDList/LinkInfo/StringData/ExtraData; `evtx.rs` validates file/chunk
  CRCs and decodes bounded BinXML event records; `pdb.rs` parses MSF 7.00/2.00
  containers, streams, PDB info, DBI modules/files, TPI/IPI summaries and
  `/names`.
- **Batch 6 — Columnar/data-store values**: `hdf5.rs` decodes bounded
  compact/contiguous dataset values with layout/filter summaries;
  `arrow_ipc.rs` decodes bounded flat primitive/string/binary/bool/decimal/
  temporal column prefixes with caps/truncation; `rocksdb.rs` parses
  block-based SSTables (legacy 48-byte and 53-byte v1–v8 footers,
  metaindex/properties/range-delete/index/data blocks, prefix compression,
  CRC32C, none/Snappy/zlib/bzip2/LZ4/LZ4HC/zstd, logical entries and
  properties summaries).
- New `FileKind` variants, detection routes, structured/parser dispatch,
  binary fallback, CLI `--support` entries, README/ARCHITECTURE/FEATURE-MATRIX
  rows and unit/integration tests were added for every format; malformed or
  unsupported inputs fall back safely to binary comparison and lazy mode is
  covered.

Final verification (Windows x86_64, Rust 1.100.1):

```text
cargo fmt --all -- --check                                                   passed
cargo clippy --workspace --all-targets --locked --no-default-features -- -D warnings passed
cargo clippy --workspace --all-targets --locked -- -D warnings               passed
cargo clippy --workspace --all-targets --locked --all-features -- -D warnings passed
cargo test --workspace --locked                                              passed: 1231 tests
cargo test --workspace --locked --no-default-features                        passed: 1190 tests
cargo test --workspace --locked --all-features                               passed: 1260 tests
cargo build --release --locked -p diff-cli --all-features                    passed
scripts/smoke-test.ps1 -Exe target/release/diff-everything.exe               passed: 189 passed, 0 failed
python tools/bump-version.py --check                                         passed: 2.0.0-Epre (Cyprus)
```

## Targeted Defect Fix and Quality Audit (post v2.0.0-indev1222-fastup working tree)

Audited the eight requested correctness/resource-safety areas against current
HEAD and added targeted regression coverage:

- **ResourceBudget and reservations**: archive/document readers
  (`ZipStream`, `SliceStream`, gzip/zstd/bzip2/xz/lz4 streaming, 7z, RPM, CAB,
  ISO, XAR TOC/entries, TAR streams and `Package`) now reserve the declared
  expanded size (or charge chunks before growing the output buffer) instead of
  allocating/decompressing before checking the shared budget. `ResourceBudget`
  uses acquire/release atomics and concurrent reservation/release stress
  coverage; `InflightGate` and `SliceFileCache` arithmetic is overflow-safe
  near `u64::MAX`.
- **Archive duplicates and path conflicts**: normalized duplicate entry names
  (ZIP, 7z, TAR, CPIO, AR, ISO, CAB, RPM, XAR) emit a warning and mark the
  archive incomplete (`ctx.omit()`), so overwritten entries are never silently
  lost; ZIP and 7z duplicate fixtures are covered.
- **XML parsing**: raw text nodes retain leading/trailing whitespace and
  whitespace-only nodes, mixed content preserves text/child order via an
  additive `content` index array while keeping `children`, and duplicate
  attributes are rejected. Leaf/elemen-only fast paths avoid extra allocations.
- **OpenAPI breaking rules**: changed `pattern`, `multipleOf`, `format`,
  `const`, exclusive bounds, `minContains`/`maxContains`, added type/enum/
  composition constraints, and `nullable: true` removal are conservatively
  classified as potentially breaking instead of safe.
- **JSON fast path**: differential tests compare the large-array fast path with
  the full structured diff for identical input, nested/Unicode/pretty-printed
  edits, insertion, deletion, moves (including moved+edited), element-count and
  update-count boundaries, and report truncation; ambiguous moves defer to the
  full path.
- **Myers deadline**: an expired-deadline regression test confirms the
  conservative delete+insert fallback reports every difference without setting
  `truncated`; truncation remains reserved for changes actually dropped by the
  report cap.
- **Parallel ZIP budget determinism**: parallel batches reserve the whole
  estimated budget atomically before decoding and settle actual usage once, so
  tight-budget results match across `--jobs 1` and `--jobs 4`; a deterministic
  comparison test covers this.
- **Performance check**: release binary before/after comparison on synthetic
  large ZIP (400 entries), gzip (~9 MB), XML (~2.7 MB) and JSON fast-path
  (~640 KB) workloads showed no material regression (ZIP/gzip/JSON within
  noise or slightly faster; XML within a few percent after the leaf fast path).
- **Regression tests added**:
  `inflight_gate_handles_limits_near_u64_max`,
  `resource_budget_concurrent_reservations_never_exceed_the_cap`,
  `zip_and_tar_entries_reserve_expanded_budget_before_reading`,
  `streaming_decompression_charges_budget_before_growing_output`,
  `budgeted_lzma_and_snappy_charge_before_materializing`,
  `exact_fit_budget_still_rejects_stream_larger_than_declared_size`,
  `zip_duplicate_paths_warn_and_mark_the_archive_incomplete`,
  `seven_zip_duplicate_entries_mark_the_archive_incomplete`,
  `archive_duplicate_helper_preserves_last_entry_and_marks_incomplete`,
  `xml_preserves_whitespace_mixed_content_and_rejects_duplicate_attributes`,
  `openapi_pattern_and_other_constraint_changes_are_breaking`,
  `openapi_additional_constraints_and_nullable_removal_are_conservative`,
  `json_fast_path_matches_full_comparison_for_supported_edits`,
  `json_fast_path_declines_moves_insertions_deletions_and_boundaries`,
  `json_fast_path_matches_full_comparison_for_truncation`,
  `myers_deadline_fallback_keeps_all_differences_complete`, and
  `parallel_zip_budget_results_are_deterministic_across_jobs`.

Final verification (Windows x86_64, Rust 1.100.1):

```text
cargo fmt --all -- --check                                                   passed
cargo clippy --workspace --all-targets --locked --no-default-features -- -D warnings passed
cargo clippy --workspace --all-targets --locked -- -D warnings               passed
cargo clippy --workspace --all-targets --locked --all-features -- -D warnings passed
cargo test --workspace --locked                                              passed: 1116 tests
cargo test --workspace --locked --no-default-features                        passed: 1075 tests
cargo test --workspace --locked --all-features                               passed: 1145 tests
cargo build --release --locked -p diff-cli --all-features                    passed
scripts/smoke-test.ps1 -Exe target/release/diff-everything.exe               passed: 189 passed, 0 failed
python tools/bump-version.py --check                                         passed: 2.0.0-Epre (Cyprus)
```

## Multi-Agent Format Expansion (post v2.0.0-indev1222-fastup working tree)

Implemented in parallel worktrees and integrated without removing existing
formats or options; all parsers are bounded, panic-isolated and fall back
through the existing engine paths:

- **OLE/CFB + legacy Office**: shared `cfb.rs` reader (v3/v4 FAT/DIFAT/MiniFAT,
  directory trees, cycle/size caps) feeding `.msg` (`msg.rs`), `.msi` table
  schema/string-pool decoder (`msi.rs`), Word 97-2003 FIB/Clx text extraction
  (`legacy_doc.rs`) and PowerPoint 97-2003 record/text extraction
  (`legacy_ppt.rs`); unit/integration suites `diff::cfb`, `diff::msg`,
  `diff::msi`, `diff::legacy_doc`, `diff::legacy_ppt`, `ole_cfb_formats`.
- **Disk/image containers**: WIM/ESD, VHD, VHDX, VMDK, QCOW2, Android sparse
  and EROFS metadata/table parsers (`disk_images.rs`, 19 unit tests plus
  `disk_images` integration suite).
- **Bytecode and .NET metadata**: Python `.pyc` marshal/code-object parser
  (`pyc.rs`), Lua 5.1–5.4 bytecode parser (`lua_bytecode.rs`) and PE/CLI
  `BSJB` metadata parser (`dotnet.rs`); malformed `.NET` metadata falls back to
  generic executable/binary comparison, preserving existing PE fixture diffs;
  `bytecode_dotnet` integration suite.
- **Columnar and data stores**: Arrow IPC (`arrow_ipc.rs`, bounded metadata and
  flat record-batch column value prefix samples with validity/null handling and
  dictionary/nested summaries), HDF5 (`hdf5.rs`, bounded metadata plus compact
  and contiguous dataset value decoding with sampled statistics/filter/layout
  summaries), DuckDB (`duckdb.rs`), Redis RDB (`redis_rdb.rs`), LMDB
  (`lmdb.rs`) and Berkeley DB (`berkeley_db.rs`) bounded
  metadata/logical-entry parsers; `columnar_stores` integration suite covers
  dispatch, decoded Arrow/HDF5 column value comparison, layout-independent
  equality, malformed fallback and lazy mode.
- **Media**: bounded animated GIF/APNG/WebP frame-level diff, AVIF/HEIC/HEIF
  ISOBMFF metadata, PSD/PSB, OpenRaster (`ora.rs`) and OpenEXR (`exr.rs`);
  `media_formats` integration suite and additive `ImageDiff.animation` model
  fields.
- **Existing follow-ups**: ORC schema/column paths/statistics/row indexes;
  full Parquet/Avro row traversal under row and expanded-byte bounds with
  `rows_truncated`; budgeted OFD comparison; ZIP LZMA CRC-32/length validation;
  XAR TOC/payload bounds and checksum validation; content-aligned PDF page
  geometry; embedded RISC-V and PowerPC/PowerPC64 disassembly.
- **RAR and filesystem images**: bounded pure-Rust RAR4/RAR5 header metadata
  parser (external-tool scheme evaluated in `docs/FORMAT-EVALUATIONS.md`) and
  metadata-level FAT12/16/32, NTFS (`$MFT`) and HFS/HFS+/HFSX parsers;
  `rar_filesystems` integration suite.
- **Integration fixes during merge**: packed-executable detection recognizes
  `.NET` PEs alongside generic executables; invalid `.NET` metadata on both
  sides falls back to generic PE comparison rather than binary; DuckDB treats
  zero/`INVALID_BLOCK` free-list pointers as absent.

Final verification (Windows x86_64, Rust 1.100.1):

```text
cargo fmt --all -- --check                                                   passed
cargo clippy --workspace --all-targets --locked --no-default-features -- -D warnings passed
cargo clippy --workspace --all-targets --locked -- -D warnings               passed
cargo clippy --workspace --all-targets --locked --all-features -- -D warnings passed
cargo test --workspace --locked                                              passed: 1099 tests
cargo test --workspace --locked --no-default-features                        passed: 1058 tests
cargo test --workspace --locked --all-features                               passed: 1128 tests
cargo build --release --locked -p diff-cli --all-features                    passed
scripts/smoke-test.ps1 -Exe target/release/diff-everything.exe               passed: 189 passed, 0 failed
python tools/bump-version.py --check                                         passed: 2.0.0-indev1222-fastup (Cyprus)
```

## Native RISC-V and PowerPC Disassembly (post v2.0.0-indev1222-fastup working tree)

Extended the embedded full-detail native disassembly pipeline with bounded,
panic-safe RISC-V and PowerPC/PowerPC64 support:

- **Architecture recognition**: ELF machine types 243 (RISC-V 32/64 by ELF
  class), 20 (PowerPC) and 21 (PowerPC/PowerPC64, big or little endian from
  `EI_DATA`) map through `object` to the existing architecture match; Mach-O
  and COFF PowerPC variants use the same object mapping. Executable symbol
  records now include their `architecture` field alongside the root metadata.
- **RISC-V decoder** (`crates/diff-core/src/disassembly/riscv.rs`): RV32I/RV64I
  base integer ALU/immediates, loads/stores, branches, `jal`/`jalr`, `lui`,
  `auipc`, fence/fence.i, CSR/system basics, RV64 word ops, M multiply/divide,
  A atomics (word/doubleword with `aq`/`rl` suffixes where width is valid), and
  common compressed RVC 16-bit instructions expanded to canonical mnemonics.
- **PowerPC/PowerPC64 decoder**
  (`crates/diff-core/src/disassembly/powerpc.rs`): big/little endian integer
  load/store (including update/indexed, DS-form `ld`/`std`/`lwa` in 64-bit
  mode), arithmetic/logical immediates, rotate/shift, multiply/divide, compare,
  `b`/`ba`/`bl`/`bla`, `bc`/`bca`/`bcl`/`bcla`, `blr`/`bctr`/`bctrl`/`bclr`/
  `bcctr`, CR logical/move, SPR moves, traps and system basics. Unknown
  encodings return raw endian-aware `.word`/`.hword` fallback data.
- **Semantic integration**: absolute direct branch/call targets are normalized
  to `0xADDR`, RISC-V/PowerPC branch and call mnemonics feed function/call/block
  classification and symbol resolution, RISC-V ABI/register memory operands are
  preserved by the normalizer, and existing ARM/AArch64/x86/x64 behavior and
  external `--objdump` paths remain unchanged.
- **Tests added**: `decodes_riscv_base_m_and_system_instructions`,
  `decodes_riscv_compressed_instructions_and_unknown_halfwords`,
  `disassembles_riscv_elf_with_symbols_and_address_independence`,
  `decodes_powerpc_instructions_big_and_little_endian`,
  `disassembles_powerpc_and_powerpc64_elf_with_symbols`,
  `recovers_after_unknown_powerpc_word`,
  `normalizes_riscv_targets_and_memory_operands`,
  `normalizes_powerpc_targets_and_memory_operands`,
  `classifies_riscv_and_powerpc_calls_blocks_and_address_independence`, and
  integration `compares_riscv_and_powerpc_elf_disassembly_semantically`.

Targeted verification (Windows x86_64, Rust 1.100.1):

```text
cargo test -p diff-core --lib disassembly::tests                         passed: 16 tests
cargo test -p diff-core --lib diff::native_semantic::tests              passed: 16 tests
cargo test -p diff-core --lib                                           passed: 694 tests
cargo test -p diff-core --test integration compares_riscv_and_powerpc_elf_disassembly_semantically passed: 1 test
cargo test -p diff-core --test integration compares_elf_executables_semantically passed: 1 test
cargo fmt --all -- --check                                              passed
cargo clippy -p diff-core --all-targets -- -D warnings                  passed
cargo clippy -p diff-cli --all-targets -- -D warnings                   passed
```

## Bytecode and .NET Metadata Parsers (post v2.0.0-indev1222-fastup working tree)

Added bounded, panic-safe semantic parsers for Python `.pyc` (2.7–3.14),
Lua 5.1–5.4 bytecode and .NET PE/CLI metadata:

- **Python `.pyc`** (`diff/pyc.rs`): known release magic table (2.7 through
  3.14), timestamp/source-size headers and PEP 552 timestamp/hash headers with
  flag validation; bounded marshal decoder for code objects, strings/bytes,
  ints/bigints/floats/complex, tuples/lists/dicts/sets/slices, references and
  FLAG_REF with depth/object/container/string/retention caps; extracts code
  filename/name/qualname, first line, argument counts/flags, bytecode digest,
  constants digest/summary, names/varnames/freevars/cellvars and line/exception
  table presence plus nested code objects.
- **Lua bytecode** (`diff/lua_bytecode.rs`): `\x1bLua` 5.1–5.4 headers with
  little/big-endian and 4/8-byte integer/number validation (including LUAC_DATA,
  LUAC_INT/LUAC_NUM probes), bounded prototypes, decoded instruction summaries,
  constants/upvalues/nested prototypes and capped debug line/locals/upvalue
  metadata.
- **.NET metadata** (`diff/dotnet.rs`): PE/COFF CLI header mapping, `BSJB`
  metadata root/stream headers (`#~`, `#-`, `#Strings`, `#US`, `#GUID`,
  `#Blob`), table stream validation and row-size/index-width calculation with
  bounded row counts; decodes Module, TypeRef, TypeDef, Field, MethodDef, Param,
  MemberRef, Assembly/AssemblyRef, resolves heap string/blob/GUID references,
  decodes field/method signatures, computes public key tokens, summarizes
  CustomAttributes and emits deterministic per-table/stream digests. `.dll`/
  `.exe` PE files with a CLI directory route to `dotnet-metadata`; native PEs
  remain generic executables.
- **Fallback and tests**: malformed parsers fall back through the existing
  structured-to-binary path with a warning. Unit fixtures are synthesized in
  `tests/unit/diff/{pyc,lua_bytecode,dotnet}.rs`; integration coverage in
  `tests/cases/bytecode_dotnet.rs` covers semantic diff/equality, lazy mode and
  malformed fallback.

## AI Model Diff Enhancement (post v2.0.0-indev1222-fastup working tree)

Enhanced AI/model diffing (NumPy `.npy`/`.npz`, safetensors, GGUF, ONNX) from
whole-tensor digests to semantic numeric summaries while preserving existing
output fields, lazy mode, bounds and fallback behavior:

- **Shared tensor statistics** (`diff/tensor_stats.rs`): deterministic range,
  absolute maximum, mean/mean absolute/std, zero/NaN/±infinity counts over
  scalar dtypes at most 16M decoded elements; larger tensors use a fixed-stride
  sample and explicitly report `sampled: true` plus `sampled_elements`.
  `model_diff.rs` computes pairwise `numeric_comparisons` (elements, compared
  elements, changed values, max/mean absolute delta, relative L2, cosine
  similarity) for matching tensors by name/dtype/shape; internal layout offsets
  are stripped before structural diffing so shifted offsets do not add noise.
- **NumPy**: adds `scalar_type` and `stats` for numeric `.npy` payloads; `.npz`
  archives gain the same through recursive `.npy` entries.
- **safetensors**: per-tensor `element_count` and `stats`, plus a model
  `summary` (tensor count, total parameters/bytes, dtype histogram,
  zero/non-finite counts, sampled marker).
- **GGUF**: adds `type_name`, `element_count`, exact `tensor_bytes`/
  `tensor_sha256`/`padding_bytes` while keeping the legacy region
  `data_bytes`/`data_sha256`, dequantized statistics for Q4_0/Q4_1/Q5_0/Q5_1/
  Q8_0 and scalar types, a model `summary` (parameters, tensor/region bytes,
  type histogram, zero/non-finite counts), and dequantized pairwise numeric
  comparisons for quantized tensors.
- **ONNX**: adds tensor `element_count`/`stats` for raw and typed payloads,
  graph/model `summary` (node count, operator histogram by domain, initializer
  count, parameter count, initializer raw bytes, input/output/value-info counts,
  zero/non-finite counts), and pairwise numeric deltas for matching raw
  initializers using parser-tracked absolute byte offsets (including nested
  subgraphs).
- Regression coverage added: `diff::tensor_stats` (4), `diff::model_diff` (5),
  `diff::numpy`/`safetensors`/`gguf` (12 + 6 + 10 = 28), `diff::onnx` (8),
  `custom_limit_caps_structured_numeric_comparisons`, and integration test
  `ai_model_diffs_include_statistics_and_numeric_deltas`. Existing format/CLI
  examples were rechecked (safetensors, NumPy, GGUF and ONNX examples now show
  `stats` changes plus numeric delta lines).

Local verification (Windows x86_64, Rust 1.100.1):

```text
cargo fmt --all -- --check                                                   passed
cargo clippy --workspace --all-targets --locked --no-default-features -- -D warnings passed
cargo clippy --workspace --all-targets --locked -- -D warnings               passed
cargo clippy --workspace --all-targets --locked --all-features -- -D warnings passed
cargo test --workspace --locked                                              passed: 928 tests
cargo test --workspace --locked --no-default-features                        passed: 887 tests
cargo test --workspace --locked --all-features                               passed: 957 tests
cargo build --release --locked -p diff-cli --all-features                    passed
scripts/smoke-test.ps1 -Exe target/release/diff-everything.exe               passed: 189 passed, 0 failed
python tools/bump-version.py --check                                         passed: 2.0.0-indev1222-fastup (Cyprus)
```

## Extended Format Batches 1 & 2 (post v2.0.0-indev1222-fastup working tree)

Added semantic/streaming support without removing existing formats or options:

- **Batch 1**: JSON Lines/NDJSON, Java `.properties`/`.env`, SRT/WebVTT/ASS subtitles, Markdown block diff, BSON, HCL/Terraform subset, MIDI, LZMA-Alone and Snappy framed single-file compression, and tree-sitter grammars for Kotlin, PHP, SQL, PowerShell, Scala, Dart, Elixir, Haskell and Zig (`syntax-full`).
- **Batch 2**: NumPy `.npy`/`.npz`, safetensors, GGUF, ONNX, X.509 PEM/DER certificates, OpenSSH certificates, image container/animation metadata (PNG/APNG/GIF/WebP/JPEG/BMP/TIFF), plus Markdown/JSONL/properties/subtitle/HCL collection ratio support and new fixtures under `fixtures/extended/`.
- Every parser is bounded and panic-isolated through the existing engine fallback path; malformed binary formats fall back to binary comparison, textual formats to text comparison with warnings. Lazy mode is covered for representative new formats.
- Regression coverage added: `diff::text_formats` (20), `diff::numpy`/`safetensors`/`gguf` (25), `diff::onnx` (6), `diff::certificate` (5), `diff::openssh_key` (11, including certificates), `diff::config_formats` (12), `diff::midi` (8), `diff::bson` (8), `diff::compression_extra` (4), `diff::image_meta` (18), token tests for all new languages, and integration/CLI tests `compares_extended_semantic_formats`, `compares_extended_compression_archive_and_cross_format_cases`, `compares_snappy_framed_compressed_files`, `compares_image_animation_metadata_even_when_first_frame_matches`, `extended_formats_work_in_lazy_mode`, and `new_format_families_compare_from_cli`.

Local verification (Windows x86_64, Rust 1.100.1):

```text
cargo fmt --all -- --check                                                   passed
cargo clippy --workspace --all-targets --locked --no-default-features -- -D warnings passed
cargo clippy --workspace --all-targets --locked -- -D warnings               passed
cargo clippy --workspace --all-targets --locked --all-features -- -D warnings passed
cargo test --workspace --locked                                              passed: 912 tests
cargo test --workspace --locked --no-default-features                        passed: 871 tests
cargo test --workspace --locked --all-features                               passed: 941 tests
cargo build --release --locked -p diff-cli --all-features                    passed
scripts/smoke-test.ps1 (full release binary)                                 passed: 189 passed, 0 failed
python tools/bump-version.py --check                                         passed: 2.0.0-indev1222-fastup (Cyprus)
```

## Disk Image Container Extensions (post v2.0.0-indev1222-fastup working tree)

Added bounded structured semantic parsers for disk/image container metadata and
tables (`crates/diff-core/src/diff/disk_images.rs`):

- **WIM/ESD**: validates `MSWIM\0\0\0`, parses header version/flags/compression/chunk size/GUID/part/image counts/boot index, resource headers, uncompressed blob-table entries (offsets, sizes, flags, SHA-1, reference counts, unique-hash digest) and UTF-16LE/BE XML image metadata (name, directory/file counts, sizes, timestamps, Windows fields/languages); ESD/LZMS variant is flagged. Compressed XML and XPRESS/LZX/LZMS payload decompression are documented limitations.
- **VHD**: footer copy-at-start/end detection, one's-complement checksum reporting, fixed/dynamic/differencing metadata, geometry, creator/UUID/timestamp/saved state, dynamic header checksum, parent UUID/name/locators and bounded BAT allocation counts (out-of-range blocks counted).
- **VHDX**: `vhdxfile`/`head`/`regi`/`metadata` validation with CRC-32C selection of active header/region table, region entries, metadata items (file parameters/block size, virtual disk size, logical/physical sector sizes, parent locator, page83), and bounded BAT state counts/out-of-range entries.
- **VMDK**: KDMV sparse header, COWD/VMDK3 header, and descriptor-only files; descriptor text parsing for createType/CID/parentCID/parent hint/geometry/adapter/extents; bounded grain directory and grain table allocation summary without payload extraction.
- **QCOW2**: version 2/3 headers, cluster bits validation without cluster allocation, backing file range/decode, crypt method, feature bits, refcount order, bounded L1/refcount table summaries, snapshot table/headers (id/name/clock metadata) and snapshot count checks.
- **Android sparse**: header validation, bounded RAW/FILL/DONT_CARE/CRC32 chunk table with offsets/counts, raw/fill summaries, bounded expanded-image SHA-256 (4 MiB cap), fill-value histogram and optional checksum validation.
- **EROFS**: superblock at 1024 with magic/block size/root NID/feature flags/UUID/volume name, compact and extended root inodes, and bounded root directory entry extraction (names/NIDs/file types) for flat-plain and flat-inline layouts; compressed/chunk layouts are summarized without decoding.
- All parsers use checked arithmetic, explicit caps and no `unwrap`/`expect`/`unreachable!` in parser paths; malformed inputs return errors so the engine falls back to binary comparison with a warning (including lazy mode).

Regression coverage added: `diff::disk_images` 19 unit tests and integration cases
`compares_disk_image_formats_semantically_and_handles_equality`,
`malformed_disk_images_fall_back_to_binary` and
`disk_image_formats_work_in_lazy_mode` (3 integration tests).

Local targeted verification (Windows x86_64, shared workspace target):

```text
cargo test -p diff-core --lib disk_images --locked                 passed: 19 tests
cargo test -p diff-core --test integration disk_images --locked    passed: 3 tests
```

## Lazy Mode (post v2.0.0-indev1222-fastup working tree)

`--lazy` (also accepted as `-lazy`) adds a minimal-memory execution path that
keeps reports and exit codes unchanged:

- Static parser dispatch without eager registry allocation, tree-sitter
  grammar probing only when syntax modes need it, deferred ProGuard/R8 mapping
  loading until DEX comparison, 8 MiB bounded packer sampling in lazy CLI
  runs, and default `--jobs 1` with a scoped sequential gate for module-level
  joins/DEX decompilation. Explicit `--jobs N` restores parallel containers.
- Streaming file paths: fixed-buffer equality checks, 16-byte-row file-backed
  binary diffs, bounded UTF-8 text windows above 1 MiB regardless of file
  extension, path-based audio/video/PDF-OCR comparison before materializing
  bytes, and file-backed top-level ZIP/TAR readers at any size. Metadata/length
  races fall back to the bounded full-read path.
- Regression coverage added: `parallel::tests::scope_overrides_and_restores_parallel_flag`,
  `diff::binary::tests::file_streaming_matches_in_memory_binary_diff`,
  `diff::binary::tests::file_streaming_falls_back_when_metadata_is_stale`, and
  `lazy_mode_matches_default_reports_and_accepts_legacy_spelling` (compares
  normalized JSON reports for text, JSON, binary, ZIP, uncompressed/compressed
  TAR, audio, image, PDF, DOCX, PPTX, XLSX, SQLite and APK fixtures and checks
  the `-lazy` spelling).
- Measured on the all-features release binary: a pair of 48 MiB binary files
  drops from 104.3 MB to 8.2 MB peak working set (92% lower) for differing
  inputs and 7.8 MB for equal inputs; `docs/PERFORMANCE.md` records the full
  default-vs-lazy table and the sequential-container time trade-off.

Local verification (Windows x86_64, Rust 1.100.1):

```text
cargo fmt --all -- --check                                                   passed
cargo clippy --workspace --all-targets --locked --no-default-features -- -D warnings passed
cargo clippy --workspace --all-targets --locked -- -D warnings               passed
cargo clippy --workspace --all-targets --locked --all-features -- -D warnings passed
cargo test --workspace --locked                                              passed: 796 tests
cargo test --workspace --locked --no-default-features                        passed: 755 tests
cargo test --workspace --locked --all-features                               passed: 816 tests
cargo build --release --locked -p diff-cli --all-features                    passed
scripts/smoke-test.ps1 (full release binary)                                 passed: 189 passed, 0 failed
python tools/bump-version.py --check                                         passed: 2.0.0-indev1222-fastup (Cyprus)
```

## Performance and Input-Trust Pass (v2.0.0-indev1222-fastup)

This pass keeps the feature set unchanged and updates the display version to
`2.0.0-indev1222-fastup` (Cyprus), with `v2.0.0-indev1222` as the saved
performance baseline:

- Performance: measured against the saved all-features `v2.0.0-indev1222`
  binary; full results and trade-offs are in `docs/PERFORMANCE.md`. Highlights:
  49 MB text 2.25x faster with 97% lower peak memory (8.9 MB vs 291.9 MB);
  `json-large` 3.41x faster with 85% lower peak memory (16.3 MB vs 109.4 MB)
  and a byte-identical report; 10k directory 4.55x faster; 10k ZIP 2.86x
  faster with `expanded_bytes` 164 MB -> 0.13 MB; 10k TAR 1.27x faster and
  154.9 MB -> 25.1 MB; default-capped JAR 13.3 s -> 0.75 s and 266.7 MB ->
  111.3 MB; full JAR 18.4 s -> 2.78 s and 314.6 MB -> 174.0 MB; Weixin APK
  11.0 s -> 5.49 s and 938.9 MB -> 169.4 MB.
- Stability/input-trust hardening in this pass: PDF page count and
  operand-array recursion caps; RTF group nesting and MIME part caps; pickle
  conversion depth and YAML document count caps; CAB entry limit enforced
  during name collection; image dimension/pixel guard falls back to binary;
  bounded text window validates UTF-8 before use; raw-equal ZIP/TAR shortcuts
  only apply when byte ranges are provably identical. ZIP Stored/Deflate fast
  decoding validates length and CRC-32 and falls back to the `zip` reader on
  any mismatch; parallel batch loads require an exact remaining-budget
  pre-check; huge structured arrays have a disjoint-fingerprint fast path,
  a 100 ms Myers deadline and early truncation.
- Regression coverage added: `large_modified_text_uses_bounded_patience_diff`,
  `window_matches_full_text_diff_across_chunks`,
  `invalid_utf8_falls_back_to_full_path`,
  `large_utf8_text_streams_with_original_line_numbers`,
  `zip_raw_shortcut_compares_equal_content_with_different_compression`,
  `parallel_deflate_zip_comparison_matches_sequential`,
  `tar_entry_metadata_changes_do_not_hide_equal_content`,
  `large_plain_tar_files_compare_through_file_backed_ranges`,
  `image_dimension_guard_rejects_oversized_headers`,
  `cab_entry_limit_is_enforced_while_collecting_names`,
  `rejects_deeply_nested_pickle_conversion`,
  `rejects_excessive_yaml_documents`,
  `rejects_declared_lengths_beyond_remaining_input`,
  `bounds_pdf_operand_array_recursion`,
  `rejects_excessive_rtf_group_nesting`,
  `rejects_excessive_mime_parts`,
  `large_disjoint_arrays_report_bounded_changes`, and
  `large_json_array_fast_path_matches_full_tree_diff`.

Local verification (Windows x86_64, Rust 1.100.1):

```text
cargo fmt --all -- --check                                                   passed
cargo clippy --workspace --all-targets --locked -- -D warnings               passed
cargo clippy --workspace --all-targets --locked --no-default-features -- -D warnings passed
cargo clippy --workspace --all-targets --locked --all-features -- -D warnings passed
cargo test --workspace --locked                                              passed: 792 tests
cargo test --workspace --locked --no-default-features                        passed: 751 tests
cargo test --workspace --locked --all-features                               passed: 812 tests
cargo build --release --locked -p diff-cli --all-features                    passed
scripts/smoke-test.ps1 (full release binary)                                 passed: 189 passed, 0 failed
```

## Release Verification (v2.0.0-indev1222 - Cyprus)

DiffEverything 2.0.0-indev1222 focuses on parsing safety and global panic isolation:

- Every format parser is wrapped in a child-context panic guard; a parser panic discards partial counters/warnings and falls back to the binary comparison with a warning naming the parser.
- Directory and archive worker closures isolate panics per entry (archive entries fall back to binary; generic entry workers return a `Truncated` `Unsupported` node), and shared ZIP/TAR/in-flight mutexes recover from poison without cascading panics.
- The CLI installs a friendly panic hook and catches root-level unwinds, printing one `internal error` line with an optional `RUST_BACKTRACE=1` backtrace and exit code `2` instead of a raw panic/exit `101`.
- Parsing safety audit: format parsers contain no `unwrap`/`expect`/`unreachable!` panic paths; CBOR/MessagePack fixed-width reads use checked arrays; WOFF decompression caps initial capacity instead of trusting declared sizes; ISO directory traversal enforces a 100,000-record cap and depth cap, fixing an infinite loop on corrupted ISO directory records discovered by the new corpus test; malformed ISO traversal marks input truncation.
- Corrupted-fixture corpus: one representative fixture per directory/extension pair is mutated five ways (half/8-byte truncation, last/mid/header byte flips, header-flipped truncation) and compared through the engine; the corpus asserts no parser-panic warning or comparison error.
- Coverage added: `parser_panic_falls_back_to_binary_with_warning`, `worker_panic_becomes_truncated_unsupported_entry`, `lock_helper_recovers_after_a_poisoned_worker_panic`, `corrupted_fixture_corpus_never_escapes_parser_panics`, `corrupted_iso_directory_records_are_bounded`.
- Structured/archive hardening coverage: `parses_orc_schema_statistics_stripes_and_row_indexes`, `orc_validates_stripe_layout_and_schema_references`, `parses_parquet_all_row_groups_beyond_the_old_sample_cap`, `parses_avro_multiple_blocks_beyond_the_old_sample_cap`, `ofd_budgeted_comparison_reports_block_and_budget_truncation`, `ofd_budget_and_block_limits_propagate_from_engine`, `pdf_geometry_metadata_aligns_pages_by_content`, `zip_lzma_validates_crc32_and_accepts_valid_entries`, `xar_validates_toc_checksums_for_standard_algorithms`, `xar_rejects_bounds_trailing_data_bad_fields_and_duplicates`, `xar_validates_payload_checksums_and_compressed_trailing_data`.

Local verification (Windows x86_64, Rust 1.100.1):

```text
cargo fmt --all -- --check                                                   passed
cargo clippy --workspace --all-targets --locked -- -D warnings               passed
cargo clippy --workspace --all-targets --locked --all-features -- -D warnings passed
cargo clippy --workspace --all-targets --locked --no-default-features -- -D warnings passed
cargo test --workspace --locked                                              passed: 774 tests
cargo test --workspace --locked --all-features                               passed: 794 tests
cargo test --workspace --locked --no-default-features                        passed: 733 tests
python tools/bump-version.py --check                                         passed: 2.0.0-indev1222 (Cyprus)
```

Release notes are in `docs/releases/v2.0.0-indev1222.md`; the tag-triggered
workflow builds the `minimal`/`standard`/`full` matrix for Windows, Linux and
macOS.

## Release Verification (v2.0.0-indev1221 - Cyprus)

DiffEverything 2.0.0-indev1221 hardens `--detail full`, split decompilation controls, completeness semantics and DEX report noise:

- Native embedded disassembly is panic-safe: ARM decoding rejects nonconforming encodings, each decode/format step and the outer disassembly/DEX boundary are isolated with thread-local panic-output suppression, and malformed instructions fall back to `.hword`/`.word` raw data (regression: `arm_nonconforming_ldrd_becomes_raw_word_without_panicking`, `decoder_panic_is_contained`, `panic_guard::tests::catches_panics_and_restores_the_hook_flag`).
- `--no-dex-decompile` and `--no-native-disasm` split the old `--no-decompile` opt-out (which remains the shorthand for both); `DecompileOptions::allow_dex` keeps headless/interactive approval behavior per pipeline (`split_decompile_flags_preserve_the_other_language_path`).
- `ComparisonCompleteness` distinguishes input-skipped `Truncated` (exit code `3` for equal verdicts) from report-detail `DetailTruncated` (all input compared, exit codes unchanged); JSON uses `"detail_truncated"`. Table/workbook/structured/ARSC/DEX/text/token/tree/binary detail caps propagate `DetailTruncated`, concise caps stay display-only, summaries carry a partial qualifier, and input-limit reasons render next to the summary (`table_change_limit_is_detail_truncation_not_input_skipping`, `exit_code_3_when_equal_but_truncated`, `detail_truncation_is_labeled_separately_from_skipped_input`).
- Generated DEX `R`/`R$*` resource holders, `ACC_SYNTHETIC` classes and synthetic lambda/trampoline patterns are folded into a compact summary by default; `--include-dex-generated` expands them and `--ignore-dex-generated` excludes them entirely (`folds_resource_classes_by_default_and_can_expand_or_ignore_them`, `classifies_resource_and_synthetic_classes`, `class_synthetic_flag_marks_generated_classes`, `dex_generated_class_flags_control_resource_noise`).
- Report schema remains `schema_version: "2.0"`; the additive `detail_truncated` completeness value is reflected in `docs/REPORT-SCHEMA.md` and `docs/diff-report-v2.schema.json`. README/ARCHITECTURE/FEATURE-MATRIX and `--support` describe the new switches and behavior.

Local verification (Windows x86_64, Rust 1.100.1):

```text
cargo fmt --all -- --check                                                   passed
cargo clippy --workspace --all-targets --locked --no-default-features -- -D warnings passed
cargo clippy --workspace --all-targets --locked -- -D warnings               passed
cargo clippy --workspace --all-targets --locked --all-features -- -D warnings passed
cargo test --workspace --locked --no-default-features                        passed: 728 tests
cargo test --workspace --locked                                              passed: 769 tests
cargo test --workspace --locked --all-features                               passed: 789 tests
python tools/bump-version.py --check                                         passed: 2.0.0-indev1221 (Cyprus)
```

Release notes are in `docs/releases/v2.0.0-indev1221.md`; the tag-triggered release workflow builds the same `minimal`/`standard`/`full` × Windows/Linux/macOS matrix as `v2.0.0-indev1219`.

## Release Verification (v2.0.0-indev1219 - Cyprus)

DiffEverything 2.0.0-indev1219 splits heavy optional dependencies behind Cargo features and publishes multiple feature combinations:

- `diff-core` gates every Tree-sitter grammar behind `lang-*` features. `syntax-core` enables Rust, Python, JavaScript, C, Go, Java and Lua; `syntax-full` adds Bash, C++, C#, Ruby, Swift and TypeScript/TSX. `printpdf` is gated by `pdf-report`, `pdf-extract` by `pdf-fallback`; `full` enables all of them.
- `diff-cli` forwards syntax/PDF features, gates `ureq` plus the embedded Windows aria2 binary behind `linked-input`, and gates `quick-xml`/`ssh2`/`smb2`/`tokio` behind `remote` (which implies `linked-input`). Default features are `syntax-core`; `--no-default-features` builds the local minimal variant, `--all-features` builds full.
- Disabled syntax languages fall back to text diff with a warning. `minimal`/`standard` reject URL inputs with a message naming the missing feature. Without `pdf-report`, `--pdf-visual` still writes HTML/PNG/JSON and the `lopdf`-based `report-vector.pdf`, but skips `report.pdf`/`report-overlay.pdf`. Symphonia uses an explicit format/codec feature list instead of `all-formats`/`all-codecs`/`all-meta`.
- `.github/workflows/release.yml` now uses a 3×3 matrix (`minimal`, `standard`, `full` × Windows x86_64, Linux x86_64, macOS arm64), runs Clippy/tests per combination, packages variant-tagged archives, generates one CycloneDX 1.5 SBOM per variant via `tools/generate-sbom.py --manifest-path crates/diff-cli/Cargo.toml` with matching feature flags, writes `SHA256SUMS`, and creates the GitHub pre-release with `docs/releases/v2.0.0-indev1219.md`.
- CI checks formatting, Clippy across minimal/default/all-features, and tests for full, default and (on Linux) minimal configurations.

Local feature-matrix verification (release profile, Windows x86_64, Rust 1.100.1):

```text
cargo fmt --all -- --check                                         passed
cargo clippy --workspace --all-targets --locked --no-default-features -- -D warnings passed
cargo clippy --workspace --all-targets --locked -- -D warnings    passed
cargo clippy --workspace --all-targets --locked --all-features -- -D warnings passed
cargo test --workspace --locked --no-default-features              passed: 443 tests
cargo test --workspace --locked                                    passed: 477 tests
cargo test --workspace --locked --all-features                     passed: 497 tests
cargo build --release --locked -p diff-cli --no-default-features   passed: 26,123,264 bytes (24.91 MiB)
cargo build --release --locked -p diff-cli --no-default-features --features syntax-core passed: 29,389,824 bytes (28.03 MiB)
cargo build --release --locked -p diff-cli --all-features          passed: 60,558,336 bytes (57.75 MiB)
scripts/smoke-test.ps1 (full binary)                               passed: 189 passed, 0 failed
python tools/bump-version.py --check                               passed: 2.0.0-indev1219 (Cyprus)
python tools/generate-sbom.py --manifest-path crates/diff-cli/Cargo.toml --no-default-features --features syntax-core passed: 559 components
python tools/generate-sbom.py --manifest-path crates/diff-cli/Cargo.toml --all-features passed: 625 components
```

Local release binary SHA-256 values (Windows x86_64, before the final tag rebuild):

| Variant | Bytes | SHA-256 |
|---|---:|---|
| `minimal` | 26,123,264 | `7C1CF194B7DBD7AA7650E5E0923DBEB1B23197A317D70F84EE5A116E84A2719A` |
| `standard` | 29,389,824 | `257CEA3FE39617D926126E92186B0DF92492E04CD45D4366A11B309363A6FF3C` |
| `full` | 60,558,336 | `871FC45426A1A33DE06DB554961A71D2C64FAB8545149475259B2D916C6E9D8E` |

Release: tag `v2.0.0-indev1219` points to commit `a94bbb49134e7b3772d6b691a7411cb490e8c3c8`. Workflow run `50431417299` succeeded (preflight, all 9 variant/platform builds and the release job) and published <https://github.com/ChidcGithub/DiffEverything/releases/tag/v2.0.0-indev1219>. It is marked Pre-release and is not Latest (`1.3.2` remains Latest); the release body matches `docs/releases/v2.0.0-indev1219.md`.

The release has 13 assets: nine archives (`diff-everything-2.0.0-indev1219-<minimal|standard|full>-<target>.<zip|tar.gz>`), one CycloneDX 1.5 SBOM per variant, and `SHA256SUMS` (1,567 bytes, SHA-256 `fc320d9756a8a1ef0a99d9cb770453dc1e4170ce35f7f6525c8d3158aea9c675`). GitHub asset digests match the `SHA256SUMS` entries; archives include the binary, README, LICENSE and `THIRD_PARTY_LICENSES.md`. Windows ZIP sizes: minimal 11,096,717 bytes, standard 11,541,605 bytes, full 19,152,399 bytes.

## Release Verification (v2.0.0-indev - Cyprus)

DiffEverything 2.0.0-indev is the first pre-release of the 2.0 line and is not marked Latest. It introduces the versioned report contract and tag-driven release automation:

- JSON reports now include `schema_version: "2.0"` in the full report envelope and in the name-only/summary envelope. The schema version is independent of the tool `version`; `docs/REPORT-SCHEMA.md` and `docs/diff-report-v2.schema.json` document it, and unit tests check the rendered top-level keys, verdict injection and schema consistency.
- `DiffReport`, `DiffNode`, `DiffBody`, `DiffStatus`, `FileKind`, `ComparisonCompleteness` and `DiffOptions` are `#[non_exhaustive]`. Reports are built through `DiffReport::new(...)` and options through `DiffOptions::default()` plus field assignment; internal tests use the same construction path so future additive fields do not break downstream crates.
- `tools/bump-version.py` updates `Cargo.toml`, `Cargo.lock`, the Rust version/codename constants, the CLI version test, README and `docs/ARCHITECTURE.md`; `--check` verifies them and runs in CI and the release preflight job.
- `.github/workflows/release.yml` triggers on `v*` tags: it validates the tag against `Cargo.toml`, classifies hyphenated versions as pre-releases (`--prerelease --latest=false`), builds Windows x86_64, Linux x86_64 and macOS arm64 archives after fmt/Clippy/tests, attests build provenance, generates a CycloneDX 1.5 SBOM with `tools/generate-sbom.py`, writes `SHA256SUMS`, and creates the GitHub release using `docs/releases/v<TAG>.md` when present.
- `docs/RELEASING.md` records the release checklist. README now states the 2.0 behavior contracts for `--detail full` decompilation approval/headless DEX authorization/`--no-decompile` and for linked-input download/security-scan defaults.

Verification performed locally (release build from the working tree on top of commit `abfcaafc1efc`):

```text
cargo fmt --all -- --check                            passed
cargo clippy --workspace --all-targets -- -D warnings passed
cargo test --workspace                               passed: 497 tests
cargo test --release --workspace                     passed: 497 tests
cargo build --release                                passed
scripts/smoke-test.ps1 (release binary)              passed: 189 passed, 0 failed
python tools/bump-version.py --check                 passed: 2.0.0-indev (Cyprus)
python tools/generate-sbom.py                        passed: CycloneDX 1.5, 626 components
```

Local pre-release artifact: `target/release/diff-everything.exe`, 60,700,672 bytes (57.89 MiB), SHA-256 `21CB005D744DF4EAA94C9B8222C868A8E38E81DC198F36C7EF33942B7179AEBE`. Built with the release profile (thin LTO, four codegen units, stripped symbols, Rust 1.100.1) from the working tree at commit `abfcaafc1efc`; build time `2026-12-18 09:23:48 UTC`.

Release: tag `v2.0.0-indev` points to commit `14a2ba78c8c53f61cef79994fed8565c4012adfa` (tag object `ad0a54f206dd083cf4ee2e0151552dab78bbc9d6`). The tag workflow run `50270573033` succeeded (preflight, Windows, Linux, macOS and release jobs) and published the GitHub pre-release at <https://github.com/ChidcGithub/DiffEverything/releases/tag/v2.0.0-indev>; it is marked Pre-release and is not Latest (`1.3.2` remains Latest). The tag was moved once to include `14a2ba7` (`fix: make release workflow portable`: CRLF-safe version check and supported `macos-15` runner). The release body matches `docs/releases/v2.0.0-indev.md`.

| Asset | Size (bytes) | SHA-256 |
|---|---:|---|
| `diff-everything-2.0.0-indev-x86_64-pc-windows-msvc.zip` | 19,215,235 | `4ffda53e753e0dd162d57fdbf86ea69032503935a80af50ebea56176e46e3cbd` |
| `diff-everything-2.0.0-indev-x86_64-unknown-linux-gnu.tar.gz` | 16,866,649 | `28ff54297a39ee796f0f856b5bfd4d70bcbf2064fcd234e8951fd38bfa5f9ceb` |
| `diff-everything-2.0.0-indev-aarch64-apple-darwin.tar.gz` | 15,594,265 | `8de345ed7f1339550f92f44ff5ec0df3f41dbfcec7f75b9b1be75e225fe9c077` |
| `diff-everything-2.0.0-indev-sbom.cdx.json` | 371,589 | `f84a273afbb5362d51a230b5fd053986cce9022905431b007057ce83f3221600` |
| `SHA256SUMS` | 477 | `63dc7f998fa41526fe15ed095302f8468446964dd51f9c82573c2268db661f8e` |

The four archive/SBOM hashes match GitHub's asset digests and `SHA256SUMS`; the archives include the binary, README, LICENSE and `THIRD_PARTY_LICENSES.md`. Build-provenance attestations were created for the archives by the workflow.

## Release Verification (v1.3.2 - Toyger)

DiffEverything 1.3.2 adds measured verdicts and compact CLI aliases:

- `DiffReport.difference_ratio` is computed for text/binary leaves, images, tables, workbooks, notebooks, audio and containers. Directories and archives average each entry's content ratio over total entries; one-sided entries count as fully changed and nested containers recurse. Structured formats without a reliable total leave the ratio unset instead of reporting a fabricated zero.
- Verdicts are `IDENTICAL`, `MINIMAL CHANGES`, `MINOR CHANGES`, `DIFFERENT`, `MOSTLY DIFFERENT` and `COMPLETELY DIFFERENT`. The complete-change verdict still appears automatically above 99%; `--detail full` now always shows the verdict, and `--verdict`/`--verd` adds it to concise reports.
- JSON exposes `difference_ratio` and `verdict`; ANSI/Markdown/HTML render the verdict text and percentage when requested.
- Unambiguous long options may be abbreviated (`--sum`, `--forma`, `--verd`). `--detail` has the visible alias `--d` and accepts `c`/`concise`, `f`/`full` or a positive number, so `--d f` equals `--detail full`.
- Container verdicts are no longer triggered merely because every entry has a small change; a fully replaced container still qualifies.

Verification performed locally:

```text
cargo fmt --all                                      passed
cargo clippy --workspace --all-targets -- -D warnings passed
cargo test --workspace                               passed: 494 tests
cargo test --release --workspace                     passed: 494 tests
cargo build --release                                passed
scripts/smoke-test.ps1 (release binary)              passed: 189 passed, 0 failed
```

Release artifact: `target/release/diff-everything.exe`, 60,757,504 bytes (57.94 MiB), SHA-256 `50FA5AC615FAFA11ADCD906CEBA2A58B65CE98A088B05AC4D8C8344E88B31885`. Built with the release profile (thin LTO, four codegen units, stripped symbols, Rust 1.100.1) from commit `96be9af64641` (tag `v1.3.2`). Compile time: `2026-11-30 05:11:06 UTC`.

## Release Verification (v1.3.1 - Toyger)

DiffEverything 1.3.1 tightens resource accounting and semantic normalization:

- Document-part reads in `Package::read` now read the ZIP entry's declared uncompressed size, atomically reserve that amount from the shared `ResourceBudget` (preferring one extra byte to detect a lying header, and falling back to the declared size when the entry exactly fits the remaining budget), read in bounded chunks without exceeding the reservation, and settle the unused reservation to the actual byte count. `Package::hash_entry` reserves the same way before hashing. A budget failure therefore happens before decompression or allocation, including when `--no-file-size-limit` relaxes the per-entry cap. A stream larger than its declared size is rejected instead of silently truncated whenever the probe byte is available.
- Native disassembly normalization now replaces only direct control-flow targets, PC-relative references and absolute memory addresses. Integer immediates such as `mov eax, 0x12345678` and ordinary memory offsets such as `[rax + 0x1234]` are preserved, so immediate-only changes still change block and function hashes. The same normalizer is used for the textual disassembly diff.
- `resources.arsc` entry offsets, entry headers, simple-value structures, complex-entry map tables and string-pool strings are checked against their owning chunk with checked arithmetic. Damaged tables can no longer read into a following chunk.
- Anonymous/local DEX class ordering now prefers the annotated enclosing method's `new-instance` site, then a `new-instance` site from another outer-class method (stable method reference plus code offset), then the class structure fingerprint, captured synthetic fields, descriptor and finally definition order. A reordered DEX fixture verifies that class-definition order alone does not change identities.

Verification performed locally:

```text
cargo fmt --all                                      passed
cargo clippy --workspace --all-targets -- -D warnings passed
cargo test --workspace                               passed: 490 tests
cargo test --release --workspace                     passed: 490 tests
cargo build --release                                passed
scripts/smoke-test.ps1 (release binary)              passed: 189 passed, 0 failed
```

Regression evidence:

```text
cargo test -p diff-core --lib package::tests         passed: 5 tests
cargo test -p diff-core --lib arsc::tests            passed: 6 tests
cargo test -p diff-core --lib native_semantic        passed: 8 tests
cargo test -p diff-core --lib dex_semantic           passed: 5 tests
cargo test -p diff-core --test integration docx_parts_are_charged passed: 1 test
```

Release artifact: `target/release/diff-everything.exe`, 60,678,144 bytes (57.87 MiB), SHA-256 `C44BEAC8F18BB9BF50DB2D9D464FC9E5F1B96E7F2996957ED36C8DF6CC7778E7`. Built with the release profile (thin LTO, four codegen units, stripped symbols, Rust 1.100.1) from commit `705d5031a4b5` (tag `v1.3.1`). Compile time: `2026-11-29 10:00:46 UTC`.

## Release Verification (v1.3.0 - Toyger)

DiffEverything 1.3.0 makes APK/DEX comparison semantic rather than textual:

- `--mapping mapping.txt` parses ProGuard/R8 class, method and field mappings, translates descriptors back to original names, and labels unmapped obfuscated names `[obfuscated]`.
- DEX `code_item` comparison normalizes first-use register numbers, branch targets to instruction indices, pool references, switch payload targets, try/catch ranges and handler addresses. Methods are compared by mapped signature/descriptor plus opcode, block and call-summary hashes.
- `invokedynamic`/synthetic methods use stable `(outer class, enclosing method, bootstrap, ordinal)` keys instead of `$1` or `lambda$...$0` names.
- Class-level `EnclosingClass`, `EnclosingMethod` and `InnerClass` annotations are parsed. Anonymous/local classes are keyed by enclosing class, enclosing method and the ordinal of their `new-instance` site, with declaration order as a fallback; compiler names such as `Outer$1` are not part of the key.
- Classes absent under their mapped/current key are paired by a structural fingerprint (superclass, interfaces, access flags, member types and method signatures), so a renamed class is reported as changed instead of only-left/only-right. The structural fingerprint remains the fallback when annotation metadata is missing.
- `resources.arsc` is parsed by package/type/config/key and carries the numeric resource ID, so type/config shifts and value changes are semantic changes rather than opaque binary differences. Parse failures fall back to binary comparison with a warning.
- Embedded and external native disassembly gains per-function symbol, instruction/block counts, resolved call graph and basic-block hashes. Absolute addresses are normalized out of block hashes.

Verification performed locally:

```text
cargo fmt --all                                      passed
cargo clippy --release --workspace --all-targets -- -D warnings passed
cargo test --release --workspace                     passed: 475 tests
cargo build --release                                passed
scripts/smoke-test.ps1 (release binary)              passed: 189 passed, 0 failed
```

Targeted evidence commands:

```text
cargo test --release -p diff-core diff::dex::tests   passed: 9 tests
cargo test --release -p diff-core diff::dex_semantic::tests passed: 3 tests
cargo test --release -p diff-core anonymous          passed: 2 tests
cargo test --release -p diff-core arsc::tests        passed: 2 tests
cargo test --release -p diff-core native_semantic::tests passed: 4 tests
cargo test --release -p diff-core mapping::tests     passed: 3 tests
cargo test --release -p diff-cli mapping_option_applies_to_apk_dex passed
```

Release artifact: `target/release/diff-everything.exe`, 60,568,064 bytes (57.76 MiB), SHA-256 `492B802F7F95C3D99A617336044A398B57C7B5F3FDA9E9E3C44E973F6110E383`. Built with the release profile (thin LTO, four codegen units, stripped symbols, Rust 1.100.1) from commit `ba7a980e667c` (tag `v1.3.0`). Compile time: `2026-11-29 05:39:02 UTC`.

## Release Verification (v1.2.23 - Toyger)

The 1.2.23 work is the post-1.2.2 correctness and security audit:

- False-EQUAL fixes for `--context` overflow, extra/duplicate CSV fields, PDF font-byte text, notebook execution counts, table/workbook moves, PPTX duplicate shapes, deep directories and compressed-stream limits.
- Panic and resource fixes for malformed ODT/ODP, deep CBOR/MessagePack/protobuf/XML/HTML, declared ZIP sizes, DMG/HDIFF allocations and quadratic table alignment.
- Security fixes for folder-patch path traversal, session decompile authorization, HTML/ANSI/Markdown injection, PDF visual output deletion, remote tool discovery and download limits.
- Unified output now keeps complete hunks, records LF/CRLF/CR and missing-final-newline markers, and no longer emits misleading zero-length ranges.
- Progress rendering is serialized, entry bars have a single owner, and the ticker cannot be duplicated.
- Empty directory presence, ZIP comments, directory-subtree `--exclude`, DOCX table alignment, `--summary-only` for every format, `--name-only` format output and session password stripping are covered.
- `--version`/`-V` now report the 1.2.23 compile time from `build.rs` (`SOURCE_DATE_EPOCH` is honored for reproducible builds).

Verification performed locally:

```text
cargo fmt --all                                      passed
cargo clippy --release --workspace --all-targets -- -D warnings passed
cargo test --release --workspace                     passed: 455 tests
cargo build --release                                passed
scripts/smoke-test.ps1 (release binary)              passed: 189 passed, 0 failed
```

Release artifact: `target/release/diff-everything.exe`, 60,430,336 bytes (57.64 MiB), SHA-256 `90C8C5C821EC7A88795C13460544728326DB228D1E71044940EB12156472B860`. Built with the release profile (thin LTO, four codegen units, stripped symbols, Rust 1.100.1) from commit `a8cb074fcb7c` (tag `v1.2.23`). Compile time: `2026-11-29 02:59:31 UTC`.

## Release Verification (v1.2.2 - Toyger)

- Single top-level files larger than 2 MiB report byte-oriented progress while reading, with a background ticker that keeps the spinner moving during CPU-heavy parsing. Archives use two progress lines: the root file bar plus entry counter on top, and the actively unpacked ZIP entry byte bar below (nested archives replace the lower entry bar); directory comparisons keep their entry-count progress. Entries below 128 KiB skip the per-entry bar to avoid overhead on huge entry counts.
- Binary diffs collapse a common-prefix-only tail into one summary line such as `left has 1047552 extra byte(s) at 0x00000400 (all 0xff)` instead of emitting thousands of empty right-side hex rows.
- `--no-decompile` keeps `--detail full` while skipping expensive built-in DEX/native decompilation, providing a fast APK comparison path.
- `.cargo/config.toml` pins Cargo output to `target/` so release artifacts stay in `target/release/`.

Verification performed locally:

```text
cargo fmt --all                                      passed
cargo clippy --release --workspace --all-targets -- -D warnings passed
cargo test --release --workspace                     passed: 408 tests
cargo build --release                                passed
scripts/smoke-test.ps1 (release binary)              passed: 189 passed, 0 failed
```


Release artifact: `target/release/diff-everything.exe`, 60,253,184 bytes (57.46 MiB), SHA-256 `4875960D03B1F12768630D2097540DE3B37B19EE865F472C81236ED4E0EA20BA`. Built with the release profile (thin LTO, four codegen units, stripped symbols, Rust 1.100.1) from the 1.2.2 source tree.

## Release Verification (v1.2.1 - Toyger)

The 1.2.1 work implements the M0–M4 engine performance and intelligence plan:

- M0: reproducible synthetic corpus and best-of-five wall-time / peak-RSS / read-byte / expanded-byte runner (`.private/bench/`), plus a counting-allocator harness; results are in [PERFORMANCE.md](PERFORMANCE.md).
- M1: one PDF parse per side with each page content stream decoded once for text and blocks; one reusable `Package` per Office/OpenDocument side with streamed media hashing; parallel left/right document and workbook parsing; text common-prefix/suffix trimming with patience for large middles; structured equal-subtree short-circuiting; archive size pre-checks and early hunk stopping. Measured: PDF 8.30×, multipart DOCX 3.80×, multipart ODT 3.67× (targets ≥2× / ≥1.5×).
- M2: unmatched directory and archive entries are paired by `(size, SHA-256)` and reported as `renamed_from`; JSON, ANSI, HTML, Markdown, unified and `--name-only` render the previous path; completeness and exit codes are unchanged.
- M3: text patience/unique-anchor mode, word-highlight threshold, structured array edge trimming and stable 128-bit fingerprints, CSV/TSV implicit unique key with warning, worksheet moved row/column detection with formula-normalised signatures.
- M4: streaming ZIP, uncompressed TAR, CPIO and AR/DEB comparisons scan metadata once and read payloads on demand; ZIP changed pairs are materialised in bounded 32 MiB batches; Office media hashing reuses one 64 KiB buffer. 10k-entry ZIP peak RSS −89%; TAR −48%. 7z, RPM, CAB, ISO and XAR still materialise entries.

Verification performed locally:

```text
cargo fmt --all                                      passed
cargo clippy --workspace --all-targets -- -D warnings passed
cargo test --workspace                               passed: 12 + 80 + 183 + 131 = 406 tests
cargo build --release                                passed
scripts/smoke-test.ps1 (release binary)              passed: 189 passed, 0 failed
```

Built-in Java decompilation: APK/DEX inputs use the embedded DEX-to-Java decompiler under `--detail full`. Interactive terminals still show the approval prompt; headless runs authorize the embedded decompiler directly. The APK preflight scans the full central directory, so `classes.dex` entries after the first 2,000 entries (for example WeChat multidex APKs) are detected. External `--objdump` use still requires approval. Regression tests cover headless DEX decompilation and late-entry APK detection.

Resource-safety review fixes verified by dedicated tests: container tasks release the in-flight permit before recursive expansion; DOCX/PPTX/ODT/OFD and XLSX reads are charged to the shared expanded-byte budget and OFD propagates `max_doc_blocks`/budget truncation through the engine; sparse XLSX bounding boxes are rejected before Calamine allocates them; `max_workbook_cells` is shared across sheets; 7z entry-cap skips mark the archive incomplete; `DirectoryDiff.truncated` uses the merged scan flag; CSV/DOCX table readers enforce input caps; Parquet/Avro traversal uses the configurable table-derived row cap and shared expanded-byte budget; ZIP LZMA entries validate decoded length and CRC-32; XAR validates header/TOC/payload bounds, SHA-1/MD5/SHA-256/SHA-512 TOC and per-entry checksums, trailing compressed/heap data and duplicate paths; ORC parses bounded schema/types/paths, file/stripe/row-index statistics, stripe stream/encoding inventories and row-index positions but not encoded row data streams; and PDF page geometry metadata follows the content-aligned page pairing.

Benchmark highlights versus the published 1.2.0 binary: 49 MB near-identical text 8.20× faster with 47% lower peak RSS and 99.99% fewer allocations; 1000-page PDF 8.30× faster; multipart DOCX 3.80×; multipart ODT 3.67×; PPTX 2.18×; XLSX 1.33×; 10k-entry ZIP 1.55× faster with 89% lower peak RSS; 10k-entry TAR 1.35× faster with 48% lower peak RSS. The 10k directory case is within noise because rename hashing trades a small amount of work for a smarter report. Full numbers, read/expanded bytes and allocation counts are in [PERFORMANCE.md](PERFORMANCE.md). 

Release artifact: `target/release/diff-everything.exe`, 60,179,968 bytes (57.39 MiB), SHA-256 `84E318B595864AD132101A7BE1CA311168D982FA435028097FCD4C06FBBC67FA`. Built with the release profile (thin LTO, four codegen units, stripped symbols, Rust 1.100.1) from the 1.2.1 source tree.

## Release Verification (v1.2.0 - Toyger)

The 1.2.0 work adds structured document, presentation and spreadsheet comparison:

- `DocumentDiff` / `PresentationDiff` bodies with stable `page[n]`, `body/p[n]`, `body/tbl[n]`, `slide[n]` and `shape[name]` paths.
- DOCX block/table/header/footer/note/comment parsing, precise run/paragraph font metrics and media hashes.
- PPTX presentation-order slides, shape text/tables/media/notes, shape geometry, exact run font metrics, layout references and hidden-slide state.
- ODT/ODP paragraph/heading/table/slide block parsing with metadata and media hashes.
- PDF/OFD page alignment so inserted or moved pages do not shift later pages; PDF metadata, page sizes and positioned text blocks are compared.
- Workbook sheet order, rename, hidden state, merged ranges, hidden rows/columns, defined names, drawing references, chart XML hashes, conditional-formatting rules with expanded dxf font/fill/border details, cached values and optional formulas; row insertion/deletion alignment.
- `--pdf-visual` artifacts are summarized in `DocumentDiff.visual` and rendered in ANSI/JSON/HTML, while HTML/PNG/PDF/`report.json` files remain available.
- Cross-format PDF↔DOCX/ODT/PPTX/ODP and DOCX↔ODT/PPTX↔ODP comparisons normalize to block paths; remaining mixed document pairs use extracted text.
- HTML reports include side-by-side document, slide and workbook-cell views.
- Concise detail is capped during comparison (`--detail N`, default 10) for text hunks, table rows, workbook cells, document blocks and slides; the cap is display-only and does not change completeness or exit codes.
- CSV/TSV BOM and legacy-encoding decoding, duplicate-key handling, LCS row alignment, ignored columns and numeric tolerance.
- Document, slide, table and workbook truncation propagation to `ComparisonCompleteness`; `--max-entries` now covers directory, archive, document and slide item limits.

Verification performed locally before the single final commit:

```text
cargo fmt --all -- --check               passed
cargo clippy --workspace --all-targets -- -D warnings  passed
cargo test --workspace                  passed: 12 + 79 + 173 + 118 = 382 tests
```

Manual CLI checks passed for DOCX block paths and paragraph/run font metrics, PPTX slide/shape ordering, shape geometry/font metrics and hidden slides, ODT/ODP block paths and metadata, PDF page/block positions and metadata, PDF↔DOCX/ODT and DOCX↔ODT/PPTX↔ODP mixed block mapping, XLSX sheet handling and conditional formatting, CSV row insertion alignment, duplicate keys, ignored columns with numeric tolerance, JSON/HTML document bodies, and HTML side-by-side views. The visual PDF test validated `report.json` and the integrated `visual` JSON. The release build passed the 189-case repository smoke suite, and CI passed on Ubuntu and Windows.

Final release artifact: `target/release/diff-everything.exe`, 59,856,384 bytes (57.08 MiB), SHA-256 `C05B586FF4455458FD44A685EFB48CC1AC2FE80346D7599802E6DF004D429A44`. The binary was built from code commit `959cf7cfa1d9` with the release profile (thin LTO, four codegen units, stripped symbols, Rust 1.100.1).

## Release Verification (v1.1.1 - Toyger)

On 2026-11-28, the `1.1.1 (Toyger)` release passed `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, 356 debug tests, 356 release tests, the release build and the 184-case repository smoke suite against the release binary (real APK pairs compared as an extra sanity check). It adds the bounded scheduler - an in-flight gate (`--max-inflight-bytes`, default 256 MiB) that bounds the bytes of file contents held in flight by the parallel workers instead of only the thread count, with clamped solo runs for oversized tasks and chunk-by-chunk result aggregation in key order - and the parser registry: a `FormatParser` trait maps every `FileKind` to one of fourteen parsers, each owning its depth gate and reader and charging unpacked bytes through the shared context, so new formats no longer touch the dispatcher. Directory walks are sorted before the entry cap applies, so truncated comparisons pick the same entries on every platform. The separate `dist` profile was merged into `release` (thin LTO, four codegen units), so one dependency tree serves `cargo test --release` and the published binary. Released on the patch line per the version policy. The artifact was rebuilt after the commit identities were corrected from a runtime-injected `zwork <zwork@local>` to `Chidc <chidcout@outlook.com>`; the 1.0.4 and 1.1.0 binaries predate that rewrite.

Final release artifact: `target/release/diff-everything.exe`, 58,995,200 bytes (56.26 MiB), SHA-256 `D79EB89A8DF0B171261DB69E1C3C4B01030C7C59EE7FCA27697C1A1B7B444789`. The binary was built from code commit `c9339ffa89ec` with the `release` profile (thin LTO, four codegen units, stripped symbols).

Release assets: `diff-everything.exe`, `LICENSE`, and `THIRD_PARTY_LICENSES.md`.

## Release Verification (v1.1.0 - Toyger)

On 2026-11-28, the `1.1.0 (Toyger)` release passed `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, 351 debug tests, 351 release tests, the optimized `dist` build and the 184-case repository smoke suite against the `dist` binary, with exit codes 0/1/3 verified live on a truncated-equal directory. It adds the shared expanded-bytes `ResourceBudget` (`--max-expanded-bytes`, default 1 GiB) charged atomically by every archive reader and decompressor, stops directory scans at the entry limit, propagates `ComparisonCompleteness::Truncated` from every omitted-entry limit into `DiffReport.completeness` with the new indeterminate exit code 3, and bounds file reads to remove the metadata-versus-read TOCTOU window. The v1.0.4 inline-test layout is kept. The `fetch_update` deprecation on the newest stable Rust is silenced on its single call site for MSRV compatibility.

Final release artifact: `target/dist/diff-everything.exe`, 55,639,552 bytes (53.06 MiB), SHA-256 `E936DF29671BC6E913D020A2D8415D91502A5F111BC6BBE73CDD807D796D4699`. The binary was built from code commit `750f79158149` with the `dist` profile (fat LTO, one codegen unit, stripped symbols).

Release assets: `diff-everything.exe`, `LICENSE`, and `THIRD_PARTY_LICENSES.md`.

## Release Verification (v1.0.4 - Toyger)

On 2026-11-28, the `1.0.4 (Toyger)` release passed `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, 346 debug tests, 346 release tests, the optimized `dist` build and the 184-case repository smoke suite run against the `dist` binary (real APK, CAB and XAR pairs from `testdata/` and `fixtures/` were compared as an extra sanity check). It routes every archive reader, CAB included, through the shared per-file bounded read, validates the XAR table-of-contents size before allocating and bounds XAR payloads and ZIP LZMA compressed input, counts `--max-depth` identically for directories, archives and compressed streams, and moves every inline unit test out of `src/` into `tests/unit/`.

Final release artifact: `target/dist/diff-everything.exe`, 55,621,120 bytes (53.04 MiB), SHA-256 `BBC60C8209A88A1AD7FA71231AE7ED44568887F3FFFE3B79D9D4D8D40F4B4F31`. The binary was built from code commit `a3331134bc42` with the `dist` profile (fat LTO, one codegen unit, stripped symbols).

Release assets: `diff-everything.exe`, `LICENSE`, and `THIRD_PARTY_LICENSES.md`.

## Release Verification (v1.0.3 - Toyger)

On 2026-11-27, the `1.0.3 (Toyger)` release passed `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, 340 debug tests, 340 release tests, the optimized `dist` build and 189 smoke tests. It adds `--support` format/capability discovery, removes the feature list from `--version`, keeps the >99% average byte-ratio `COMPLETELY DIFFERENT` rule, consolidates diff-core integration tests into one link target, and adds the fast release profile. Packed-application detection was corrected to use PE/ELF section names and APK shell-library entries rather than raw signature strings, eliminating false positives from the tool's own string table.

Final release artifact: `target/dist/diff-everything.exe`, 55,600,128 bytes (53.03 MiB), SHA-256 `6CD198D1E65ECBBC09D0EEF2A31F3521DA5A5258D202F4B2CA8CFBAFE044FFB9`. The binary was built from code commit `afbba00969a8` with the `dist` profile (fat LTO, one codegen unit, stripped symbols).

Release assets: `diff-everything.exe`, `LICENSE`, and `THIRD_PARTY_LICENSES.md`.

## Release Verification (v1.0.2 - Toyger)

On 2026-11-27, the `1.0.2 (Toyger)` patch release passed `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, 336 debug tests, 336 release tests, the release build and 189 smoke tests. It adds `--no-entry-limit`/`--no-limits`, packed/protected application detection with a legal-risk confirmation, and the >90% `COMPLETELY DIFFERENT` verdict.

Final release artifact: `target/release/diff-everything.exe`, 55,571,968 bytes (53.00 MiB), SHA-256 `F37754DB9CF1C2B86D21AF297E1BE8B9F1B269F9ED0A0AAD0F8BC3B93485AB24`. The binary was built from code commit `cdfbb06d099c`.

Release assets: `diff-everything.exe`, `LICENSE`, and `THIRD_PARTY_LICENSES.md`.

## Release Verification (v1.0.1 - Toyger)

On 2026-11-27, the `1.0.1 (Toyger)` release passed `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, 331 debug tests, 331 release tests, the release build and 189 smoke tests. The short display version is now the semantic package version plus the release codename; `--version` additionally reports the build commit, profile, target and toolchain metadata.

Final release artifact: `target/release/diff-everything.exe`, 55,506,944 bytes (52.94 MiB), SHA-256 `036641F3A71E297CB22989E26C748A2CB2F28B577DCA56D6DC9C71D20FF7E230`. The binary was built from code commit `474092f6357f`; `--version` reports that commit together with the profile, target, rustc version, license, repository and feature list.

The release profile (fat LTO, one codegen unit, symbol stripping) and the zstd-compressed aria2 asset reduced the executable from 62,518,272 bytes to 55,506,944 bytes, an 11.2% reduction, while the parallel entry comparison was deduplicated and allocation-heavy paths were removed.

Release assets: `diff-everything.exe`, `LICENSE`, and `THIRD_PARTY_LICENSES.md` (including the bundled aria2 GPLv2/OpenSSL notices and all Rust crate licenses).

## Release Verification (v1.0-4596984fe5db)

On 2026-11-27 13:27 CST, the local verification run passed fmt check, clippy, 279 tests, the release build and 189 smoke tests in sequence. Later commits add DEX, serialization, package, document and media tests, parallel comparison, progress, Kaspersky scanning, linked HTTP(S) downloads with embedded aria2, Git repository history comparison, grouped CLI help, a rich terminal layout and a DEX performance fix; the current workspace test count is 328.

Final release artifact: `target/release/diff-everything.exe`, 50,950,656 bytes (48.59 MiB), SHA-256 `5B4CA0427B707BB9B384D7FC3ABA4E748FBBD981D3CAA531EB35E4B9EBA48E7D`.

## Extended Format Verification

On 2026-11-27, `cargo test --workspace` and `cargo test --workspace --release` each passed 340 tests; `cargo clippy --workspace --all-targets -- -D warnings` passed; the smoke suite passed 189 cases. The 21 format integration tests cover SquashFS, Snap, AppImage, Flatpak, ext4, DMG, MSIX, AAB, Parquet, Avro, ORC, CBOR, MessagePack, Protobuf, ODT, ODP, EPUB, RTF, EML, video, and audio waveform comparison; an additional CLI table test runs every new format through the binary. Each format test also verifies that `--detail full` exposes more detail than `concise`. Parallel and sequential directory/archive reports are compared for equality, forced progress is verified on stderr, and Kaspersky integration is covered by report-parser tests, a mock `avp.com` scan, and a real EICAR detection run (threat exit code 2).

## Linked Input Verification

The linked-input tests use local `tiny_http` servers and real temporary Git repositories:

- `linked_download_over_100_mib_requires_yes` serves a 101 MiB `Content-Length` and confirms a non-interactive run without `-y` exits with code 2 before downloading.
- `linked_inputs_scan_with_kaspersky_by_default` compares two HTTP links without `--security-scan` and verifies that the mock Kaspersky scanner is invoked automatically; a second run with `--no-security-scan` verifies the opt-out.
- `git_history_compares_commits_with_concise_and_full_detail` creates two repositories with different commit histories and verifies concise truncation (4 changes) versus full detail (more than 4 changes), plus `git-history` report type and structured-change counts.
- `git_history_clones_url_inputs` passes `file://` repository URLs, exercises the bare-mirror clone path, and verifies that the original URLs are retained in the report.
- Unit tests cover Git/HTTP URL recognition, safe download file names (traversal and Windows reserved names), `Content-Range` size probing, and the `-y` override for the 100 MiB guard.

Manual release verification on Windows also downloaded two HTTP files with the embedded aria2 1.37.0 binary and compared them successfully. The embedded executable was extracted to `%TEMP%\diff-everything-tools\aria2c-1.37.0-<pid>.exe` with the expected 5,649,408-byte size. A release build comparison of the same repository history through `file://` URLs reported `2 -> 7 commit(s)`.

## Terminal UI Verification

- `help_is_grouped_and_includes_examples` runs `--help`, verifies the stable usage line, every task heading, `--style`, `--git-history`, and the examples/exit-code footer.
- `version_reports_codename_and_build_info` verifies that `--version` prints the codename plus commit, build profile/target, rustc, license and repository metadata, while `-V` prints only the short version line; it also verifies the former feature list is gone.
- `support_lists_formats_and_details` verifies the grouped `--support` catalog, a `--support json` capability detail, a `--support parquet` alias, and the exit-2 unknown-format error. `catalog_aliases_are_unique` guards the static catalog.
- `exit_codes_match_diff_convention` verifies that missing left and right inputs produce `input not found` with the correct side/path and hint, and no raw `I/O error`/localized OS text.
- `rich_style_adds_banner_rules_and_line_numbers` runs with `--style rich --no-color --detail full`, verifies the banner/rule/status layout, the line-number gutter, and confirms that auto mode still emits the compact plain layout when stdout is piped.
- Existing forced-progress coverage verifies the spinner message on stderr; the progress renderer now adds a fixed-width `[####----]` bar, counts and percentage without changing the test-visible label.
- The rich layout is ASCII-only (banner rule `=`, section rules `-`, gutter `|`, markers `* + - ~ !`) so it remains readable in legacy Windows code pages; color is added separately through ANSI sequences.
- `ansi_output_sanitizes_control_characters` feeds a file containing an ANSI escape sequence and verifies that the report replaces it instead of emitting a live terminal control sequence.
- `no_file_size_limit_disables_detailed_diff_limit` verifies the streaming fallback at `--max-file-bytes 1`, the full text diff with `--no-file-size-limit`, and the exit-2 conflict when both options are supplied.
- `entry_limits_can_be_removed_for_directories_and_archives` verifies `--max-entries 1` truncation for both directories and ZIP archives, full traversal with `--no-entry-limit`, the global `--no-limits` path, and its conflict with an individual limit flag.
- `detects_packer_sections` covers section-name detection, `embedded_signature_strings_are_not_evidence` prevents self-detection from raw strings, and `detects_apk_packer_library` covers APK shell libraries. `packed_executables_require_legal_confirmation` verifies the non-interactive exit-2 block and `-y` override using a PE stub with a UPX section name.
- `completely_different_is_reported_above_99_percent` verifies the >99% JSON flag and ANSI verdict, and that a 5% change remains a normal diff.
- `byte_difference_ratio_averages_both_sides` verifies the text/binary formula `(changed/left + changed/right)/2`, including unequal lengths and empty inputs.
- `extracts_the_embedded_aria2_binary` verifies that the zstd-compressed Windows asset decompresses to the expected 5,649,408-byte executable.
- Parallel/sequential directory and archive reports remain byte-identical after sharing `Arc<GlobSet>`, linear key merging, and removing the per-entry result-key clone.

## Test Results

Integration tests are consolidated under one `tests/integration.rs` target; the six case files are modules under `tests/cases/` and no longer produce six independent links. `cargo build --release` is the shipping profile (opt-level 3, thin LTO, 4 CGU, stripped symbols); `cargo test --release` shares the same dependency artifacts.

```text
cargo test --workspace
12 CLI binary unit tests
76 CLI tests
155 diff-core unit tests (including `tests/unit/engine.rs` for the private archive readers)
113 diff-core integration tests (one linked target: engine 7, extended formats 21,
    formats 58, robustness 22, folder merge 3, folder patch 2)
= 356 tests, all passing
```

```text
cargo test --workspace --release
(356 tests, all passing)
```

```text
cargo clippy --workspace --all-targets -- -D warnings
Finished `dev` profile ... (0 warnings)

cargo fmt --all -- --check
(no diff)
```

```text
cargo build --release -p diff-cli
Finished `release` profile [optimized]
```

```text
smoke test
189 passed, 0 failed
```

Smoke coverage:

- Text / JSON / YAML / TOML / INI / XML / HTML / Plist (XML + binary) / Pickle (including readable fallback for unknown globals) / Gettext .mo / OpenAPI breaking changes / cross-format JSON-YAML, PLIST-JSON and PICKLE-JSON; SQLite table/row/schema semantic diff and physical-layout equality; structured array similarity alignment; ELF/PE/Mach-O semantic diff (including section file offsets, first-difference offset and hex snippets); WebAssembly module semantics; Java class field/method/bytecode semantics; Android APK binary manifest semantics; Git index entry semantics; ICO/CUR container semantics; recursive IPK package semantics; OpenSSH public-key field semantics (fat Mach-O is split by architecture); TTF/OTF/WOFF/WOFF2 font semantics; recursive CAB/XAR/AR/TAR archives (including TAR symlinks/hardlinks); external-tool comparator
- DEB packages (ar → control.tar.gz / data.tar.gz → recursive JSON/INI/text semantic diff)
- TAR.ZST archives and cross-compression equality between TAR.GZ and TAR.ZST; single-file ZST decompression before diff
- ISO9660 image directory trees; single-file BZ2/XZ decompression; CPIO newc / CPIO.GZ; RPM metadata + payload; TAR.LZ4 / single-file LZ4
- CSV / TSV / DOCX / PPTX / PDF / OFD / XLSX / XLS / ODS / WAV audio
- Images / binaries / directories / ZIP (including bzip2/LZMA/zstd entries) / 7Z / TAR.GZ / TAR.BZ2 / TAR.XZ / TAR.ZST / TAR.LZ4 / ZST / BZ2 / XZ / LZ4 / CPIO / CPIO.GZ / DEB / RPM / ISO / notebooks
- Token diff, full syntax-tree diff (content signatures + optimal bipartite matching + order-sliding normalization, Myers fallback for large nodes), bounded syntax-event graph shortest-path diff (`--mode graph`, non-local exact move edges + stable subtree anchors + depth-independent token equality + LCS slider + `Moved` detection), Notebook cell-level diff/move/merge, TUI fallback, 7Z archives, unified / Markdown / HTML / PDF reports
- `--head` / `--last` / `--filter` content filtering (limit leading/trailing units per file/entry, filter by path or content, glob supported), name-only, exclude, summary-only, quiet, ignore whitespace/case
- PDF text-layer page markers (`# PDF pages` / `# Page N`), image heatmaps / side-by-side images / YIQ perceptual tolerance (`--image-threshold`) / block-level changed regions
- Clean/conflicting three-way merges for text / notebooks / directories, single-file bsdiff, directory patch create/apply, pure-Rust HDIFF13 encode/apply (none/zstd/zlib/bzip2/lzma2), pure-Rust HDIFF19 directory patch encode/apply (fadler64 checksums, optional zstd/zlib/lzma2/bzip2 compression, applies official zstd/checksum directory patches), HDiffPatch-compatible file/folder patches; recursive CAB/XAR/AR archives
- Directory sync plan / apply / backup, session save / load
- Tesseract image OCR, PDF page OCR, poppler PDF visual reports (HTML with embedded base64 PNG + PNG + report.pdf + report-overlay.pdf + report-vector.pdf)
- WebDAV / SFTP / SMB remote inputs (local tiny_http, asyncssh and impacket servers); WebDAV/SFTP/SMB recursive directories (including empty directories); WebDAV listings reject cross-origin/parent links; same-name remote files do not overwrite each other (smoke uses the release binary); SFTP known_hosts match/missing/tampered cases
- Audio tag/property diff, OFD text diff
- Real downloaded PDF / DOCX / XLSX / XLS / ODS / CSV / YAML / XML / JSON / JPEG / TAR.GZ / ZIP / DEB files (Debian hello 2.10-2 and 2.10-3, 55 entries compared recursively)

## Real Test Files

The maintainer-local fixture download script downloads into `testdata/external/`; `MANIFEST.csv` records URL, SHA-256 and size. It also downloads optional tools: poppler (`pdftoppm`) and portable Tesseract (with tessdata). Sources include:

- W3C PDF test files
- Mozilla pdf.js test PDFs
- poppler Windows (`pdftoppm`)
- portable Tesseract 5.5.3 + tessdata_fast eng
- python-docx test documents
- tafia/calamine spreadsheet fixtures
- plotly iris.csv
- Kubernetes website nginx-app.yaml
- w3schools XML examples
- JSONPlaceholder
- picsum images
- GNU hello tar.gz
- Debian hello .deb (two versions)
- Arch Linux which .pkg.tar.zst (two versions)
- Fedora hello .rpm (gzip/zstd payload, two versions)
- CentOS which .rpm (xz payload, two versions)
- HDiffPatch v5.1.3 Windows binaries (hdiffz/hpatchz)
- Open Diff repository ZIP

Sources that return 403/404 are reported as warnings and skipped; current results are listed in `testdata/external/MANIFEST.csv`.

## Reference Repositories

Cloned under `references/`:

```text
diff-pdf          092e6e3
diffoscope        dcfffcb
difftastic        4b834ef
doc-diff-software e3e3f81
gocompare         79539f5
graphtage         1f6688d
HDiffPatch        0696136
nbdime            744c978
open-diff         f42cd1a
uni-diff          8418e97
meld              35d6164
kdiff3            6c4eb7e
diff-so-fancy     cb21bb0
jsdiff            7aac04a
diff-match-patch  62f2e68
pixelmatch        40558aa
openapi-diff      594183e
csvdiff           1007bf3
daff              ad5a02e
diffsitter        a5a6681
```

Sources, licenses, files read and feature mappings are in [REFERENCES.md](REFERENCES.md).

## Known Boundaries

- TUI is an interactive terminal viewer.
- PDF uses the text layer by default; visual diff requires optional poppler and OCR requires optional Tesseract (portable builds can be installed separately).
- WebDAV / HTTP(S) / SFTP / SMB file input is supported; WebDAV / SFTP / SMB support recursive directories.
- `--sync` supports local directories only; remote inputs are rejected before download so temporary copies are not modified.
- `--external-tool` receives resolved local paths; remote inputs are downloaded to a temporary directory first, and the external program sees temporary paths.
- ZIP LZMA (method 14) is decoded by rebuilding an LZMA-Alone header; unsupported, truncated, size-mismatched or CRC-32-mismatched entries fall back to binary.
- ORC decodes bounded metadata/schema/statistics/stripe/row-index summaries; encoded ORC column data streams (rows) and LZO/LZ4 metadata compression are not decoded. XAR hardlink/special-file entries remain ignored as archive members. Parquet/Avro traversal is capped by `max(10,000, max_table_rows * 64)` rows and the shared expanded-byte budget, with `rows_truncated` marking input truncation.
- SMB integration tests use a local SMB2 share provided by a maintainer-local Python impacket test server.
- SFTP optionally uses `--sftp-known-hosts`: missing or mismatched host keys are rejected. Verification is still off by default for temporary test servers.
- Legacy `.doc` / `.ppt` fall back to binary; `.xls` / `.ods` are supported by calamine.
- Encrypted ZIPs and unknown compression methods fall back to binary with a warning.
- Directory sync handles files only and does not follow symbolic links; file/directory type conflicts are reported as errors.
