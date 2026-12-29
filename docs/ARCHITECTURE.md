# DiffEverything Architecture

## Modules

```text
crates/
├─ diff-core/
│  ├─ src/detect.rs          extension + magic bytes + text heuristics
│  ├─ src/model.rs           report model (DiffReport / DiffNode / DiffBody)
│  ├─ src/engine.rs          orchestration: read, dispatch, recursion, stats, limits
│  ├─ src/parallel.rs        scoped worker-fan-out gate for sequential/lazy runs
│  ├─ src/merge.rs           three-way text merge
│  ├─ src/patch.rs           bsdiff patch creation/apply
│  ├─ src/image_export.rs    heatmaps and side-by-side images
│  ├─ src/ocr.rs             Tesseract image/PDF OCR
│  ├─ src/pdf_visual.rs      poppler page rendering, per-page visual diff, HTML/PDF reports
│  ├─ src/progress.rs        thread-safe stderr progress sink
│  ├─ src/security.rs        Kaspersky avp.com detection, scanning and report parsing
│  ├─ src/packers.rs         packed executable/APK detection and legal-prompt metadata
│  ├─ src/session.rs         session save/load
│  ├─ src/sync.rs            directory sync plan/apply/backup
│  ├─ src/diff/
│  │  ├─ text.rs             decoding, line diff, word-level spans, ignore whitespace/case
│  │  ├─ tokens.rs           tree-sitter token diff
│  │  ├─ tree_diff.rs        recursive tree-sitter syntax-tree node diff
│  │  ├─ notebook.rs         cell-level diff / three-way merge
│  │  ├─ structured.rs       semantic JSON/JSON5/YAML/TOML/INI/XML/HTML diff
│  │  ├─ table.rs            CSV/TSV row alignment and table diff
│  │  ├─ workbook.rs         XLSX/XLS/ODS sheet, formula and cell diff
│  │  ├─ package.rs          one reusable open ZIP per Office/OpenDocument side
│  │  ├─ documents.rs        PDF/OFD/DOCX/PPTX page, block and shape diff
│  │  ├─ documents_extra.rs  ODT/ODP/EPUB/RTF/EML text and metadata
│  │  ├─ image.rs            pixel-level diff
│  │  ├─ media.rs            video metadata/packet hashes and audio RMS waveform
│  │  ├─ packages.rs         SquashFS/Snap/AppImage/Flatpak/DMG/MSIX/AAB/ext4
│  │  ├─ disk_images.rs      WIM/ESD/VHD/VHDX/VMDK/QCOW2/Android sparse/EROFS metadata
│  │  ├─ filesystems.rs      bounded FAT12/16/32, NTFS $MFT and HFS/HFS+ metadata parsers
│  │  ├─ exfat.rs            bounded exFAT boot/FAT/root-directory metadata parser
│  │  ├─ udf.rs              bounded ECMA-167/UDF descriptors and root directory parser
│  │  ├─ android_lp.rs       bounded Android liblp / super.img metadata parser
│  │  ├─ rar.rs              bounded RAR4/RAR5 header/metadata parser (no external tools)
│  │  ├─ arrow_ipc.rs        bounded Arrow IPC metadata/body digest, compressed batch and column value parser
│  │  ├─ berkeley_db.rs      bounded Berkeley DB btree/hash metadata reader
│  │  ├─ rocksdb.rs          bounded RocksDB/LevelDB block-based SSTable reader
│  │  ├─ duckdb.rs           DuckDB header/storage metadata parser
│  │  ├─ hdf5.rs             HDF5 metadata and compact/contiguous dataset parser
│  │  ├─ dicom.rs            bounded DICOM Part 10/raw dataset and pixel parser
│  │  ├─ fits.rs             bounded FITS header/HDU/image/table parser
│  │  ├─ mat.rs              bounded MATLAB v4/v5/v7.3 MAT-file parser
│  │  ├─ lmdb.rs             LMDB meta-page/B+tree logical entry reader
│  │  ├─ redis_rdb.rs        bounded Redis RDB parser (LZF, CRC64, compact listpack/ziplist/intset/zipmap semantics)
│  │  ├─ serialization.rs    CBOR/MessagePack/generic protobuf wire decoding
│  │  ├─ tabular.rs          Parquet/Avro/ORC schema, row and column-metadata comparison
│  │  ├─ bson.rs            BSON binary documents
│  │  ├─ certificate.rs     X.509 certificate parser and OpenSSH cert model
│  │  ├─ dotnet.rs          bounded PE/CLI (.NET) metadata parser
│  │  ├─ lua_bytecode.rs    bounded Lua 5.1–5.4 bytecode parser
│  │  ├─ pyc.rs             bounded Python .pyc marshal/code-object parser
│  │  ├─ cfb.rs             shared bounded OLE/CFB container reader
│  │  ├─ msg.rs             Outlook .msg metadata/recipients/attachments
│  │  ├─ msi.rs             Windows Installer schema/string-pool/table parser
│  │  ├─ legacy_doc.rs      Word 97-2003 FIB/Clx text extractor
│  │  ├─ legacy_ppt.rs      PowerPoint 97-2003 record/text extractor
│  │  ├─ compression_extra.rs bounded LZMA-Alone and Snappy framed decoders
│  │  ├─ config_formats.rs  HCL/Terraform subset parser
│  │  ├─ gguf.rs            GGUF model parser and quantized block decoder
│  │  ├─ image_meta.rs      image container, animation, AVIF/HEIC metadata
│  │  ├─ image_animation.rs bounded animated GIF/APNG/WebP frame-level diff
│  │  ├─ psd.rs             PSD/PSB header, resources, layers and pixel digests
│  │  ├─ ora.rs             OpenRaster stack.xml and referenced image hashes
│  │  ├─ xps.rs             XPS/OpenXPS FixedDocumentSequence/pages, glyphs, paths and resource hashes
│  │  ├─ visio.rs           Visio VSDX/VSDM metadata, pages, shapes, connectors and media hashes
│  │  ├─ exr.rs             OpenEXR headers, channels and offset tables
│  │  ├─ midi.rs            Standard MIDI file parser
│  │  ├─ pdb.rs             bounded MSF 7.00/2.00 PDB container, info/DBI/TPI/IPI parser
│  │  ├─ model_diff.rs      pairwise AI tensor numeric comparison
│  │  ├─ numpy.rs           NumPy .npy parser
│  │  ├─ onnx.rs            ONNX protobuf parser
│  │  ├─ pytorch.rs         bounded PyTorch ZIP checkpoint/pickle metadata and tensor statistics parser
│  │  ├─ safetensors.rs     safetensors model parser
│  │  ├─ tensor_stats.rs    bounded tensor statistics and delta metrics
│  │  ├─ tflite.rs          bounded TensorFlow Lite FlatBuffers model parser
│  │  ├─ flatbuffers.rs     FlatBuffers .fbs schema parser and generic binary validator
│  │  ├─ glb.rs             bounded glTF Binary 2.0 container and semantic parser
│  │  ├─ text_formats.rs    JSONL, properties/.env, subtitles and Markdown parsers
│  │  └─ binary.rs           hex / byte-level diff
│  ├─ src/render/
│  │  ├─ ansi.rs             terminal report
│  │  ├─ json.rs             JSON report
│  │  ├─ markdown.rs         Markdown report
│  │  ├─ html.rs             self-contained HTML report
│  │  └─ unified.rs          GNU unified diff
│  └─ tests/
│     ├─ integration.rs      single integration-test target
│     ├─ cases/              engine / formats / robustness / merge / patch cases
│     └─ unit/               unit tests mounted by each source module via #[path]
└─ diff-cli/
   ├─ src/main.rs            argument parsing, exit codes, merge/patch/image branches
   ├─ src/error_report.rs    structured runtime errors, IO translation and hints
   ├─ src/link.rs            aria2/built-in HTTP downloads, 100 MiB guard, Git history
   ├─ src/remote.rs          WebDAV / SFTP / SMB remote inputs
   ├─ src/support.rs         supported-format and per-format capability catalog
   ├─ src/tui.rs             interactive ANSI viewer
   ├─ tests/cli.rs           CLI end-to-end tests
   └─ tests/unit/            unit tests mounted by each source module via #[path]
```

Additional media parsers under `crates/diff-core/src/diff/`: `image_animation.rs` (bounded frame-level comparison for animated GIF/APNG/WebP), `psd.rs` (PSD/PSB header, resources, layers and pixel-data digests), `ora.rs` (OpenRaster `stack.xml` layer tree and ZIP image hashes) and `exr.rs` (OpenEXR headers, attributes and offset-table summary). `image_meta.rs` also parses AVIF/HEIC/HEIF ISOBMFF metadata and animation frame metadata. Windows artifact parsers `regf.rs` (Registry hive), `lnk.rs` (Shell Link) and `evtx.rs` (Event Log) are bounded leaf structured parsers registered through the same `StructuredParser` dispatch.

## Data Flow

```text
Path / bytes
    │
    ▼
detect_file / detect_bytes        FileKind
    │
    ▼
read + size guard                 Vec<u8> / streaming
    │
    ▼
normalize                         text / JSON tree / pixels / table / workbook / document pages, blocks and slides / bytes
    │
    ▼
compare                           DiffBody
    │
    ▼
DiffNode tree + Summary
    │
    ▼
renderer                          ANSI / JSON / Markdown / HTML / unified
```

The core principle is the same as diffoscope: **detect → normalize → compare → present**. Separating format parsing from diff presentation makes it possible to add formats without changing renderers.

## Core Model

`DiffReport` is the only input to renderers:

```rust
#[non_exhaustive]
pub struct DiffReport {
    pub schema_version: &'static str, // "2.0"
    pub tool: &'static str,
    pub version: &'static str,
    pub left: ArtifactInfo,
    pub right: ArtifactInfo,
    pub status: DiffStatus,
    pub summary: Summary,
    pub root: DiffNode,
    pub warnings: Vec<String>,
    pub elapsed_ms: u128,
    // difference_ratio, completely_different, completeness,
    // expanded_bytes and optional decompiled are omitted here for brevity.
}
```

`schema_version` is the serialized report envelope version, independent of the
package version. It is covered by a golden envelope test, a JSON Schema at
`docs/diff-report-v2.schema.json`, and the policy in `docs/REPORT-SCHEMA.md`.
`DiffReport`, `DiffNode`, `DiffBody`, `DiffStatus`, `FileKind`,
`ComparisonCompleteness` and `DiffOptions` are `#[non_exhaustive]` in 2.0, so
future minor releases can add fields or variants without breaking downstream
crates. Construct a report with `DiffReport::new(...)` and options with
`DiffOptions::default()` followed by field assignment.

`ComparisonCompleteness` distinguishes `Complete`, `Truncated` (a limit skipped
part of the input; an equal verdict exits `3`) and `DetailTruncated` (all input
was compared, but a report-detail cap omitted rendered rows/cells/hunks/class
bodies; exit codes are unchanged). Merge precedence is `Truncated` >
`DetailTruncated` > `Complete`. Human renderers derive cause-specific labels
centrally in `render/mod.rs`: input truncation names limit categories (entry,
depth, expanded-byte budget, row, page, size, duplicate archive entries,
scan/read incomplete) plus the first concrete warnings, while detail truncation
names each body's capped unit and option (text/token/tree hunks, table rows,
workbook cells, structured changes, document blocks, slide shapes, binary hex
rows or summary-only, image regions/animation, waveform windows, decompiled
bodies/hunks, and container entries) with affected paths. JSON retains the
existing structured `completeness` field, body truncation flags and warnings
without a schema change.

`DiffNode` is a recursive tree:

```rust
#[non_exhaustive]
pub struct DiffNode {
    pub label: String,      // relative path inside a directory/archive; empty for the root
    pub status: DiffStatus,
    pub body: DiffBody,
    pub completeness: ComparisonCompleteness,
    pub decompiled: Option<DecompilationDiff>,
    pub renamed_from: Option<String>,
}
```

`DiffBody` variants:

| Variant | Meaning |
|---|---|
| `Text(TextDiff)` | Text/document/OCR line diff, including inline `InlineSpan` |
| `Tokens(TokenDiff)` | tree-sitter token sequence diff |
| `Tree(TreeDiff)` | tree-sitter syntax-tree node diff |
| `Notebook(NotebookDiff)` | Notebook cell-level diff / moves |
| `Audio(AudioDiff)` | Audio properties and tags |
| `Structured(StructuredDiff)` | Path-level JSON/YAML/TOML/INI/XML diff |
| `Document(DocumentDiff)` | Page/block/table/media diff for PDF, OFD, DOCX |
| `Presentation(PresentationDiff)` | Slide/shape/table/media/notes diff for PPTX |
| `Table(TableDiff)` | CSV/TSV row/column/cell diff with moves and duplicate keys |
| `Workbook(WorkbookDiff)` | Sheet/cell/value/formula/visibility diff |
| `Image(ImageDiff)` | Pixel statistics and bounding boxes |
| `Binary(BinaryDiff)` | Byte statistics and hex rows |
| `Directory(DirectoryDiff)` | Directory container |
| `Archive(ArchiveDiff)` | ZIP/TAR container |
| `OneSided` | Exists on one side only |
| `Equal` | Identical |
| `Hash(HashDiff)` | Hash-only comparison result (`algorithm`, `bits`, `left`, `right`, `equal`) |
| `Unsupported` | Not supported |

Design constraints:

- Renderers do not read files or detect types.
- Counts (lines, bytes, pixels, cells) are calculated during comparison.
- Container status is aggregated from child nodes.
- Warnings live at the top level of the report to avoid duplication.
- All formats share size, recursion and entry limits.

## Adding a Format

Using 7z as an example:

1. `detect.rs`: extension / magic → `FileKind::SevenZip`.
2. `diff/`: add a parser that turns 7z into `BTreeMap<String, Vec<u8>>`.
3. `engine.rs`: call the shared `compare_archive_entries` from `compare_bytes_internal`.
4. `model.rs`: reuse `ArchiveDiff`; no new `DiffBody` variant is needed.
5. Renderers: reuse `Archive`; no changes are needed.
6. Tests: entry differences, corrupted archive fallback, entry limits.

For a new leaf format (for example OCR text), reuse `TextDiff` / `StructuredDiff` instead of rewriting rendering logic for every format.

## Hash-Only Comparison

- `--sha256` selects `HashAlgorithm::Sha256`; `--sha128` selects the first 128
  bits (first 16 bytes) of the SHA-256 digest rendered as 32 lowercase hex
  characters. The flags are mutually exclusive and set `DiffOptions.hash_algorithm`.
- `DiffEngine::compare` short-circuits before detection, parsing or worker-pool
  setup and streams regular files directly into SHA-256, regardless of file size.
- Directory inputs use a deterministic tree hash: a versioned header, then files
  in sorted relative-path order framed as `F\0` + path length + UTF-8 path +
  per-file SHA-256 digest, then an `E\0` terminator and file count. Exclude globs
  apply, symlinks are not followed, and non-UTF-8/backslash path names use the
  shared strict relative-key validation.
- The report contains a single `DiffBody::Hash(HashDiff)` root with the
  algorithm, bit size, both lowercase hex digests and equality. ANSI, Markdown,
  HTML and unified renderers print both values; JSON exposes the fields under
  `root.body`. Exit codes stay `0` equal, `1` different and `2` runtime/usage
  error. Patch/sync/merge/external/image/PDF/OCR/Git-history/benchmark/filter
  combinations are rejected at the CLI boundary.

## Text Diff

1. `decode_text`: BOM → UTF-8 → chardetng statistical detection (UTF-16/GBK supported).
2. `compare_text_options`:
   - optionally ignore case and whitespace;
   - match using normalized text;
   - restore original lines when rendering so normalized content is not displayed.
3. `annotate_word_changes`: word-level diff over consecutive deleted/inserted blocks, producing `InlineSpan`. Multi-line delete/insert blocks use a bounded monotonic similarity alignment (lowercased word tokens plus character bigrams, Dice overlap, weighted DP) so inserted/deleted lines do not shift unrelated highlights; oversized blocks fall back to bounded positional pairing.
4. Output preserves hunk line numbers and context.

## Syntax Token / Tree Diff

- Select a tree-sitter `Language` by file extension (22 languages: Rust/Python/JS/TS/C/C++/Go/Java/Kotlin/Bash/Ruby/C#/Swift/Lua/PHP/SQL/PowerShell/Scala/Dart/Elixir/Haskell/Zig).
- Token mode: recursively collect leaf nodes, compare token sequences with Myers, emit `TokenChunk`.
- Tree mode: recursively build `SyntaxNode`, align by node kind/child signatures, emit added/removed/modified nodes.
- Notebook: align by cell id/signature, detect moved cells, and align three-way merges by id while preserving the `ours` move order.
- `--ignore-comments` skips `*comment*` subtrees.
- Parse failures or limit overruns fall back to line-level text diff.

## PDF Visual Diff and OCR

- `--pdf-visual` renders pages to PNG with poppler `pdftoppm`.
- Pixel differences are computed by `diff-core/src/diff/image.rs`.
- Outputs include `heatmaps/`, `side-by-side/`, `overlays/`, `report.html`, `report.pdf`, raster overlay `report-overlay.pdf`, and `report-vector.pdf`, which appends vector red rectangles to the original PDF content stream via lopdf.
- `--ocr` calls Tesseract for images. For PDFs, pages are rendered with `pdftoppm`, OCR'd page by page, then compared as text.
- Tool paths can be set with `--tesseract` / `--pdftoppm` / environment variables; portable builds can be installed separately.

## Remote and Linked Input

- Plain `http(s)://` file URLs use the linked-input path in `diff-cli/src/link.rs`: HEAD is used to read `Content-Length`, aria2 performs the download when available, and a built-in streaming HTTP client is the fallback.
- Windows releases embed aria2 1.37.0 as an XZ/LZMA2 (x86 BCJ) asset (`crates/diff-cli/assets/aria2c.exe.xz`), decompress it on first use, and extract it to `%TEMP%\diff-everything-tools` with a per-process filename. `--aria2 <FILE>` overrides it; other platforms use `aria2c` from PATH.
- Downloads above 100 MiB require confirmation. `-y` accepts the prompt; non-interactive runs without `-y` fail before writing the file. `--download-timeout` bounds downloads and clones.
- `--git-history` treats both inputs as Git repositories. Remote URLs are cloned as bare mirrors with `--filter=blob:none`, then retried as a full mirror. The report compares refs, HEAD, commit count and commit metadata for the most recent 2,000 commits per side.
- `webdav://` / `webdavs://` map to HTTP(S) and use the WebDAV listing path; `sftp://` reads through ssh2 and `smb://` through smb2.
- Authentication comes from URL user info or `--remote-user` / `--remote-password` for both linked HTTP files and the other remote schemes.
- Files are downloaded into `tempfile::TempDir`, kept alive during comparison, and removed afterward.
- Report paths keep the original URL; sessions store the original URL.
- Tests use local tiny_http WebDAV/HTTP, file-URL Git clones, asyncssh SFTP and impacket SMB test servers when those maintainer-local helpers are available.

## Directory Sync and Sessions

- `sync` walks both directory trees and builds Copy/Delete plans based on content equality.
- Plans are printed only by default; `--sync-apply` executes them. `--backup-dir` backs up files before overwrite/delete.
- Mirror modes delete extra files on the target and remove empty directories.
- `--save-session` stores paths (URL passwords are stripped), the full `DiffOptions`, and the comparison options; `--load-session` restores them and compares immediately. An explicit `--detail` on the load command overrides the saved detail level.

## Document and Workbook Formats

- PDF: `lopdf` extracts text per page and positioned text-show operations (`Tm`/`Td`/`Tj`/`TJ`), producing `page[n]/block[m]` paths with `x,y` positions. Page insertion, removal and moves are aligned by content, so a new page does not shift every later page. PDF Info metadata and page sizes are compared. `pdf-extract` remains the text fallback, and OCR keeps its dedicated path. When `--pdf-visual` is enabled, the engine runs `pdf_visual` after the text node and stores a `DocumentVisual` summary in `DocumentDiff`, so ANSI/JSON/HTML reports carry the visual result while HTML/PNG/PDF/`report.json` artifacts are written to the output directory.
- OFD: reads `Doc_*/Pages/*/Content.xml` from the ZIP and emits one `page[n]` block per page.
- DOCX: `word/document.xml` is walked as paragraphs, headings, lists and tables; headers, footers, footnotes, endnotes and comments become separate `header[n]` / `footnote` blocks. Tables use stable `body/tbl[n]` paths. Run/paragraph properties drive precise font metrics (family, half-point size converted to points, bold/italic/underline, color, alignment, line spacing, indents), and media parts under `word/media/` are compared by SHA-256.
- PPTX: `ppt/presentation.xml` and its relationships determine slide order and hidden state; `slideN.xml` relationships map notes, layout and media. Each slide is compared by shape name, text, table, media hash, geometry, layout reference and run font metrics (size in points, family, bold/italic/underline, color, baseline), with slide add/remove/move reported before shape detail.
- ODT/ODP: `content.xml` is parsed into paragraph/heading/table blocks and slide-page blocks; metadata and `Pictures/` media are compared alongside the blocks.
- Cross-format PDF↔DOCX/ODT/PPTX/ODP and DOCX↔ODT/PPTX↔ODP comparisons normalize both sides to block paths before diffing; remaining mixed document pairs fall back to extracted text.
- XLSX/XLS/ODS: calamine reads sheet order, visibility, cached values and formulas; an XLSX OOXML pass adds merged ranges, hidden rows/columns, defined names, drawing references, chart XML hashes and conditional-formatting rules (range, type, operator, priority, expanded dxf font/fill/border attributes, text, formulas). Rows are aligned by signature before cells are compared, so a single inserted row does not mark every later cell as changed.
- EPUB/RTF/EML continue to use `StructuredDiff` / `TextDiff`; XPS/OpenXPS packages resolve the FixedDocumentSequence → FixedDocument → FixedPage order through relationships or deterministic entry patterns and compare page dimensions, positioned glyph runs, path geometry, image references and hashed resources; Visio VSDX/VSDM packages compare document metadata, page order/sizes, shape cells/sections/geometry/text, connectors/connects, media hashes and masters/theme summaries; audio uses `AudioDiff`.
- Any structural parse failure falls back to extracted text or binary comparison with a warning. Limits that skip compared input (pages, blocks, slides, input rows) propagate `ComparisonCompleteness::Truncated`; caps that only omit rendered detail (changed rows/cells, structured changes, hunks, binary rows, DEX class bodies) propagate `ComparisonCompleteness::DetailTruncated` and leave exit codes unchanged.

## Extended Format Parsers

The extended-format batch adds bounded semantic parsers under `src/diff/` while reusing `StructuredDiff` where possible:

- **Text/config**: JSON Lines (`$[n]` record paths), Java `.properties`/`.env`, Markdown blocks (front matter, headings, paragraphs, fenced code, lists, quotes, rules, pipe tables), subtitles (SRT/WebVTT/ASS with cue timing/speaker/style/text), HCL/Terraform subset (`attributes` + labelled `blocks` with raw `{"$expr": ...}` for unevaluated expressions), and MIDI (tracks, notes, channels, programs, tempo/time/key signatures, canonical event digests).
- **Serialized/security**: BSON (typed documents/arrays/binary/ObjectId/date/decimal128/code-with-scope), X.509 PEM/DER certificates (issuer/subject DN, validity, public key, extensions, SHA-256), and OpenSSH certificate fields in the existing key parser.
- **Program databases**: Microsoft PDB files (MSF 7.00 / 2.00). The bounded parser validates the MSF superblock, FPM/block-map pages, stream directory and every stream block reference, then emits deterministic JSON: per-stream names/sizes/SHA-256 digests, PDB info stream header (`guid`/`age`/`signature_timestamp`) and named-stream hash table/features, DBI header, optional debug header, module/object names, file-info source list and section contribution summary, TPI/IPI headers with type-index ranges and record-kind counts/digests (full CodeView type decoding is intentionally out of scope), and `/names` string-table summary. `/LinkInfo` is recorded by stream index/size; MSF 2.00 containers are validated and summarized by stream size/digest without decoding legacy PDB 2.0 stream payloads. Malformed/truncated input returns an error so the engine falls back to binary comparison.
- **Windows artifacts**: `regf.rs` parses Windows Registry hives (base block sequence/version/FILETIME/file-name/XOR checksum, `hbin` and allocated-cell validation, iterative NK key-tree traversal with depth/key/value/byte caps and cycle detection, VK typed values including inline data, UTF-16LE/ANSI strings, multi-sz, DWORD/QWORD and binary SHA-256/size, and SK security-descriptor digests) into sorted full-path keys; big-data `db` cells and transaction logs are not materialized. `lnk.rs` parses Shell Link headers, LinkTargetIDList item summaries/digests, LinkInfo volume/network/local/UNC paths, Unicode/ANSI StringData and known/unknown ExtraData blocks (Tracker, Console, ConsoleFE, Darwin, Environment, IconEnvironment, KnownFolder, SpecialFolder, Shim, VistaAndAboveIDList, PropertyStore digest). `evtx.rs` validates the 4096-byte file header and 65536-byte chunks with CRC-32 checks, then parses bounded event records and a bounded BinXML token/template/substitution decoder to extract Provider/EventID/Level/Task/Opcode/Keywords/TimeCreated/Computer/Channel fields plus EventData/UserData name-value pairs and per-event digests. Malformed or truncated structural input returns errors so the engine falls back to binary comparison.
- **AI/model files**: NumPy `.npy` safe header parsing plus payload digest (`.npz` recurses through ZIP), safetensors header/tensor validation and digests, GGUF typed metadata and aligned tensor digests, and schema-aware ONNX protobuf decoding with unknown-field preservation. `tensor_stats.rs` adds deterministic statistics (range, mean/abs mean, std, zero/non-finite counts) capped at 16M decoded elements with `sampled: true` and `sampled_elements` when exceeded; NumPy exposes `scalar_type`/`stats`, safetensors and GGUF add model `summary` totals (parameters, bytes, dtype/type histograms, zero/non-finite counts; GGUF keeps legacy region digests and adds exact `tensor_bytes`/`tensor_sha256`/`padding_bytes`), and GGUF dequantizes Q4_0/Q4_1/Q5_0/Q5_1/Q8_0 blocks for statistics. ONNX graphs add `summary` counts (nodes, operators, initializers, parameters, zero/non-finite counts) plus per-tensor statistics for raw and typed payloads. `model_diff.rs` pairs matching tensors by name/dtype/shape and reports `numeric_comparisons` (`changed_values`, `max_abs_delta`, `mean_abs_delta`, `relative_l2`, `cosine_similarity`, sampled marking) for NumPy, safetensors, GGUF (including dequantized blocks), ONNX raw initializers and PyTorch ZIP checkpoints; layout offsets are stripped before structural diffing so shifted offsets do not add noise. PyTorch tensor statistics and comparisons honor checkpoint byteorder, storage_offset and contiguity/strides, with bounded gathers and explicit status markers for unsupported dtypes or invalid layouts.
- **PyTorch, TFLite and FlatBuffers**: `pytorch.rs` detects ZIP-based checkpoints by ZIP magic plus `data.pkl` entry names or `.pt`/`.pth`/`.ckpt` extension fallback, validates the bounded ZIP directory, streams SHA-256 per entry, and runs a bounded no-execution pickle virtual machine (protocol/opcodes/memo/mark/reduce state, symbolic `collections.OrderedDict`/`defaultdict` maps, persistent IDs) to extract `_rebuild_tensor*`/parameter tensor metadata and storage entries (`<prefix>/data/<key>`), plus archive `version`/`byteorder`. `tflite.rs` detects the `TFL3` file identifier at offset 4 (and `.tflite` extension fallback, never ZIP), parses the `Model` root with the shared checked minimal FlatBuffers reader (`flatbuffers.rs`) covering operator codes, subgraphs, tensors/quantization, operators/custom option digests, buffers hashed in place, metadata and signature definitions under vtable/table/vector/string/depth/item caps. `flatbuffers.rs` also parses bounded `.fbs` schema text (namespace/include/attribute/enum/union/struct/table/field types, vectors, fixed arrays, defaults, attributes, root_type, file_identifier/file_extension) and structurally validates generic `.fb`/`.flatbuffer` binaries (root offset, vtable/table bounds, optional printable file identifier, bounded table-probe depth, whole-buffer SHA-256; `schema_decoded: false`). Malformed inputs of all three formats fall back safely to binary comparison; TFLite option tables remain metadata-only, complex/quantized PyTorch dtypes without scalar decoding are marked explicitly, and unsupported FlatBuffers schemas fall back to binary.

- **Scientific and imaging data**: `dicom.rs` detects Part 10 preamble + `DICM` and structurally validated raw datasets, parses explicit VR little/big endian and implicit VR little endian datasets, bounded defined/undefined sequences with item/sequence delimiters, key patient/study/series/image metadata, a bounded tag digest and pixel-data SHA-256 plus deterministic 8/16-bit uncompressed statistics and histograms with sampling markers. `fits.rs` parses 2880-byte header blocks and 80-character cards (strings, logicals, integers, floats, complex numbers, COMMENT/HISTORY, CONTINUE), walks HDUs sequentially (primary, image, binary table, ASCII table), computes checked data sizes from BITPIX/NAXIS/NAXISn/PCOUNT/GCOUNT, reports EXTEND/EXTNAME/EXTVER, hashes data slices directly and adds primitive image statistics. `mat.rs` detects v4/v5/v7.3 files, parses v5 miMATRIX/miCOMPRESSED elements with bounded zlib decompression and recursion (numeric, logical, char, struct, cell, sparse), exposes bounded inline values or SHA-256/statistics summaries with sampled/values-omitted markers, parses basic v4 matrices and reuses `hdf5.rs` on the v7.3 user-block payload. Truncated/malformed inputs return errors so the engine falls back to binary diff with a warning.
- **Compression**: LZMA-Alone and Snappy framed single-file streams share the compression parser's depth gate and expanded-bytes budget.
- **Images**: `image_meta.rs` inspects PNG/APNG, GIF, WebP, JPEG, BMP and TIFF container/animation metadata (frame count, loop count, bit depth, timing digest) plus AVIF/HEIC/HEIF ISOBMFF metadata (brands, bounded box tree, ispe dimensions, pixel format, items/tracks, transforms, payload digest; metadata-only because no AVIF/HEIC pixel decoder is linked). `image_animation.rs` adds bounded frame-level comparison for animated GIF/APNG/WebP (frame timing/disposal/blend/rect/digests and decoded pixel deltas, capped at 256 frames/64M pixels) with additive `ImageDiff.animation` fields and metadata-only fallback. `psd.rs` parses PSD/PSB header, resources, layers and pixel-data digests; `ora.rs` parses OpenRaster `stack.xml` layer trees and referenced ZIP image hashes; `exr.rs` parses OpenEXR headers, channels, attributes and offset-table summaries.
- **OLE/CFB and legacy Office**: `cfb.rs` is the shared bounded OLE2 compound-file reader (versions 3/4, FAT/DIFAT/MiniFAT chains, directory trees, cycle/depth/entry/sector/stream caps, regular/mini stream reads). `msg.rs` extracts Outlook message metadata, UTF-16LE/UTF-8 bodies, recipients and attachment metadata/hashes; `msi.rs` resolves `_StringPool`/`_StringData`, decodes encoded stream names and schema rows for installer tables; `legacy_doc.rs` parses Word 97-2003 FIB/Clx piece tables and bounded text plus SummaryInformation; `legacy_ppt.rs` traverses bounded PowerPoint record trees and extracts text atoms, persist metadata and SummaryInformation. Malformed OLE inputs fall back safely to binary comparison.
- **Bytecode and .NET metadata**: `pyc.rs` parses Python 2.7–3.14 `.pyc` headers (timestamp/PEP 552 hash) and a bounded marshal decoder for code objects, constants, names and line/exception table metadata; `lua_bytecode.rs` parses Lua 5.1–5.4 bytecode headers/prototypes/constants/instruction summaries/debug metadata; `dotnet.rs` parses PE/COFF CLI headers, `BSJB` metadata roots/streams, `#~`/`#-` tables and key metadata rows (module, types, fields, methods, params, member refs, assembly identities, signatures and custom-attribute digests). Native PEs without CLI metadata stay generic executables; invalid metadata falls back safely.
- **XPS / OpenXPS and Visio packages**: `xps.rs` validates `[Content_Types].xml`, resolves `FixedDocumentSequence.fdseq`/`*.fd`/`*.fxml` through OPC relationships with deterministic entry fallbacks, and emits bounded FixedPage glyph runs (text, origin, font size/URI, bidi level), path geometry, image references and SHA-256/size hashes for referenced font/image resources, plus core metadata and XPS/OXPS variant detection. `visio.rs` parses `visio/document.xml` metadata and style sheets, `visio/pages/pages.xml` page order/names/IDs/sizes, per-page shapes with cells, Line/Char/Paragraph/Geometry sections/rows and decoded text (XML entities and UTF-16 parts), connectors/connects, `visio/media/*` hashes and bounded masters/theme summaries. Both reuse `Package` ZIP bounds, cap XML bytes/depth/elements/attributes/pages/shapes/resources, and fall back to binary diff on malformed or over-limit input.
- **Columnar and data stores**: `arrow_ipc.rs` parses Arrow file/stream metadata with a bounded FlatBuffers reader, body digests and bounded flat record-batch column value prefixes (primitive/string/binary/bool/decimal/temporal with validity and truncation/sampling markers); `hdf5.rs` parses superblocks v0–3, v1/v2 object headers, compact links, dataspaces/datatypes/attributes with checksum validation plus bounded compact/contiguous dataset values, layout and filter summaries (chunked payloads and old-style/dense link heaps remain metadata-only/out of scope); `duckdb.rs` parses main/dual database headers and storage metadata; `redis_rdb.rs` parses RDB AUX/database/key metadata and common value types including LZF strings, collections, streams and compact encoded digests; `lmdb.rs` traverses meta pages/B+tree branch/leaf pages and compares logical entries independent of layout; `berkeley_db.rs` parses modern btree/hash metadata and pages with logical entry digests; `rocksdb.rs` parses RocksDB block-based SSTables (`.sst`/`.ldb`) and legacy 48-byte LevelDB-compatible footers, metaindex/properties/range-deletion/index/data blocks, prefix-compressed entries, optional index value delta encoding, two-level indexes, CRC32C verification and none/Snappy/zlib/bzip2/LZ4/LZ4HC/zstd blocks, exposing bounded sorted logical entries and properties summaries while physical layout is stripped before comparison.
- **Disk/image containers**: `disk_images.rs` adds bounded metadata/table parsers for WIM/ESD (header, resource headers, UTF-16 XML images, blob-table entries/SHA-1/hash-set digests), VHD (fixed/dynamic/differencing footer checksums, geometry, dynamic header, parent locators, bounded BAT counts), VHDX (dual header selection + CRC-32C, region table, metadata items including block/virtual/sector sizes and parent locator, bounded BAT state counts), VMDK (KDMV/COWD headers, embedded or standalone descriptor text with extents/geometry, bounded grain directory/GTE summary), QCOW2 v2/v3 (backing file, cluster geometry, feature bits, refcount order, L1/refcount table summaries, snapshots), Android sparse (bounded RAW/FILL/DONT_CARE/CRC32 chunk table, fill histogram, bounded expanded digest and optional checksum validation) and EROFS (superblock/feature flags, compact/extended root inode, bounded root directory entries with names/NIDs/types). `android_lp.rs` parses Android dynamic-partition liblp metadata in `super.img`: geometry at offsets 4096/8192 with little-endian magic and SHA-256 checksum, primary/backup metadata slots at 12288+, 128-byte v1.0 / 256-byte v1.2 headers with header/table checksums and table descriptors, and partition/extent/group/block-device entries with reference and bounds validation. Resource payloads, cluster/grain data and compressed root directories are intentionally not expanded; malformed ranges/counts/offsets fail closed or fall back to binary diff with a warning, all with checked arithmetic and caps.
- **RAR and filesystem images**: `rar.rs` provides pure-Rust bounded RAR4/RAR5 header/extra-record metadata and payload/archive digests without decompression or external tools; the optional external-tool trade-off is evaluated in `docs/FORMAT-EVALUATIONS.md`. `filesystems.rs` parses FAT12/16/32 boot/BPB/FAT allocation summaries/root VFAT entries, NTFS boot metadata and bounded `$MFT` records with fixup validation, and HFS/HFS+/HFSX volume headers/forks/journal info/B-tree header nodes. `exfat.rs` validates the exFAT boot sector/BPB, summarises the active FAT and parses bounded root directory entry sets (stream extension, UTF-16LE names, checksums, timestamps, digests). `udf.rs` recognises the ECMA-167 Volume Recognition Sequence and Anchor Volume Descriptor Pointer (sector 256/16), parses Primary/Partition/Logical Volume/Implementation Use/Unallocated/Terminating descriptors with tag identifier/checksum/location validation, and best-effort decodes the bounded root File Set Descriptor, File Entry and File Identifier Descriptor entries with extent caps and cycle checks. These are metadata-level parsers with image SHA-256 digests so payload-only changes still differ and malformed inputs fall back.
- **Existing format follow-ups**: ORC adds schema/column paths, file/stripe/row-index statistics and bounded metadata decompression (encoded row streams remain undecoded); Parquet/Avro traverse all row groups/blocks under explicit row and expanded-byte bounds with `rows_truncated` markers; OFD comparison uses the shared `ResourceBudget` and block limits; ZIP LZMA entries validate CRC-32/length; XAR validates TOC/payload checksums/bounds/trailing data; PDF page geometry follows content-aligned page pairing; embedded disassembly adds RISC-V and PowerPC/PowerPC64 decoders.
- **Disassembly**: embedded full-detail disassembly adds bounded in-tree RISC-V (RV32I/RV64I, M/A, common RVC) and PowerPC/PowerPC64 decoders alongside yaxpeax x86/ARM, with architecture/endianness detection, normalized branch targets and call/block semantic classification.
- Malformed extended-format inputs return parser errors so the engine falls back to text or binary comparison with a warning; panic isolation, limits and lazy mode apply uniformly.

## Rendering Strategy

- **ANSI**: local CLI and CI logs. The rich layout (banner, aligned input/status/summary block, section rules, colored markers and line-number gutters) is selected automatically for a terminal; `--style rich` forces it and `--style plain` keeps the compact layout for pipes and scripts. `NO_COLOR` / `--no-color` removes colors but preserves the selected layout. The TUI always uses the rich layout.
- **JSON**: stable machine interface, validated by parsing in CLI tests.
- **Markdown**: PR comments and document archives.
- **HTML**: self-contained single file for sharing; document blocks, slides and workbook cells get side-by-side tables in addition to compact change lists.
- **unified**: compatible with `diff`/`patch` workflows.
- CLI help is grouped by task headings and uses clap styling plus a terminal-width-aware template; examples and exit codes are appended as after-help.

## Parallelism, Progress and Security

- Directory and archive entries are compared with rayon. Each worker gets a forked `Ctx` (summary, warnings, excludes); summaries and warnings are merged in path order after collection, so output is deterministic.
- `--jobs` defaults to 4; `--jobs 0` uses the rayon global pool, `--jobs 1` runs sequentially, and larger values build a bounded local thread pool.
- `--lazy` (also accepted as `-lazy`) minimizes initialization and live memory without changing reports or exit codes. `compare_files` resolves the path-based comparators and detected kinds before reading: equal files are confirmed with fixed 64 KiB streaming buffers, `Binary`/`Unknown`/`Office` inputs run a 16-byte-row streaming binary diff (`binary::compare_binary_files`) through two 64 KiB `BufReader`s, and UTF-8 text pairs above 1 MiB use the bounded `text_stream` window. Top-level ZIP/TAR inputs use the file-backed archive streams at any size. Parser dispatch uses a static registry slice (no eager `Vec`); plain line diffs do not query tree-sitter grammars, ProGuard mappings load only when the DEX parser runs, packer sampling is bounded to 8 MiB in lazy mode, and the CLI defaults lazy runs to `--jobs 1` unless `--jobs` is explicit. The thread-local `parallel` scope makes `--jobs 1` and lazy runs execute the document/workbook/structured/ARSC/DEX side joins and decompilation iterators sequentially without initializing rayon's global pool. Passing an explicit `--jobs N` restores parallel container work while retaining the streaming parsers. Streaming helpers return `None` on length/metadata races and fall back to the bounded full-read path.
- `ProgressHandle` is a thread-safe stderr sink. It reports entry counts and accepts messages from the engine and Kaspersky scanner; `--progress` forces it, `--no-progress`/`--quiet` disable it.
- Kaspersky integration auto-detects `avp.com` under common installation paths, checks the `AVP*` service state, and runs `SCAN ... /i0 /R:<temp-report>`. `/i0` is report-only: no disinfection or deletion. Threats abort with exit code `2`; a missing installation or stopped service is a warning. Reports are decoded from UTF-8/UTF-16 and parsed for detection lines.
- Linked inputs (HTTP(S) files and Git repositories) run the Kaspersky scan by default after download/clone. `--no-security-scan` skips it; `--security-scan` forces a scan for local comparisons.

## Packed Application Detection

- `packers.rs` inspects executable section names (UPX0/UPX1, .aspack, .themida, .vmp0/.vmp1, .enigma*, .mpress*, .pec, .nsp*, .armadillo, .obsidium, .pelock, .telock, .molebox, .boxed, .rlpack). APK/AAB inputs are checked for known shell libraries (360 Jiagu, Tencent Legu, Bangcle, Alibaba, Baidu, Naqu, NetEase). Raw embedded strings are intentionally not used as evidence, preventing the tool's own signature table from flagging its executable.
- Detection reads at most 64 MiB; larger executables are sampled at the head and tail so detection stays bounded. Lazy mode lowers the full-read ceiling to 8 MiB and keeps the same head/tail sampling; APK/AAB detection reads only ZIP central-directory metadata in both modes.
- The CLI prints the detected packer and evidence, warns about license/legal implications, and prompts `Continue analysis? [y/N]`. `-y` approves; non-interactive runs without `-y` exit 2. Accepted detections are appended to report warnings.

## Completely Different Verdict

- `DiffReport.difference_ratio` stores the measured fraction of changed content; `DiffReport.completely_different` is true when it exceeds 99% (`COMPLETELY_DIFFERENT_THRESHOLD = 0.99`).
- Text and binary leaves use `(changed_bytes / left_bytes + changed_bytes / right_bytes) / 2`, where `changed_bytes` counts unequal positions plus the length difference; zero-length sides are handled explicitly.
- Images, tables, workbooks, notebooks and audio use semantic ratios: pixel ratio, changed rows / max rows, changed cells / max cells, and changed waveform windows / total windows.
- Directories and archives average each entry's content ratio over the container's total entries. Entries present on only one side count as fully changed, and nested containers recurse. A container whose every entry has a small edit therefore stays below the threshold; a fully replaced container still qualifies. This replaces the old "any changed entry / total entries" rule for containers.
- Structured documents, syntax trees and token diffs do not have a reliable total, so they leave `difference_ratio` unset instead of fabricating a zero. They can still be `DIFFERENT`.
- Verdicts are `IDENTICAL`, `MINIMAL CHANGES` (<1%), `MINOR CHANGES` (1-25%), `DIFFERENT` (25-50%), `MOSTLY DIFFERENT` (50-99%) and `COMPLETELY DIFFERENT` (>=99%). A complete-change verdict appears automatically; `--detail full` and `--verdict`/`--verd` show the full verdict and percentage in other cases.
- ANSI, Markdown, HTML and JSON expose the verdict and ratio; the normal `DIFFERENT` status and exit code are unchanged.

## Runtime Errors

- Input paths are checked after remote/link resolution. A missing input produces `error: input not found`, a `left:`/`right:` path line and a spelling hint instead of a raw localized OS error.
- Other failures are rendered as a concise cause chain. `std::io::ErrorKind` is translated to English descriptions (`file or directory not found`, `permission denied`, `invalid or malformed data`, `operation timed out`, and so on) with the OS error code retained.
- Hints cover missing paths, permissions, truncated data, timeouts and other common cases.
- ANSI styling is used only when stderr is a terminal and neither `--no-color` nor `NO_COLOR` is set.

## Packed Tree-sitter Grammar Data

To avoid linking tens of megabytes of raw parser tables in syntax-enabled builds,
`crates/diff-packed-syntax` replaces the upstream tree-sitter grammar crates:

- Each enabled language links only generated lexer/scanner C code (compiled by
  `cc` in `build.rs`) plus a small XZ/LZMA2-compressed blob under `blobs/`.
  Blobs are included through feature-gated `include_bytes!`, so `minimal`
  contributes no grammar data and `standard` only includes its seven
  syntax-core languages.
- On first use, `diff-core::diff::tokens::language_for_name` calls the packed
  API; the blob is decompressed in memory, a `TSLanguage` and its arrays are
  reconstructed by the C runtime in `c/runtime.c`, and the resulting
  `tree_sitter::Language` is cached in a `OnceLock` for the process lifetime.
  Only the language actually used is decompressed; all 23 language blobs total
  about 2.12 MiB compressed (2,227,520 bytes, roughly 24x smaller than the
  50.41 MiB raw tables) and at most about 12.7 MiB raw for SQL. The blobs use a
  4 MiB LZMA2 dictionary tuned for parser tables (`lc=0, lp=1, pb=2`) so
  one-time language load keeps bounded memory while maximizing compression.
- Parser ABI versions 14 and 15 are preserved (including ABI14 4-byte lex-mode
  entries and keyword-capture token fields); raw array layouts, symbol/field
  name tables, supertype maps, reserved words and external scanner callbacks are
  rebuilt faithfully. The C builder validates blob bounds and magic, and returns
  null on malformed data so `language_for_name` can fall back to text mode.
- The packed crate is the single FFI boundary (`#![allow(unsafe_code)]` limited
  to `LanguageFn::from_raw` and C declarations); `diff-core`, `diff-cli` and
  `diff-engine` keep `#![forbid(unsafe_code)]`.

## Post-2.0.1 Multi-Agent Capability Expansion (working tree)

A five-workstream capability pass extended existing diff families and added a
new 3D asset family without changing report schema or CLI semantics:

- **Arrow IPC compressed bodies and intervals (`arrow_ipc.rs`)**: record-batch
  and dictionary-batch bodies with `LZ4_FRAME` or `ZSTD` `BodyCompression` are
  decoded per buffer (8-byte little-endian uncompressed-length prefix, `-1`
  stored uncompressed) with exact-size streaming decompression, 64 MiB
  per-buffer/128 MiB per-batch caps and per-column failure markers. Interval
  `YearMonth`/`DayTime`/`MonthDayNano` values decode to deterministic component
  objects with endian/validity/row-cap handling; both file and stream
  containers and nested/dictionary columns are supported.
- **Redis RDB verification and compact-encoding semantics (`redis_rdb.rs`)**:
  RDB v5+ CRC64 footers use the reflected Jones polynomial, known-vector
  tested and reported as `validated`/`computed`/`matches` (zero checksum is
  `disabled`); non-zero mismatches reject the file. Listpack, ziplist, intset,
  zipmap and quicklist/quicklist2 nodes are decoded semantically into
  field/value or member/score/item collections with counts, preview/full
  arrays, semantic digests, TTL-triple tolerance and bounded
  malformed/truncated per-key fallback markers. Stream listpack payloads stay
  digest/summary based.
- **PyTorch numeric parity (`pytorch.rs`, `tensor_stats.rs`, `model_diff.rs`)**:
  standard scalar dtypes decode to bounded per-tensor statistics honoring
  byteorder, `storage_offset`, positive/zero/negative strides and gather caps,
  with `stats_status` markers for unsupported/invalid cases. Pairwise
  `numeric_comparisons` read matching storage ZIP entries on both sides under
  per-side decompression budgets and emit the same delta metrics as NumPy,
  safetensors, GGUF and ONNX.
- **GLB / glTF 2.0 (`glb.rs`, `model.rs`, `detect.rs`, `engine.rs`,
  `structured.rs`, `support.rs`)**: new `FileKind::Glb` semantic parser
  validates the GLB v2 header/chunks (JSON first, optional BIN second, 4-byte
  alignment/padding), ignores unknown chunks per spec while recording bounded
  payload digests, preserves the full glTF JSON under `document`, and derives
  scene/node hierarchy/transforms/cycles, mesh/material/accessor/bufferView/
  buffer validation, animation/skin/texture/image/sampler/camera summaries and
  bounded BIN/bufferView/data-URI SHA-256 digests. Text `.gltf` remains JSON.
- **Similarity-aware inline word diff (`text.rs`)**: multi-line delete/insert
  blocks align lines with a bounded weighted monotonic DP over sorted unique
  word/camelCase tokens and character bigrams (Dice similarity); unmatched
  extra lines get no spans, dissimilar lines are not force-paired, and
  per-block/total cell budgets retain the legacy positional fallback for huge
  blocks. Single-line replacements, case/whitespace normalization, CRLF and
  non-ASCII handling are preserved.

## Existing Format Depth Extensions (post-2.0.0-pre3)

A bounded depth-extension batch enriched existing formats without adding new
format families or dependencies:

- **Documents (`documents.rs`, `documents_extra.rs`)**: DOCX resolves
  `styles.xml`, theme fonts/colors, numbering definitions, hyperlink
  relationships and section-scoped header/footer references; PPTX adds slide
  size, legacy/modern comments, sections, bounded layout/master summaries and
  semantic chart series/categories/values with embedded chart workbook hashes;
  PDF adds bounded XMP metadata and embedded font descriptor summaries; ODT/ODP
  block parsing shares entity/whitespace/annotation/tracked-change behavior with
  `documents_extra.rs`; EPUB chapter paragraph/heading blocks participate in
  mixed-document block mapping (`FileKind::Epub` is a document kind).
- **Columnar/data (`tabular.rs`, `arrow_ipc.rs`, `hdf5.rs`, `duckdb.rs`)**:
  ORC decodes bounded flat primitive column streams (PRESENT, Direct/RLEv1/
  RLEv2/boolean/dictionary, Zlib/Snappy/Zstd/LZ4) with row/byte budgets and
  per-column unsupported markers; Arrow IPC decodes nested/complex columns and
  replacement/delta dictionary batches; HDF5 decodes chunked datasets across
  v1/v2 B-tree, single, implicit and fixed-array indexes with shuffle/deflate/
  fletcher32/snappy/zstd/lz4 filters and traverses old-style group B-trees and
  dense fractal-heap links; DuckDB verifies header/block checksums and decodes
  metadata sub-block chains, free-list checkpoint metadata and bounded catalog
  schema/table/column/checkpoint pointer metadata. `parse_structured_with_budget`
  wires ORC into the shared tabular row/budget path.
- **Filesystems/archives (`filesystems.rs`, `exfat.rs`, `udf.rs`, `rar.rs`,
  `android_lp.rs`)**: FAT/NTFS/HFS+/HFSX/exFAT/UDF perform bounded recursive
  directory traversal and per-file payload SHA-256/previews with depth, entry,
  chain, cycle and byte caps plus unsafe-path rejection; NTFS adds non-resident
  `$DATA` runlists, `$ATTRIBUTE_LIST` merging and index traversal; HFS+ adds
  catalog leaf/overflow traversal and decmpfs metadata; RAR adds stored-method
  entry digests and explicit content status markers; Android LP adds checked
  extent byte-range summaries.
- **Windows artifacts (`regf.rs`, `lnk.rs`, `evtx.rs`)**: REGF reassembles `db`
  big-data cells and reports transaction-log/backup roles; LNK decodes typed
  PropertyStore payloads and common ID-list item bodies; EVTX supports nested
  BinXML substitutions, namespace mappings and structured array values.
- **Bytecode/disassembly (`java_class.rs`, `pdb.rs`, `disassembly*`)**: Java
  class adds runtime/parameter/type annotations, AnnotationDefault, Module
  attributes and MethodParameters; PDB adds bounded CodeView TPI/IPI record
  decoding and MSF 2.0 payload summaries; embedded disassembly adds big-endian
  ARM/AArch64, `$a`/`$t`/`$d` mode inference, section instruction caps and
  RISC-V/PowerPC FP/vector/rotate subsets.
- **Text/keys (`detect.rs`, `merge.rs`, `text.rs`, `text_stream.rs`,
  `engine.rs`, `openssh_key.rs`)**: lossy decode warnings propagate as warnings
  and `DetailTruncated` completeness; BOM-less UTF-16 is handled consistently
  in detection/merge; extensionless GBK uses bounded sniffing; OpenSSH key
  parsing models additional SK/certificate types, ECDSA/SK signature parts and
  security-key/WebAuthn attributes, with full-blob validation for
  option-prefixed `authorized_keys` detection.

All new traversals use checked arithmetic, explicit caps and deterministic
ordered output; malformed inputs keep the existing binary-diff fallback.

## Supported Format Catalog

- `diff-cli/src/support.rs` contains a static catalog of 112 format families, 368 aliases and 13 categories with summaries, diff capabilities and notes.
- `--support` prints the overview grouped by category with counts, alias lists and quick-use commands (`all`/`list` are explicit equivalents); `--support FORMAT` resolves a case-insensitive name or alias to a detailed card: summary, names/aliases, numbered capabilities, limits/notes, related options (category defaults plus `--flag` references discovered in the entry), example invocation and related formats.
- `--support categories` lists categories with counts; `--support category:<name>` (or a bare category name) lists that category; `--support search:<term>` performs case-insensitive full-text matching across names, aliases, categories, summaries, capabilities and notes. Unknown formats, categories and empty search results exit `2` with guidance.
- The catalog is display-only: it does not change format detection, dispatch or comparison behavior.
- `--version` intentionally omits the feature list; use `--support` for capability discovery.

## Cargo Features and Build Variants

- `diff-core` keeps the Tree-sitter runtime always linked but gates every grammar crate behind a `lang-*` feature (`lang-rust`, `lang-python`, `lang-javascript`, `lang-c`, `lang-go`, `lang-java`, `lang-lua`, `lang-bash`, `lang-cpp`, `lang-c-sharp`, `lang-ruby`, `lang-swift`, `lang-typescript`, `lang-kotlin`, `lang-php`, `lang-sql`, `lang-powershell`, `lang-scala`, `lang-dart`, `lang-elixir`, `lang-haskell`, `lang-zig`). `syntax-core` selects Rust, Python, JavaScript, C, Go, Java and Lua; `syntax-full` adds Bash, C++, C#, Ruby, Swift, TypeScript/TSX, Kotlin, PHP, SQL, PowerShell, Scala, Dart, Elixir, Haskell and Zig. Kotlin uses `tree-sitter-kotlin-ng` and SQL uses `tree-sitter-sequel` for tree-sitter 0.26 compatibility.
- `pdf-report` gates `printpdf` (`report.pdf` and `report-overlay.pdf`); without it `--pdf-visual` still writes HTML, PNG, JSON and the `lopdf`-based `report-vector.pdf`. `pdf-fallback` gates the optional `pdf-extract` pass used when the built-in `lopdf` page extractor finds no text.
- `diff-cli` forwards the syntax/PDF features. `linked-input` gates `ureq`, the embedded Windows aria2 asset and HTTP(S) file downloads. `remote` implies `linked-input` and adds `quick-xml`, `ssh2`, `smb2` and `tokio` for WebDAV/SFTP/SMB. Local `--git-history` and `git` clone support need none of those network crates.
- `diff-core` defaults to `syntax-core`; `diff-cli` defaults to `syntax-core` as well. `full` enables `syntax-full`, `pdf-report`, `pdf-fallback` and `remote`. `language_for_name` compiles only enabled match arms; disabled languages fall back to text diff with a warning. Disabled URL inputs fail with a message naming the required feature.
- `minimal = --no-default-features`, `standard = --no-default-features --features syntax-core`, `full = --all-features`. The release workflow builds all three combinations for every platform.

## Version and Build Metadata

- The package/display version is `2.0.2`, codename `Cyprus`.
- `tools/bump-version.py <version> <codename>` updates `Cargo.toml`, `Cargo.lock`, `TOOL_CODENAME`/`TOOL_VERSION`, the CLI version constants, the version CLI test, README and this document. `python tools/bump-version.py --check` verifies they agree and runs in CI and the release preflight job.
- `diff-cli/build.rs` captures the git commit, Cargo target/profile and `rustc --version` at compile time. Missing git data falls back to `unknown`. `SOURCE_DATE_EPOCH` pins the embedded build timestamp for reproducible builds.
- `-V` prints the short one-line version (`diff-everything <version> (<codename>) built <UTC>`); `--version` is handled before comparison startup and prints an aligned bordered card with title/version and rows for commit, build profile/target, build time, rustc, license and repository. The card uses ANSI accents only when stdout is a terminal and neither `--no-color` nor `NO_COLOR` is set; piped output is plain and aligned. Clap's automatic version flag is disabled so `-V` and `--version` keep their distinct short/long behavior while `--help` retains the `-V, --version` entry. Build metadata is display-only and does not affect diff behavior.

## Release Automation

- `.github/workflows/release.yml` triggers on `v*` tags. A preflight job runs `tools/bump-version.py --check`, requires the tag to equal `v` + the Cargo package version, and classifies hyphenated versions (for example `2.0.0-indev1219`) as pre-releases.
- The build matrix crosses three native platforms (Windows x86_64, Linux x86_64, macOS arm64) with three feature combinations (`minimal`, `standard`, `full`), producing nine archives. Each job runs fmt (once), Clippy and the workspace tests for its feature combination, builds the release binary with those exact flags, packages the binary with README/LICENSE/third-party notices, attests build provenance and uploads artifacts.
- A release job generates one CycloneDX 1.5 SBOM per feature combination (`tools/generate-sbom.py --manifest-path crates/diff-cli/Cargo.toml` plus the matching feature flags), writes `SHA256SUMS`, and creates the GitHub release with `docs/releases/v<TAG>.md` notes when present. Pre-releases pass `--prerelease --latest=false`; stable releases are marked Latest.
- `docs/RELEASING.md` records the complete manual and automated checklist.

## Performance and Safety Boundaries

- Files below `max_file_bytes` are read into memory at once.
- Larger files use 64 KiB streaming comparison and emit a summary only.
- Directories build a file table before comparison for statistics and truncation.
- ZIP comparison is streaming: the central directory is scanned once into metadata, payloads are decompressed on demand, unpacked sizes are pre-checked, and changed pairs are materialised in bounded 32 MiB batches. Uncompressed TAR records payload byte ranges in its catalog; CPIO and AR/DEB use the same catalog-plus-slice reader. Compressed TAR, 7Z, RPM, CAB, ISO and XAR still materialise entries. Every archive reader (ZIP, 7Z, TAR, RPM, CAB, ISO, AR, XAR, CPIO) reads each entry through the same bounded read (`read_bounded`: at most `limit + 1` bytes) and skips entries that exceed the per-file limit. XAR checks the declared table-of-contents size against the limit before reserving memory (and caps the reservation), reads the compressed TOC and payloads through the bound, and ZIP LZMA bounds the compressed stream as well as its output.
- `max_depth` counts container levels from the input root (depth 0): leaves are compared while `depth <= max_depth`, and every container (directory, archive or compressed stream) expands only while `depth < max_depth`. A directory at the limit is reported as one `directory depth limit reached` node instead of being scanned, matching how archives at the limit are reported.
- Unpacked data is bounded by a shared `ResourceBudget` (`max_expanded_bytes`, default 1 GiB): every archive reader and decompressor charges the bytes it materializes atomically, so parallel workers cannot race past the cap, and the budget latches when spent. Document package reads reserve the declared entry size before decompressing, read only within that reservation and settle to the actual byte count; this also bounds in-flight memory when `--no-file-size-limit` relaxes the per-entry cap. Directory scans stop at the entry limit instead of enumerating trees that cannot be compared anyway. Input-skipping truncations propagate as `ComparisonCompleteness::Truncated` through `DiffNode::completeness_of()` into `DiffReport.completeness`, and the CLI exits `3` for an equal-but-truncated comparison. Report-detail caps propagate `DetailTruncated` (merged below input truncation); all input was compared, so exit codes are unchanged, and renderers put a partial-count qualifier plus the first input-limit warnings next to the summary. Files above the per-file limit are read through `limit + 1`-byte bounded reads, so growth between the metadata check and the read (TOCTOU) cannot push past the limit.
- Per-entry progress bars are only created for entries at least 128 KiB; smaller entries advance the archive counter without per-entry overhead. `--no-decompile` keeps full detail while skipping the expensive DEX/native decompilation path; `--no-dex-decompile` and `--no-native-disasm` split that opt-out by pipeline so one can stay active while the other is skipped.
- Embedded disassembly selects decoders from the parsed object architecture and endianness: yaxpeax-x86 for x86/x64, yaxpeax-arm for ARM/AArch64 (including big-endian word reads and `$a`/`$t`/`$d` mapping-symbol mode inference), and bounded in-tree `disassembly/riscv.rs` (RV32I/RV64I base integer, M/A subset, common compressed RVC 16-bit, rotations and added FP/vector subsets) and `disassembly/powerpc.rs` (PowerPC/PowerPC64 integer load/store, arithmetic/logical/rotate/multiply/divide, compare, branch/branch-register, CR/system basics, 64-bit rotates and added FP forms; big and little endian) decoders with a bounded section instruction cap. ELF machine types 243/20/21 map through `object` to `Riscv32`/`Riscv64`/`PowerPc`/`PowerPc64`; Mach-O/COFF architectures use the same object mapping, and executable symbol records include their architecture. Absolute direct branch/call targets are emitted for symbol resolution and normalized by `native_semantic` before block hashing; RISC-V/PowerPC call and branch mnemonics participate in function/call/block classification.
- Native disassembly validates/discards nonconforming encodings (for example yaxpeax-arm LDRD with `Rt=15`) and isolates each decode/format step and the outer disassembly/DEX call with `panic_guard::catch_silent`, so a malformed instruction becomes endian-aware raw `.hword`/`.word` fallback data, an unexpected decoder panic degrades that file to the binary comparison with a warning, and worker threads never abort the report. The panic hook is filtered only on the guarded thread.
- Every format parser is dispatched through the same panic guard in a child context: an unexpected parser panic discards that parser's partial counters/warnings and falls back to the binary comparison with a `"{parser} parser panicked"` warning. Directory and archive worker closures catch panics per entry (archive entries fall back to binary; generic entry workers return a truncated `Unsupported` node with a warning), and shared ZIP/TAR/in-flight mutex locks recover from poison instead of cascading. The CLI installs a friendly panic hook and catches any remaining root-level unwind, printing a single `internal error` line and exiting `2` instead of the raw panic/exit `101`.
- Parsing safety: format parsers avoid `unwrap`/`expect`/`unreachable!` panic paths, serialization readers use checked fixed-width extraction, WOFF declared decompressed sizes only drive bounded reads with lazy capacity, and ISO directory traversal counts records (100,000 cap, depth cap) so malformed directory extents cannot loop forever. The corrupted-fixture corpus mutates one representative fixture per directory/extension pair five ways (truncated header/body, corrupted last/mid/header bytes) and asserts every comparison returns without a parser-panic warning.
- DEX comparison classifies `R`/`R$*` resource holders, `ACC_SYNTHETIC` classes and synthetic lambda/trampoline name patterns. By default generated classes are folded into a compact summary while still influencing `Different`/`Equal`; `--include-dex-generated` renders them like ordinary classes and `--ignore-dex-generated` removes them from the comparison entirely. Large one-sided/changed class caps and omitted class bodies mark detail truncation, not skipped input.
- A top-level file larger than 2 MiB gets a byte-oriented progress bar while it is read; for archives progress uses two terminal lines: the root file bar plus entry counter on the first line, and the actively unpacked entry byte bar on the second line while ZIP data is decompressed. Nested archive expansion replaces the outer entry bar; a weak-reference ticker keeps the spinner moving during CPU-heavy parsing. Binary comparisons summarise a one-sided suffix as a tail descriptor instead of emitting unbounded hex rows.
- Concise detail is a display-only cap (`--detail N`, default 10; `--detail full` disables it). The CLI puts the cap in `DiffOptions.concise_limit`; text hunk collection, table row comparison, workbook cell comparison, document block parsing and slide parsing stop at the effective display cap. Those parsers still compare enough to determine `Different`/`Equal`, but the cap never marks `ComparisonCompleteness::Truncated` or `DetailTruncated` and never changes the exit code. The final `concise::apply` pass only handles remaining structures and nested lists.
- The scheduler bounds the parallel work set, not just the thread count: each file task acquires its footprint (left + right size) from an in-flight gate (`max_inflight_bytes`, default 256 MiB, `0` disables) before its contents are read. Leaf tasks release it when the node is built; container tasks release it before recursive expansion so a parent buffer cannot wait on children that need the same gate. Tasks larger than the budget are clamped and run alone. Entry results are aggregated chunk by chunk (`jobs x 8` keys per chunk, key order preserved) so only a bounded number of finished nodes is resident before their contexts merge.
- `Package` charges document part reads and media hashing to the shared `ResourceBudget`, enforces a per-entry bound, and returns a budget error that the engine converts into a truncated document node. XLSX metadata records the actual used-cell range during its existing XML scan; `read_workbook` rejects an oversized dense bounding box before Calamine allocates it. `max_workbook_cells` is a single workbook-wide budget. 7z uses a seen-entry counter with `ctx.omit()`, `DirectoryDiff.truncated` is the merged scan/comparison flag, and CSV/DOCX table readers stop at bounded input caps.
- Document parsing reuses one `diff/package.rs::Package` per side for DOCX/PPTX/ODT/ODP and XLSX metadata. Media hashing streams through a reused 64 KiB buffer. PDF text, positioned blocks, metadata and page geometry are derived from one `lopdf::Document` per side, and each page content stream is decoded once for both text and blocks; left/right document/workbook parsing runs through `rayon::join`.
- Text diffs strip common line prefixes/suffixes, use patience for large changed middles, hand large ranges without unique line anchors to `diff-engine` token dispatch (exact bounded Myers within a work budget, then content-defined small-file chunking with bounded candidate storage and run-verified diagonal-aware anchors), stop building hunks at the detail cap, and skip word-level span generation above a configurable row threshold. Structured diffs short-circuit equal subtrees, trim equal array edges and fingerprint large arrays; directories and archives pair unmatched entries by `(size, SHA-256)` for rename/move reporting, hashing only unmatched entries and holding an in-flight permit while a directory file is hashed. CSV/TSV infer a unique implicit key when `--key` is absent and warn about it.
- Format dispatch goes through a parser registry: a `FormatParser` trait maps each `FileKind` to one of fourteen parsers (text, structured, notebook, sqlite, executable, dex, font, table, image, compression, archive, document, workbook, binary). Each parser owns its depth gate and reader and charges unpacked bytes through the shared context, so adding a format means implementing the trait and registering it — the dispatcher and resource model stay untouched.
- Symbolic links are not followed.
- All limits are exposed through `DiffOptions`. `--max-file-bytes` overrides the 64 MiB per-file detailed-diff limit; `--no-file-size-limit` sets `UNLIMITED_FILE_BYTES` (`u64::MAX / 2`) so the same code paths keep overflow-safe `limit + 1` reads while allowing arbitrarily large real files.
- `--no-entry-limit` sets directory, archive, document-block and slide limits to `usize::MAX`; `--max-entries` applies the same value to all four. `--no-limits` additionally removes row, hunk, structured-change, table, workbook, depth and PDF page limits; the individual limit flags conflict with it. These options intentionally trade memory/runtime for completeness.
- `cargo build --release` is the single optimized profile: `opt-level = 3`, thin LTO, four codegen units and symbol stripping. `cargo test --release` reuses the same dependency artifacts, so the shipped binary and the release test run come from one profile. The embedded Windows aria2 binary is zstd-compressed and decompressed on first use.
- Integration tests use one target (`tests/integration.rs`) with the six case modules under `tests/cases/`; this avoids six independent links of the full dependency graph.
- Unit tests live outside the source tree in `tests/unit/<source path>.rs` (for example `tests/unit/diff/text.rs` for `src/diff/text.rs`). Each source file mounts its tests with `#[cfg(test)] #[path = "..."] mod tests;`, so they keep private access while `src/` contains no test code.
- Directory/archive workers share an `Arc<GlobSet>` exclusion matcher, merge sorted keys in linear time, and avoid per-entry key clones and progress formatting when progress is disabled.
- Both workspace crates forbid `unsafe` code. ANSI output sanitizes untrusted control characters, the TUI has an RAII terminal cleanup guard, and Kaspersky report reads are capped at 4 MiB.
