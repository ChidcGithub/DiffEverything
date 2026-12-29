![DiffEverything social preview](docs/assets/social-preview.png)

# DiffEverything

[![CI](https://github.com/ChidcGithub/DiffEverything/actions/workflows/ci.yml/badge.svg)](https://github.com/ChidcGithub/DiffEverything/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/ChidcGithub/DiffEverything?include_prereleases&sort=semver)](https://github.com/ChidcGithub/DiffEverything/releases)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![Rust 1.88+](https://img.shields.io/badge/rust-1.88%2B-orange.svg)](https://www.rust-lang.org)
[![Platforms](https://img.shields.io/badge/platform-Windows%20%7C%20Linux%20%7C%20macOS-lightgrey.svg)](#install)

**Semantic diff for everything** — a fast, local, single-binary CLI written in Rust that compares text, code, structured data, AI models, documents, archives, disk images and executables by structure, not just bytes.

![DiffEverything terminal screenshot](docs/assets/screenshot.png)

## Why DiffEverything

- **Format-aware, not just byte-aware** — semantic trees for JSON/YAML/TOML/XML/HTML/plist, key-aware tables and spreadsheets, PDF/DOCX/PPTX/EPUB, SQLite/Parquet/Arrow/HDF5, AI checkpoints, ELF/PE/Mach-O disassembly, archives and disk images.
- **Cross-format** — compare `YAML` vs `JSON`, `PLIST` vs `JSON`, `PDF` vs `DOCX` and other formats through a common normalized tree.
- **Built for real artifacts** — single files, directories, archives, three-way merge, directory sync, binary patches and reusable reports in ANSI, JSON, Markdown, HTML or unified diff.
- **Fast and memory-bounded** — streaming paths, shared expanded-byte budgets, `--lazy` minimal-memory mode and parallel directory/archive comparison.
- **Safe on hostile input** — bounded parsers with panic isolation; malformed or unsupported files fall back to binary comparison with a warning.
- **Deterministic and local** — no service required, stable report envelope (`schema_version: "2.0"`), reproducible release builds, SBOMs and checksums.

## Install

### Prebuilt binaries

Download the latest [GitHub Release](https://github.com/ChidcGithub/DiffEverything/releases). Releases ship `minimal`, `standard` (default) and `full` archives for Windows x64, Linux x64 and macOS arm64, plus `SHA256SUMS`, CycloneDX SBOMs and build-provenance attestations. See [Build Variants](#build-variants) for the differences.

### Build or install from source

Requires Rust 1.88+ (MSRV; CI/release toolchain is Rust 1.100.1).

```bash
# install the standard binary directly from Git
cargo install --locked --git https://github.com/ChidcGithub/DiffEverything.git --package diff-cli --bin diff-everything

# or clone and build release variants locally
git clone https://github.com/ChidcGithub/DiffEverything.git
cd DiffEverything
cargo build --release -p diff-cli                 # standard (default syntax-core)
cargo build --release -p diff-cli --all-features  # full
```

**Current release: 2.0.2 (Cyprus)** — stable release. See the [release notes](docs/releases/v2.0.2.md), [Build Variants](#build-variants) and [docs/RELEASING.md](docs/RELEASING.md).

## Quick Start

```bash
# rich semantic diff in the terminal
diff-everything old.yaml new.yaml

# compare only SHA digests (128-bit truncated SHA-256 or full SHA-256)
diff-everything old.bin new.bin --sha256
diff-everything old.bin new.bin --sha128

# key-aware CSV comparison
diff-everything old.csv new.csv --key id

# compare documents and emit Markdown
diff-everything old.docx new.docx --format markdown --output report.md

# list supported formats, inspect one format, browse categories or search
diff-everything --support
diff-everything --support parquet
diff-everything --support categories
diff-everything --support search:parquet
```

Example output:

```text
$ diff-everything fixtures/structured/old.yaml fixtures/structured/new.yaml
DiffEverything 2.0.2 (Cyprus)
left     old.yaml  [yaml | 119 B]
right    new.yaml  [yaml | 136 B]
status   [DIFFERENT]
summary  1 files/entries compared | 1 changed | 5 structured changes

-- Changes -------------------------------------------------------------
~ YAML: 5 change(s)
  + $.features[3]: "yaml"
  ~ $.settings.max_file_mb: 64 -> 128
  ~ $.settings.theme: "light" -> "dark"
  ~ $.version: "0.1.0" -> "0.2.0"
```

More examples are below under [Usage Examples](#usage-examples).

The design draws on diffoscope, Graphtage, difftastic, Open Diff, uni-diff, diff-pdf, nbdime, HDiffPatch and others. See [docs/REFERENCES.md](docs/REFERENCES.md).

## Features

| Area | Formats | Capabilities |
|---|---|---|
| Text / code | Any text, UTF-8 / UTF-16 / GBK, `.reg` exports | Line diff with CRLF/LF/CR-only/mixed line-ending handling, missing-final-newline preservation under ignore options, UTF-8 BOM validation, BOM-stripped/declared UTF-16 endianness decoding, conservative BOM-less UTF-16 ASCII-heavy detection, lossy-decode warnings/completeness markers, BOM-less UTF-16 merge handling, bounded extensionless GBK sniffing, context, similarity-aware multi-line word-level highlights (inserted/deleted lines aligned by token and character-bigram similarity), ignore whitespace / case |
| Syntax-aware | Rust, Python, JS/JSX, TS/TSX, C, C++, Go, Java, Kotlin, Bash, Ruby, C#, Swift, Lua, PHP, SQL, PowerShell, Scala, Dart, Elixir, Haskell, Zig | tree-sitter token diff with iterative collection and early `max_tokens` limit, full syntax-tree diff (`--mode tree`) with exact-text leaf preference and precomputed signatures, bounded syntax-event graph diff (`--mode graph`, including non-local moves with content-similarity pairing, correct move depth, complete truncation counts and pair-aware stable anchors), comment ignoring; grammar tables are stored compressed in the binary and decompressed lazily in memory on first use; new grammars are feature-gated (`syntax-full`) |
| Structured data | JSON / JSON5 / YAML / TOML / INI / XML / HTML / Plist (XML + binary) / Pickle / Gettext (.mo) / OpenAPI | Semantic tree diff with path-level added / removed / changed, equal-subtree short-circuiting, array prefix/suffix trimming, stable fingerprint alignment; YAML merge keys/anchors/non-string keys/multi-document/custom tags/non-finite floats; TOML canonical UTC date-times and non-finite floats; XML entity/character-reference decoding and tag validation; HTML whitespace preservation for pre/textarea/script/style; INI quote-aware comments and escaped values; bracket-quoted unambiguous paths for keys with dots/special characters; expanded OpenAPI breaking-change rules (inline schema, content/parameter removal, enum and constraint tightening); Gettext `.mo` revision/overflow bounds, folded/quoted charset parsing, UTF-8 fallback and deterministic duplicate ordering |
| Config & records | JSON Lines / NDJSON, Java `.properties`, `.env`, BSON, HCL / Terraform | JSONL records parsed line-by-line with line-numbered errors; `.properties`/`.env` key/value parsing with comments, escapes, continuations, quoting and `export`; bounded BSON decoder covering nested docs/arrays, ObjectId, binary, regex, dates, timestamps, decimal128, code-with-scope and min/max keys; practical HCL subset with attributes, labelled blocks, literals, heredocs, lists/maps and raw-expression preservation |
| AI / model files | NumPy `.npy`/`.npz`, safetensors, GGUF, ONNX, PyTorch `.pt`/`.pth`/`.ckpt`, TensorFlow Lite `.tflite`, FlatBuffers `.fbs`/`.fb`/`.flatbuffer` | Safe `.npy` header parsing (dtype, shape, Fortran order) with payload SHA-256, numeric statistics and pairwise delta metrics; recursive `.npz` entries; safetensors header validation, per-tensor dtype/shape/offsets/SHA-256/statistics plus model summary; GGUF typed metadata, exact tensor payload digests/padding, dequantized statistics for Q4_0/Q4_1/Q5_0/Q5_1/Q8_0 and scalar types plus model summary; schema-aware ONNX protobuf decoding with graph/operator/parameter summary, tensor statistics/digests, pairwise numeric deltas for matching initializers and preserved unknown fields; ZIP-based PyTorch checkpoints (`data.pkl` entry detection or extension fallback) with bounded ZIP directory/streaming SHA-256 digests, a no-execution pickle virtual machine extracting `_rebuild_tensor`/`_rebuild_tensor_v2`/`_rebuild_tensor_v3`/parameter metadata (storage key, dtype, shape, stride, offset, requires_grad) plus storage key to `<prefix>/data/<key>` mapping, version and byteorder, bounded per-tensor numeric statistics for standard dtypes (byteorder/storage_offset/stride aware, sampled above 16M elements, explicit status markers for unsupported dtypes or invalid layouts) and pairwise numeric delta metrics for matching tensors (`numeric_comparisons`); TensorFlow Lite (`TFL3` at offset 4) via a bounded checked FlatBuffers reader covering model/operator codes/subgraphs/tensors/quantization/operators/buffers (in-place SHA-256)/metadata/signature definitions; FlatBuffers `.fbs` schema text (namespace, includes, attributes, enums, unions, structs, tables, field types/vectors/fixed arrays/defaults/attributes, root_type/file_identifier/file_extension) and generic binary structural validation (root/vtable/table bounds, optional printable file identifier, bounded table probe depth, whole-buffer SHA-256; no schema-decoding claim). Tensor statistics are deterministic and mark `sampled: true` above 16M elements |
| Scientific and imaging data | DICOM `.dcm` / `.dicom`, FITS `.fits` / `.fit` / `.fts`, MATLAB `.mat` (v4 / v5 / v7.3) | DICOM Part 10 preamble + `DICM` and structurally validated raw datasets, explicit VR little/big endian and implicit VR little endian, bounded defined/undefined sequence items and delimiters, key patient/study/series/image metadata with bounded tag digest, pixel data SHA-256 and bounded 8/16-bit uncompressed min/max/mean/histogram summaries; FITS 2880-byte header blocks with 80-character cards, strings/logicals/ints/floats/complex/CONTINUE, sequential multi-HDU primary/image/binary-table/ASCII-table parsing, checked BITPIX/NAXIS/PCOUNT/GCOUNT data sizing, EXTEND/EXTNAME/EXTVER, direct data slice SHA-256 and primitive image statistics with sampled marker; MATLAB v5 miMATRIX/miCOMPRESSED with bounded zlib, numeric/logical/char/struct/cell/sparse classes, bounded recursion/values/digests/statistics with sampled markers, Level 4 basic matrices and Level 7.3 MATLAB user block + HDF5 metadata/hash reuse. Malformed inputs fall back to binary diff |
| Serialized data | Parquet / Avro / ORC / Arrow IPC / HDF5 / CBOR / MessagePack / Protobuf | Parquet structured schema (primitive/group, physical/logical/converted types, nullability, repetition, IDs, nested fields), row/row-group metadata, full row-group traversal up to the configured tabular row/expanded-byte bounds with `rows_truncated` marking, canonical decimal strings, `$float` markers for non-finite values and deterministic map ordering; Avro explicit schema-aware conversion for bytes/fixed/decimal/duration/temporal types, non-finite floats and sorted maps with complete multi-block traversal bounded the same way; ORC checked offset/length/header/postscript/stripe validation, bounded Zlib/Snappy/Zstd/LZ4 metadata/stripe-footer/row-index and data-stream decompression (16 MiB per stream, 64 MiB decoded data total), column schemas/types/paths, file/stripe/row-index column statistics, stripe stream/encoding inventories and row-index positions/counts, plus bounded decoded primitive column rows (boolean, byte/short/int/long, float/double, string/varchar/char, binary, date, timestamp, decimal) supporting PRESENT bitfields and Direct/RLEv1/RLEv2/dictionary encodings with row/byte budgets and per-column unsupported markers for nested/LZO streams; Arrow IPC file (`ARROW1`) and stream metadata via a bounded minimal FlatBuffers reader (schema fields/types/nullability/metadata, dictionaries, record batch row counts, field nodes, column buffer metadata and body SHA-256 digests) plus bounded decoding of record-batch columns including flat primitives (Int/UInt 8/16/32/64, Float16/32/64, Bool, Utf8/LargeUtf8, Binary/LargeBinary, FixedSizeBinary as hex, Decimal128 as canonical decimal strings, Date/Time/Timestamp/Duration, Interval YearMonth/DayTime/MonthDayNano), nested/complex columns (List/LargeList/FixedSizeList, Struct, sparse/dense Union, Map, ListView/LargeListView, RunEndEncoded, Binary/Utf8View) and dictionary batches (replacement and delta, dictionary-encoded column substitution), LZ4_FRAME/ZSTD compressed record-batch and dictionary-batch bodies (8-byte per-buffer length prefix, bounded decompression with exact length validation), with validity bitmaps/null counts and per-batch caps of 1024 rows/column, 16,384 values, 256 columns, 4096 dictionary values and 256 bytes per string/binary value; HDF5 superblock versions 0-3 with lookup3 checksum validation, bounded object header v1/v2 and continuation chunk parsing, compact links plus bounded old-style group B-tree/local-heap and dense fractal-heap link traversal, dataspace/datatype and attribute metadata, bounded compact/contiguous dataset decoding and chunked dataset decoding (v1/v2 B-tree, single, implicit and fixed-array indexes; shuffle, deflate, fletcher32, snappy, zstd and lz4 filters) with scalar/1D/ND fixed-point/floating-point little/big-endian values, fixed strings, basic enum/bool and compound members, raw SHA-256/byte length, up to 65,536 elements/1 MiB decoded in full or sampled prefix with statistics marked `sampled`, plus v3/v4 layouts and filter-pipeline metadata (unsupported filters, extensible-array indexes and legacy v1/v2 layouts remain metadata-only with explicit markers); CBOR/MessagePack values with non-finite `$float` markers, collision-free typed map keys and sorted maps; generic Protobuf wire fields with strict varint/field-number validation; `--detail concise` caps changes, `full` shows every change |
| Databases | SQLite 3 `.db` / `.sqlite`, DuckDB, Redis RDB, LMDB, Berkeley DB, RocksDB SSTable `.sst` / `.ldb` | SQLite: semantic diff of tables, columns, rows, views, indexes and triggers; canonicalized schema SQL (comments, whitespace and keyword/identifier case) while preserving literals; column type/default/not-null/PK/generated metadata, composite foreign keys with update/delete/match actions, `WITHOUT ROWID`/`STRICT` flags; deterministic PK-first row ordering and stable truncation; non-finite REAL and invalid UTF-8 text encoded losslessly; equal databases with different page sizes or layouts compare equal. DuckDB: bounded `DUCK` main header, dual database header slots, active checkpoint selection and block/storage metadata, header/block checksum verification, metadata sub-block chaining with cycle detection, free-list checkpoint metadata and bounded catalog decoding for schemas, tables, columns, table checkpoint pointers and block index pointers (storage versions 64-70; row-group/table data blocks and complex/encrypted catalogs remain metadata-only with explicit markers). Redis RDB: bounded header/AUX/module-aux/function/hash-template/database/expiry/key metadata, strings (integer/LZF), lists, sets, zsets, hashes (including field expiration), quicklists, streams, CRC64 footer verification for version 5+ (zero checksum marked disabled, mismatches rejected), bounded semantic decoding of listpack/ziplist/intset/zipmap/quicklist compact encodings with counts, preview/full arrays, canonical semantic digests and per-key malformed/truncated fallback markers, plus per-db/type counts with canonical key ordering. LMDB: 64/32-bit little/big-endian meta pages, B+tree branch/leaf traversal, overflow and named sub-database handling, sorted logical key/value digests with physical layout excluded from comparison. Berkeley DB: btree/hash metadata pages, btree traversal, hash bucket pages, overflow values and logical entry digests with safe limits (encrypted, legacy 1.85/1.86, duplicate-leaf and recno/queue data pages unsupported). RocksDB SSTable: 48-byte legacy/LevelDB-compatible and 53-byte v1-v8 footer validation, metaindex/properties/range-deletion/index/data block traversal, prefix-compressed blocks, restarts, optional index value delta encoding and two-level indexes, CRC32C block/footer checks, none/Snappy/zlib/bzip2/LZ4/LZ4HC/zstd decompression, sorted logical key/value summaries, SHA-256 digests, compression histograms and bounded properties/truncation markers; physical layout is excluded from semantic comparison |
| Cross-format | JSON ↔ YAML ↔ TOML ↔ INI ↔ XML ↔ HTML ↔ Plist ↔ Pickle | Parse both sides into a common tree, e.g. `YAML+JSON`, `PLIST+JSON`, `PICKLE+JSON` |
| Tables | CSV / TSV | Header, row and cell diff; quote-aware delimiter detection (including multiline quoted headers), explicit `--key` or inferred unique implicit key (with warning), LCS plus similarity-based leftover row pairing, row/column moves, duplicate keys, ragged/extra fields across differing header widths, encoding/BOM detection, trimmed ignored columns, numeric tolerance and non-finite edge cases |
| Spreadsheets | XLSX / XLS / ODS | Worksheet and cell diff; sheet add/remove/reorder/rename (one-to-one rename pairing), hidden sheets/rows/columns (correct 0-based `column[A]` names), merged ranges, sheet-scoped/entity-decoded defined names, resolved drawing paths and chart XML hashes, conditional-formatting rules (including colorScale/dataBar/iconSet/cfvo and x14 ranges), cached values plus optional formulas, quote-aware formula normalization, row insertion/deletion alignment, and moved row/column detection without cascading cell changes |
| Documents | PDF / OFD / DOCX / PPTX | PDF/OFD page-aligned text-block diff with affine-tracked positions, font-aware text decoding (ToUnicode CMap, `/Encoding`, WinAnsi/MacRoman/UTF-16BE/PDFDocEncoding fallbacks), bounded Form XObject traversal, inherited MediaBox/CropBox/Rotate geometry (`crop-box`/`rotation`) aligned to content-paired pages, page sizes/keywords metadata and page add/remove/move detection; OFD `OFD.xml`/`Document.xml` page-order resolution with natural-order fallback, safe template resolution, XML entity decoding, positioned text blocks and style attributes, page sizes, `DocInfo` metadata, media/signature hashes, cross-format block reuse and shared `ResourceBudget`/`max_doc_blocks` truncation propagation; PDF visual rendering validates DPI/page limits, uses deterministic atomic `run-N` output directories, clears stale page renders and maps vector rectangles through inherited MediaBox/CropBox/Rotate geometry; DOCX paragraph/heading/list/table blocks with self-closing style/outline/list/run metadata, nested-table flattening, text boxes, `mc:Fallback`/accepted-revision semantics, precise run/paragraph font metrics, media hashes, ID-scoped footnotes/endnotes/comments and ragged-table padding; PPTX presentation-order slides with real slide-root hidden state, slide-relative relationship resolution, cached streamed media hashes, boilerplate-note filtering, shape/table/group-transform geometry (nested group off/ext/chOff/chExt, rotation/flip, xfrm context), self-closing picture/chart/text-break elements, run font metrics/scheme colors and notes; PDF/DOCX/ODT/PPTX/ODP/EPUB block mapping; DOCX resolves `styles.xml`/theme fonts/colors/numbering definitions, hyperlink relationship targets and section-scoped header/footer references; PDF compares XMP metadata and embedded font descriptors; PPTX compares slide size, legacy/modern comments, sections, bounded layout/master summaries and semantic chart series/categories/values with embedded chart workbook hashes |
| Open documents / mail | ODT / ODP / EPUB / XPS / OXPS / Visio (VSDX / VSDM) / RTF / EML / Markdown / Subtitles (SRT, WebVTT, ASS/SSA) | ODT/ODP block and table diff with metadata/media hashes, XML entities, `text:s`/`text:tab`/`text:line-break`, annotation/tracked-change exclusion and metadata keywords; EPUB metadata, spine/chapter body text, normalized manifest/container paths, script/style/head exclusion, `encryption.xml` reporting and bounded chapter paragraph/heading block extraction for mixed-document block mapping; XPS/OpenXPS OPC `[Content_Types].xml` and root relationship validation, FixedDocumentSequence→FixedDocument→FixedPage resolution (relationship and deterministic entry fallbacks), page dimensions, positioned `Glyphs` text runs, `Path` geometry, image references and hashed referenced font/image resources, with core metadata and XPS/OXPS variant detection; Visio VSDX/VSDM document metadata, style sheets, page order/names/IDs/sizes, per-page shapes with cells, Line/Char/Paragraph/Geometry sections and rows, decoded text (XML entities and UTF-16 parts), connectors/connects, `visio/media/*` hashes and bounded masters/theme summaries; RTF paragraphs/control words with `\uN`/`\ucN` fallbacks, surrogate recombination, ANSI codepage decoding, special characters, tables, `\binN` and ignored destinations; EML raw-byte MIME parsing with RFC 2047 encoded words, RFC 2231 parameters, quote-aware headers, line-based multipart boundaries, inline-vs-attachment classification and binary attachment hashes; Markdown block parsing (headings, paragraphs, code fences, lists, quotes, rules, pipe tables, front matter); subtitle cue timing/speaker/style/text comparison with SRT/WebVTT/ASS auto-detection |
| Legacy OLE / CFB | MSG / MSI / DOC / PPT | Shared bounded CFB/OLE2 reader validates versions 3/4, FAT/DIFAT/MiniFAT chains, directory trees, cycles, depth/entry/sector/stream caps and checked offsets; MSG extracts message metadata, UTF-16LE/UTF-8 bodies with previews and SHA-256 digests, recipient/attachment storages, filenames, methods and attachment hashes; MSI resolves `_StringPool`/`_StringData` codepages and 2/3-byte refs, decodes `_Columns`/`_Tables` schemas (including encoded stream names) and column-major string/integer/binary rows with row-cap truncation markers; Word 97-2003 parses FIB flags, table-stream selection, Clx piece tables with compressed/UTF-16LE pieces, bounded text and SummaryInformation metadata; PowerPoint 97-2003 traverses bounded record trees, extracts TextCharsAtom/TextBytesAtom text, slide persist metadata, Current User and SummaryInformation, reporting malformed tails/depth caps |
| Images / OCR | PNG / JPEG / GIF / WebP / BMP / TIFF / ICO / CUR / AVIF / HEIC / HEIF, PSD / PSB, ORA, EXR | Pixel difference ratio, alpha-aware compositing over white, 16-bit channel precision, YIQ perceptual tolerance (`--image-threshold`, non-finite-safe), max channel delta, bounding box, deterministic 4-connected changed components (truncation-capped), container/animation metadata comparison (format, frame count, loop count, bit depth, APNG/GIF/WebP animation timing digest), bounded frame-level animation comparison for GIF/APNG/WebP (frame count, duration/disposal/blend/rect metadata, decoded pixel deltas and per-frame payload digests with frame/pixel caps and truncation marker), AVIF/HEIC/HEIF ISOBMFF metadata-only diff (ftyp brands, bounded box tree, ispe dimensions, pixel format/depth, items/tracks, alpha/auxiliary items, IPMA/irot/imir transforms, payload digest), PSD/PSB header/resources/layers/pixel-data digests, ORA stack.xml layer tree with referenced image presence/hashes, EXR header attributes/channels/flags/offset-table summary, consistent heatmap/overlay rendering, deterministic side-by-side export, Tesseract OCR and scanned-PDF OCR with option/tessdata validation, deadlock-free process piping, unique temporary directories and normalized deterministic text output |
| 3D assets | glTF Binary 2.0 (`.glb`) | Bounded GLB v2 container/chunk validation (JSON first, optional BIN second, 4-byte alignment and JSON/BIN padding; unknown chunks ignored for glTF parsing and recorded with bounded digests), full glTF JSON document preserved under `document`, derived scene/node hierarchy/transforms/cycles, mesh primitives/attributes/materials, accessor/bufferView/buffer validation, animation/skin/texture/image/sampler/camera summaries, BIN/bufferView/embedded data-URI SHA-256 digests with per-resource/total truncation markers; `.gltf` JSON text remains JSON structured comparison |
| Audio | MP3 / FLAC / OGG / M4A / WAV / AAC / OPUS / WMA | Duration, bitrate, sample rate, channels and tag metadata (lofty); RMS waveform windows with corrected low/non-integer sample-rate rounding, finite-sample sanitization, full 100 ms resolution up to the 1024-window cap, decode/EOF truncation marking, and trailing-window coverage for duration changes |
| MIDI | `.mid` / `.midi` | Standard MIDI File formats 0/1/2, ticks-per-quarter and SMPTE divisions, running status, tracks, notes, channels, programs, tempo/time/key/SMPTE metadata, text events, sysex/controller counts and canonical per-track event digests |
| Video / waveform | MP4 / M4V / MKV / WebM / MOV / AVI / WMV / FLV | Container tracks, codecs, dimensions, frame counts, packet counts/bytes, length-prefixed per-track packet digests, min/max presentation timestamps, default audio-track selection and audio-track RMS waveform; full mode shows more track/packet and waveform detail; zero-packet containers fall back to binary |
| Disk images / packages | SquashFS / Snap / AppImage / Flatpak / DMG / MSIX / AAB / ext4 / WIM / ESD / VHD / VHDX / VMDK / QCOW2 / Android sparse / Android LP (`super.img`) / EROFS / FAT12 / FAT16 / FAT32 / NTFS / HFS / HFS+ / HFSX / UDF / exFAT | SquashFS/Snap/AppImage entry trees, modes and contents; ext4 bounded iterative traversal with cycle/repeat detection, all extended attributes and bounded reads; FAT bounded boot/BPB + FAT summary + VFAT LFN root entries plus recursive directory traversal and bounded file payload SHA-256; NTFS bounded boot/BPB + first $MFT records with fixup validation, $STANDARD_INFORMATION/$FILE_NAME/$DATA metadata, signed non-resident $DATA runlists, $ATTRIBUTE_LIST merging, $INDEX_ROOT/$INDEX_ALLOCATION traversal and bounded payload hashes; HFS+/HFSX volume header, forks, journal info, catalog B-tree leaf traversal, extents-overflow resolution, decmpfs metadata and bounded data/resource fork payload hashes; HFS classic MDB/extents; remaining metadata-only parsers include image SHA-256 and binary fallback; DMG Koly/plist/mish block-map validation with bounded plist/block counts and richer metadata; MSIX manifest/block map; AAB protobuf bundle/manifests; Flatpak canonical refs/commits, `metadata_fields` INI parsing, BOM handling, bounded full-payload scans and payload hash; WIM/ESD header, resource-table entries (offsets/flags/SHA-1/reference counts) and UTF-16 XML image metadata; VHD fixed/dynamic footer, checksum, dynamic header, parent locators and bounded BAT summary; VHDX headers, CRC-32C, region table, metadata table (block/virtual/sector sizes, parent locator) and bounded BAT state summary; VMDK sparse/COWD/descriptor metadata, extents and bounded grain/GT allocation summary; QCOW2 v2/v3 header, backing file, L1/refcount tables, features and snapshots; Android sparse RAW/FILL/DONT_CARE/CRC32 chunk table, fill histogram and bounded expanded digest; EROFS superblock, feature flags, root inode and bounded root directory entries/names; UDF/ECMA-167 Volume Recognition Sequence + Anchor Volume Descriptor Pointer with Primary/Partition/Logical Volume/Implementation Use/Unallocated/Terminating descriptors (tag identifier/checksum/location validation, identifiers, block size, partition starts/lengths, domain/implementation IDs, timestamps) and bounded recursive FSD/File Entry/FID directory traversal with file payload SHA-256, caps and extent-cycle detection; exFAT boot/BPB validation, bounded active-FAT summary (free/used/EOF/bad/reserved, invalid links, cycles), root directory entry sets and recursive directory traversal via FAT chains/NoFatChain contiguous runs with bounded file payload SHA-256; Android LP (liblp) geometry at 4096/8192 with SHA-256 checksums, primary/backup metadata slots, v1.0/v1.2 headers, partition/extent/group/block-device tables with checked ranges and extent byte-range/overflow summaries |
| Hash-only comparison | Any files / directories | Independent `--sha256` and `--sha128` modes compare only SHA digest values and skip semantic/byte diffing. Files are streamed; directories use a deterministic sorted tree hash over relative file paths plus per-file SHA-256 digests (`--exclude` applies, symlinks are not followed). `--sha128` is SHA-256 truncated to the first 128 bits (32 lowercase hex chars); `--sha256` is the full 64-character digest. Reports include algorithm, bits, left/right digests and equality in ANSI, JSON (`body.type: "hash"`), Markdown, HTML and unified formats. Flags are mutually exclusive and reject incompatible patch/sync/merge/external/image/OCR/Git-history/benchmark/filter modes. |
| Binary / patches | Any binary / directory | Hex line diff, exact differing byte count, first difference offset, single-file bsdiff with bounded control parsing, directory ZIP patch, pure-Rust HDIFF13 encode/apply (checked varints/section bounds, trailing-data rejection, none/zstd/zlib/bzip2/lzma2), pure-Rust HDIFF19 directory patch encode/apply (fadler64 checksum verification, strict path traversal/reserved-name checks, reference/pair/range validation, atomic staged output, expanded-byte accounting, same-file dedup, optional compression, hpatchz-compatible) |
| Android | `.apk`, binary `AndroidManifest.xml`, `resources.arsc` | Recursive ZIP plus bounded binary XML string-pool/chunk/attribute-table parsing, resource-map name fallback, scoped namespace resolution/Clark keys, signed integers/dimensions/fractions/dynamic references and end-tag validation; semantic element/namespace/attribute/typed-value diff; DEX method-level opcode semantics with normalized registers/branches/pool refs and payload ordinals, try/catch boundary/content normalization, deterministic annotation summaries (classes/fields/methods/params), call-site/method-handle coverage, stable invokedynamic/lambda keys, annotation-derived anonymous-class keys and one-to-one structural class-rename matching; `resources.arsc` compared by package/type/config/resource ID with UTF-8/UTF-16 string pools, compact entries, `typeIdOffset`, packed locale/config qualifiers and strict bounds checks; native function boundaries, symbols, call graph and basic-block hashes; `--mapping mapping.txt` restores ProGuard/R8 names (inline-frame grouping, BOM/CRLF/comments, descriptor/array normalization, duplicate merge/dedup, unambiguous fallback) and unmapped names are marked `[obfuscated]`; `--detail full` decompiles shared `classes.dex` classes to Java with the embedded decompiler (reused per-DEX context/census, changed-class cap, first-wins duplicate handling and per-class panic isolation; interactive approval prompt, headless APK auto-authorizes), summarizes large one-sided class sets by descriptor, and disassembles embedded `.so` files; damaged inputs fall back to binary |
| Executables | ELF / PE / Mach-O / COFF | Architecture/entry (including ELF RISC-V 243, PowerPC 20 and PowerPC64 21, big/little endian), sections with alignment/flags, ELF `PT_LOAD`/program headers, interpreter, OS ABI/flags, build-id/debuglink, dynamic soname/rpath/runpath/flags and symbol versions; symbols carry their architecture; PE header/data directories, CodeView PDB info, imports/exports with weak/delay/ordinal/version semantics, recursive resource trees, certificate digest and bounded `VS_VERSIONINFO`; Mach-O segments/load commands (build version/platform/SDK/tools, dylib versions/kinds, rpaths, dylinker, `LC_MAIN` stack, source version, target triple, code-signature digest), fat-slice metadata and 64-bit/byte-swapped headers; COFF header metadata; deterministic ordering and binary fallback; `--detail full` adds normalized disassembly for ELF/PE/Mach-O/fat slices and `.so` (y/n prompt, `-y` accepts) using embedded yaxpeax and in-tree pure-Rust decoders for x86/x64, ARM/AArch64 (including big-endian word reads and ARM/Thumb `$a`/`$t`/`$d` mapping-symbol mode inference), RISC-V (RV32I/RV64I, M/A, common RVC, rotations and added FP/vector subsets) and PowerPC/PowerPC64 (big/little endian, 64-bit rotates and added FP forms), with decode-error `.byte/.hword/.word` recovery, section instruction caps, section-scoped symbols, objdump raw-byte/tab/comment/offset-label parsing, ARM condition-code and RISC-V/PowerPC branch/call classification, PC-relative/indirect call normalization and complete trailing basic-block counts |
| Program databases | Microsoft PDB (`.pdb`, MSF 7.00 / 2.00) | Bounded MSF 7.00 superblock, free page map, stacked block map pages, stream directory and checked block reads with per-stream SHA-256 digests; PDB info stream (implementation version, signature timestamp, age, GUID, named stream map with validated hash table, feature signatures); DBI header, substream sizes, optional debug header, bounded module/object names, file-info source list and section contribution summary; TPI/IPI headers, type index ranges, record counts/kind histograms and record-byte digests, plus bounded CodeView type record decoding (modifier/pointer/procedure/class/struct/interface/union/enum/array/bitfield/arglist/fieldlist/methodlist and ID records with per-record digests); `/names` string table and `/LinkInfo` presence; MSF 2.00 container/stream summaries with bounded payload summaries; malformed or truncated containers fall back to binary diff |
| Bytecode / CLI metadata | Python `.pyc` (2.7–3.14), Lua bytecode (`\x1bLua`, 5.1–5.4 `.luac`), .NET PE/CLI metadata (`.dll` / `.exe`) | Bounded `marshal` decoder (reference/flag handling, constants digest, code metadata, nested code objects, timestamp/PEP 552 headers); Lua header endianness/int/float/size validation with bounded prototypes, decoded instruction summaries, constants/upvalues/nested prototypes and capped debug info; PE/COFF CLI header + `BSJB` metadata root/streams + `#~`/`#-` table layout with heap string/blob/GUID resolution, Module, TypeRef/TypeDef, Field, MethodDef, Param, MemberRef, Assembly/AssemblyRef identities (including public key tokens), decoded signatures, signature-name resolution, custom-attribute summaries and per-table digests; malformed inputs fall back to binary comparison; native PEs without a CLI header stay generic executables |
| Other formats | Java class / JAR, WebAssembly, TTF / OTF / TTC / WOFF / WOFF2, Git index, OpenSSH public keys/certificates, X.509 certificates, ICO / CUR, IPK | Java class full constant-pool/cross-reference validation, strict modified UTF-8, bytecode instruction/branch/switch/exception-table checks, Code metadata/exception table, Signature/InnerClasses/EnclosingMethod/Nest/PermittedSubclasses/Record/BootstrapMethods, runtime visible/invisible class/field/method/parameter/type annotations with annotation defaults, Module/ModulePackages/ModuleMainClass and MethodParameters attributes, and constant-pool-layout-independent digests; Git index DIRC v2/v3/v4 prefix paths, SHA-1/SHA-256 autodetection, checksum/extension/framing validation, decoded flags and deterministic sorting; Wasm strict section/LEB/UTF-8/index validation, globals with initializer digests, tags, data/element segment metadata, table/memory flags and deterministic ordering; fonts include extended name/OS/2 metrics, variable axes, GSUB/GPOS tags, full Unicode coverage/advances, TTC face arrays and bounded WOFF/WOFF2 container validation (unpacked to SFNT); ICO/CUR header/entry/reserved/overlap validation, ICO planes/bit-count vs CUR hotspot semantics, PNG IHDR/CRC and BMP CORE/INFO validation with dimensions, canonical entry ordering; OpenSSH key options-prefix/quoted-option parsing, canonical base64 and wire-blob bounds, strict mpint normalization/bit length, Ed25519/ECDSA/sk-* validation, SHA-256 fingerprints and OpenSSH certificate fields; X.509 PEM/DER certificate parsing with serial, algorithms, canonical issuer/subject DN, validity, public key bits, extension digests and full certificate SHA-256; Windows Registry hives (REGF base-block checksum/sequence/timestamp, validated `hbin`/cell bounds, iterative key traversal with cycle detection and full paths, NK/VK/SK records, typed string/multi-sz/dword/qword/binary SHA-256 values, `db` big-data cell reassembly, transaction-log/backup metadata roles), Shell Link `.lnk` files (header flags/attributes/FILETIME/hotkey, bounded LinkTargetIDList item bodies, LinkInfo volume/network/UNC paths, Unicode/ANSI StringData, known/unknown ExtraData blocks, bounded typed PropertyStore storage/value/vector/array decoding), and EVTX event logs (file/chunk/record bounds, CRC-32 checks, bounded BinXML template/substitution extraction of provider/event fields, recursive nested BinXML substitutions, XML namespace mappings, structured array values and per-event digests); damaged inputs fall back to binary |
| Archives / images / packages | ZIP (bzip2/LZMA/zstd), 7Z, RAR4/RAR5, TAR, TAR.GZ/BZ2/XZ/ZST/LZ4, CPIO, CAB, XAR, AR, IPK, GZ, ZST, BZ2, XZ, LZ4, LZMA-Alone, Snappy framed, DEB, RPM, ISO | Recursive unpacking and per-entry dispatch; RAR4/RAR5 bounded pure-Rust header metadata parsing (main/file/service headers, names, sizes, CRC32, timestamps, flags, RAR5 extra records/BLAKE2sp hashes, packed/archive SHA-256) plus stored-method entry content SHA-256/preview and explicit status markers for encrypted/split/unsupported compression, with no external tool or decompression; DEB (ar) and RPM (header + payload); ISO9660 trees; CAB (MSZIP/LZX), XAR, AR and TAR links; multi-member GZ/BZ2/XZ decoding, compressed-TAR trailer/integrity checking and bounded GNU sparse expansion; CPIO symlinks and newc hardlink payload sharing; unified archive member path normalization; ZIP collision-free synthetic comment entries and LZMA entry CRC-32/length validation; AR `/SYM64/` skip; XAR nested metadata context isolation plus header/TOC/payload bounds validation, standard TOC checksums (SHA-1/MD5/SHA-256/SHA-512), per-entry archived/extracted checksums, trailing-data rejection and duplicate-path warnings; saturating/checked limit arithmetic; single-file compressed inputs are decompressed and compared |
| Notebooks | `.ipynb` | Cell-level diff including metadata, tags/execution metadata, attachments, output metadata and unknown fields; global cell-id/duplicate-ID fallback alignment, moved-cell detection, output/execution-count changes; three-way merge with recursive cell/root metadata merging, anchored insertion order and delete-vs-edit conflicts |
| Merge | Text / notebooks / directories / sync | Three-way merge with whole-line conflict markers and CRLF preservation, clean/conflict exit codes, file/directory type-conflict fixes and non-mutating output containment; directory sync with overlap/traversal/symlink/backup-directory preflight and action-level validation before mutation |
| Reports | — | ANSI, interactive TUI, JSON, Markdown, self-contained HTML, unified diff |
| Workflow | — | Exit codes, `--name-only`, `--quiet`, `--summary-only`, format/capability discovery with `--support`, streaming fallback for large files, lazy minimal-memory mode (`--lazy`/`-lazy`), directory sync, session save/load, external comparator delegation, parallel directory/archive comparison (`--jobs`), terminal progress, packed-application legal prompt, completely-different (>99%) verdict, optional Kaspersky security scan |
| Linked input | HTTP(S) files, Git repository URLs | Download with embedded aria2 (100 MiB confirmation guard, `-y`), compare locally; `--git-history` compares refs, HEAD and commit metadata (up to 2,000 commits); Kaspersky scan runs by default for linked inputs |
| Remote input | WebDAV / HTTP(S) / SFTP / SMB | Download files or recursive directories, then compare locally; URL credentials or `--remote-user` / `--remote-password` |

## Build Variants

The 2.0 tree splits heavy optional subsystems behind Cargo features. GitHub releases publish three feature combinations for each platform:

| Variant | Cargo features | Included | Local Windows x86_64 binary |
|---|---|---|---:|
| `minimal` | `--no-default-features` | Local comparisons and all non-optional formats; no Tree-sitter grammars, no HTTP(S)/remote inputs, no PDF fallback or PDF report export | 35.1 MiB |
| `standard` (default) | `syntax-core` | `minimal` plus Tree-sitter token/tree/graph modes for Rust, Python, JavaScript, C, Go, Java and Lua | 35.5 MiB |
| `full` | `--all-features` (`full`) | `standard` plus Tree-sitter for Bash, C++, C#, Ruby, Swift, TypeScript/TSX, Kotlin, PHP, SQL, PowerShell, Scala, Dart, Elixir, Haskell and Zig; HTTP(S) linked inputs with embedded Windows aria2; WebDAV/SFTP/SMB remote inputs; `pdf-extract` fallback; `report.pdf`/`report-overlay.pdf` export | 48.8 MiB |

Tree-sitter grammar tables are not linked as raw static arrays: the bundled lexer/scanner code is linked normally, while parser tables are stored as XZ/LZMA2-compressed feature-gated blobs and lazily decompressed into memory the first time a language is used. This reduces the full Windows x86_64 binary from 96.6 MiB to 48.8 MiB (the embedded grammar data shrank from 3.85 MiB to 2.12 MiB); only enabled language features contribute compressed blobs to the binary. The embedded aria2 helper is likewise stored as an XZ/LZMA2+x86-BCJ asset.

Feature names:

```text
default = ["syntax-core"]
syntax-core = ["lang-rust", "lang-python", "lang-javascript", "lang-c",
               "lang-go", "lang-java", "lang-lua"]
syntax-full = ["syntax-core", "lang-bash", "lang-cpp", "lang-c-sharp",
               "lang-ruby", "lang-swift", "lang-typescript", "lang-kotlin",
               "lang-php", "lang-sql", "lang-powershell", "lang-scala",
               "lang-dart", "lang-elixir", "lang-haskell", "lang-zig"]
pdf-report   = printpdf PDF report/overlay export
pdf-fallback = pdf-extract text fallback
linked-input = HTTP(S) file links and embedded aria2
remote       = linked-input + WebDAV/SFTP/SMB support
full         = ["syntax-full", "pdf-report", "pdf-fallback", "remote"]
```

Build locally with `cargo build --release -p diff-cli` (standard), add `--no-default-features` for `minimal`, or `--all-features` / `--features full` for `full`. Disabled syntax languages fall back to text diff with a warning. `minimal`/`standard` reject HTTP(S) and remote URL inputs with a message pointing to the full build; they still produce HTML, JSON, PNG and `report-vector.pdf` from `--pdf-visual`, but skip `report.pdf`/`report-overlay.pdf` without `pdf-report`. Single languages can be enabled explicitly with `--no-default-features --features lang-<name>`.

## Usage Examples

```powershell
.\target\release\diff-everything.exe old new
```

```powershell
# Version, codename and build metadata (-V prints the short version only)
.\target\release\diff-everything.exe --version

# List supported formats, or inspect one format's diff capabilities
.\target\release\diff-everything.exe --support
.\target\release\diff-everything.exe --support parquet

# Text
.\target\release\diff-everything.exe fixtures\text\old.txt fixtures\text\new.txt

# Structured data and cross-format comparison
.\target\release\diff-everything.exe fixtures\structured\old.yaml fixtures\structured\new.yaml
.\target\release\diff-everything.exe fixtures\structured\cross.yaml fixtures\structured\cross.json
.\target\release\diff-everything.exe fixtures\plist\old.plist fixtures\plist\old-binary.plist

# Structured documents, slides and spreadsheets
.\target\release\diff-everything.exe fixtures\docs\old.docx fixtures\docs\new.docx
.\target\release\diff-everything.exe fixtures\docs\old.pptx fixtures\docs\new.pptx
.\target\release\diff-everything.exe fixtures\workbook\old.xlsx fixtures\workbook\new.xlsx --compare-formulas

# CSV row alignment, ignored columns and numeric tolerance
.\target\release\diff-everything.exe fixtures\table\old.csv fixtures\table\new.csv --key id
.\target\release\diff-everything.exe old.csv new.csv --ignore-columns notes --numeric-tolerance 0.01

# Syntax token / full syntax tree
.\target\release\diff-everything.exe fixtures\code\old.rs fixtures\code\new.rs --mode token --ignore-comments
.\target\release\diff-everything.exe fixtures\code\old.rs fixtures\code\new.rs --mode tree --ignore-comments

# Images and OCR
.\target\release\diff-everything.exe fixtures\images\old.png fixtures\images\new.png --image-heatmap heatmap.png --image-side-by-side side-by-side.png
.\target\release\diff-everything.exe fixtures\ocr\old.png fixtures\ocr\new.png --ocr

# PDF visual diff and scanned-PDF OCR
.\target\release\diff-everything.exe fixtures\pdf\old.pdf fixtures\pdf\new.pdf --pdf-visual --pdf-output-dir pdf-report
.\target\release\diff-everything.exe fixtures\pdf\old.pdf fixtures\pdf\new.pdf --ocr --pdf-max-pages 5

# Archives and packages
.\target\release\diff-everything.exe fixtures\zip\old.zip fixtures\zip\new.zip
.\target\release\diff-everything.exe fixtures\deb\old.deb fixtures\deb\new.deb
.\target\release\diff-everything.exe fixtures\iso\old.iso fixtures\iso\new.iso

# APK: full mode unpacks the ZIP, decompiles classes.dex and disassembles embedded .so files
.\target\release\diff-everything.exe old.apk new.apk --detail full -y

# APK with ProGuard/R8 mapping: restore original class/method/field names
.\target\release\diff-everything.exe old.apk new.apk --mapping mapping.txt --detail full -y

# Executable code comparison (prompts unless -y is passed)
.\target\release\diff-everything.exe a.so b.so --detail full
.\target\release\diff-everything.exe a.exe b.exe --detail full -y

# Concise (default) and full reports
.\target\release\diff-everything.exe old.txt new.txt --detail concise
.\target\release\diff-everything.exe old.txt new.txt --detail full

# Unambiguous long options can be abbreviated; detail accepts c/f aliases
.\target\release\diff-everything.exe old.apk new.apk --d f -y
.\target\release\diff-everything.exe old.txt new.txt --sum

# Show the verdict and measured difference ratio in concise mode
.\target\release\diff-everything.exe old.txt new.txt --verd
.\target\release\diff-everything.exe old.zip new.zip --verd

# Rich terminal layout (auto on a TTY; force it for captures/logs)
.\target\release\diff-everything.exe old.txt new.txt --style rich
.\target\release\diff-everything.exe old.txt new.txt --style plain

# Override or remove the per-file detailed-diff limit (default 64 MiB)
.\target\release\diff-everything.exe old.iso new.iso --max-file-bytes 536870912
.\target\release\diff-everything.exe old.iso new.iso --no-file-size-limit

# Remove entry limits, or every analysis limit at once
.\target\release\diff-everything.exe old.zip new.zip --no-entry-limit
.\target\release\diff-everything.exe old.iso new.iso --no-limits

# Head / tail / filter
.\target\release\diff-everything.exe old.txt new.txt --head 20
.\target\release\diff-everything.exe old.txt new.txt --last 20
.\target\release\diff-everything.exe left\ right\ --filter "*.json"
.\target\release\diff-everything.exe old.txt new.txt --filter "needle" --context 2

# Three-way merge
.\target\release\diff-everything.exe left.txt right.txt --base base.txt --merge-output merged.txt
.\target\release\diff-everything.exe ours.ipynb theirs.ipynb --base base.ipynb --merge-output merged.ipynb
.\target\release\diff-everything.exe ours-folder theirs-folder --base base-folder --merge-output merged-folder

# Directory sync (plan only unless --sync-apply is used)
.\target\release\diff-everything.exe left-folder right-folder --sync mirror-left-to-right
.\target\release\diff-everything.exe left-folder right-folder --sync mirror-left-to-right --sync-apply --backup-dir backup

# Sessions and reports
.\target\release\diff-everything.exe a.json b.json --save-session session.json
.\target\release\diff-everything.exe --load-session session.json
.\target\release\diff-everything.exe fixtures\dir\left fixtures\dir\right --format html --output report.html

# Patches
.\target\release\diff-everything.exe old.bin new.bin --patch-output change.patch
.\target\release\diff-everything.exe old-folder new-folder --patch-output folder.patch
.\target\release\diff-everything.exe old-folder --apply-patch folder.patch --merge-output patched-folder

# Serialized data
.\target\release\diff-everything.exe old.parquet new.parquet --detail full
.\target\release\diff-everything.exe old.avro new.avro
.\target\release\diff-everything.exe old.orc new.orc
.\target\release\diff-everything.exe old.arrow new.arrow
.\target\release\diff-everything.exe old.h5 new.h5
.\target\release\diff-everything.exe old.duckdb new.duckdb
.\target\release\diff-everything.exe old.rdb new.rdb
.\target\release\diff-everything.exe old-data.mdb new-data.mdb
.\target\release\diff-everything.exe old-bdb.db new-bdb.db
.\target\release\diff-everything.exe old.sst new.ldb
.\target\release\diff-everything.exe old.cbor new.cbor
.\target\release\diff-everything.exe old.msgpack new.msgpack
.\target\release\diff-everything.exe old.pb new.pb

# Open documents and mail
.\target\release\diff-everything.exe old.odt new.odt
.\target\release\diff-everything.exe old.odp new.odp
.\target\release\diff-everything.exe old.epub new.epub
.\target\release\diff-everything.exe old.rtf new.rtf
.\target\release\diff-everything.exe old.eml new.eml

# Disk images and packages
.\target\release\diff-everything.exe old.squashfs new.squashfs
.\target\release\diff-everything.exe old.snap new.snap
.\target\release\diff-everything.exe old.appimage new.appimage
.\target\release\diff-everything.exe old.flatpak new.flatpak
.\target\release\diff-everything.exe old.dmg new.dmg
.\target\release\diff-everything.exe old.msix new.msix
.\target\release\diff-everything.exe old.aab new.aab
.\target\release\diff-everything.exe old.ext4 new.ext4
.\target\release\diff-everything.exe old.fat new.fat
.\target\release\diff-everything.exe old.exfat new.exfat
.\target\release\diff-everything.exe old.ntfs new.ntfs
.\target\release\diff-everything.exe old.hfs new.hfs
.\target\release\diff-everything.exe old.udf new.udf
.\target\release\diff-everything.exe old.super.img new.super.img
.\target\release\diff-everything.exe old.rar new.rar
.\target\release\diff-everything.exe old.wim new.wim
.\target\release\diff-everything.exe old.vhd new.vhd
.\target\release\diff-everything.exe old.vhdx new.vhdx
.\target\release\diff-everything.exe old.vmdk new.vmdk
.\target\release\diff-everything.exe old.qcow2 new.qcow2
.\target\release\diff-everything.exe old.simg new.simg
.\target\release\diff-everything.exe old.erofs new.erofs

# Video and audio waveform
.\target\release\diff-everything.exe old.mp4 new.mp4 --detail full
.\target\release\diff-everything.exe old.wav new.wav --detail full

# Parallel comparison with forced progress
.\target\release\diff-everything.exe left\ right\ --jobs 8 --progress

# Lazy minimal-memory mode (sequential by default; add --jobs N for parallel containers)
.\target\release\diff-everything.exe big-old.bin big-new.bin --lazy
.\target\release\diff-everything.exe old.zip new.zip -lazy

# Lazy mode keeps semantic parsers (for example JSON)
.\target\release\diff-everything.exe big-old.json big-new.json --lazy --quiet

# Kaspersky security scan (auto-detect; /i0 report-only, no disinfection)
.\target\release\diff-everything.exe old new --security-scan
.\target\release\diff-everything.exe old new --security-scan --kaspersky "C:\Program Files (x86)\Kaspersky Lab\Kaspersky 21.27\avp.com"

# Linked files: aria2-backed download, automatic Kaspersky scan, 100 MiB guard
.\target\release\diff-everything.exe https://host/old.zip https://host/new.zip
.\target\release\diff-everything.exe https://host/large-old.bin https://host/large-new.bin -y
.\target\release\diff-everything.exe https://host/old.bin https://host/new.bin --no-security-scan --aria2 C:\tools\aria2c.exe

# Git repository histories (two .git URLs enable this automatically)
.\target\release\diff-everything.exe https://host/owner/old.git https://host/owner/new.git
.\target\release\diff-everything.exe ..\repo old\repo --git-history --detail full

# Remote input
.\target\release\diff-everything.exe webdav://user:pass@host/old.txt https://host/new.txt
.\target\release\diff-everything.exe sftp://user:pass@host:22/old.txt sftp://user:pass@host:22/new.txt
.\target\release\diff-everything.exe smb://user:pass@host:445/share/old.txt smb://host/share/new.txt --remote-user user --remote-password pass
```

`--version` prints a bordered, aligned metadata card (plain text when piped or with `--no-color`/`NO_COLOR`, cyan accents on a terminal); `-V` prints the short version including the compile time:

```text
diff-everything 2.0.2 (Cyprus) built 2026-12-19 02:16:09 UTC

+=============================================================+
| DiffEverything 2.0.2 (Cyprus)                               |
| ----------------------------------------------------------- |
|   Commit:     <git-commit>                                  |
|   Build:      release / <target-triple>                     |
|   Built:      <build-time>                                  |
|   Rust:       <rustc-version>                               |
|   License:    MIT                                           |
|   Repository: https://github.com/ChidcGithub/DiffEverything |
+=============================================================+
```

## Structured Documents, Slides and Spreadsheets

- DOCX is compared by block, not as one flattened text blob: paragraphs, headings, lists, tables, headers/footers, footnotes/endnotes, comments and embedded media each have a stable path such as `body/p[12]` or `body/tbl[1]`. Exact text that moves is reported as `moved`; run formatting and precise paragraph metrics (font family, point size, bold/italic/underline, color, alignment, line spacing, indents) are compared at block level.
- PPTX follows `ppt/presentation.xml` and its relationships, not `slideN.xml` file names. Slides added, removed, reordered or hidden are reported at slide level; text, tables, pictures, notes, shape geometry, layout references and run font metrics (point size, family, bold/italic/underline, color, baseline) are compared inside each slide.
- ODT/ODP use the same block model: paragraphs, headings, tables and slide pages have stable `body/...` or `slide[n]/...` paths, with metadata and embedded media hashes.
- PDF and OFD are page-aligned: `page[n]` blocks prevent an inserted page from making every later page look changed. PDF page geometry metadata (size/crop-box/rotation) is paired by the same content alignment so an inserted page does not shift later pages' metadata; unpaired added/removed pages report their own geometry. PDF metadata, page sizes and positioned text blocks are reported. `--pdf-visual` now attaches its rendered-artifact summary to the same `DocumentDiff`/`DiffReport` (ANSI/JSON/HTML) while still writing HTML/PNG/PDF/`report.json` files.
- XLSX/XLS/ODS compare sheet order, renames, hidden sheets/rows/columns, merged ranges, defined names, drawing/chart references, conditional-formatting rules and cached cell values. `--compare-formulas` adds formula text; row insertion/deletion is aligned so later rows do not become thousands of shifted cell changes.
- CSV/TSV uses keyed alignment when `--key` is present and LCS row alignment otherwise. Duplicate keys are reported as `key#2` instead of being overwritten; encoding/BOM detection, `--ignore-columns` and `--numeric-tolerance` are supported.
- HTML reports include side-by-side tables for changed document blocks, slide titles/notes and workbook cells, in addition to the compact change list.
- Any parser failure falls back to the previous text or binary comparison and emits a warning. Limits that skip input (document blocks, slides, archive entries, directory scans, depth, budget) mark `TRUNCATED` and exit code `3` when the comparison is equal but incomplete. Caps that only omit rendered report detail (changed table rows, workbook cells, structured changes, DEX class bodies, hunks) mark `DETAIL TRUNCATED`; the input was fully compared and exit codes are unchanged. Notices name the specific cause instead of a single generic label: input notices name categories such as `entry limit`, `depth limit`, `expanded-byte budget`, `row limit`, `page limit`, `size limit`, `duplicate archive entries` or `scan/read incomplete`, while detail notices and node headers name the capped unit and option (for example `table changed rows capped (--max-table-rows)`, `binary hex rows capped (--max-rows)`, `text hunks capped (hunk limit)`, `summary only (detail truncated by --max-file-bytes detailed-diff limit)` or `workbook changes/cells capped (--max-workbook-cells)`).
- To keep the CLI small, document and slide item limits share the existing `--max-entries` / `--no-entry-limit` / `--no-limits` controls instead of adding separate flags.

## CLI Options

| Option | Description |
|---|---|
| **General** | |
| `<LEFT>` `<RIGHT>` | Two files or directories; HTTP(S) file links, Git repository URLs, and WebDAV / SFTP / SMB URLs are also accepted |
| `-h, --help` / `-V, --version` | Grouped help / short version with compile time; `--version` shows an aligned metadata card with commit, build target/profile, compile time, Rust, license and repository |
| **Comparison** | |
| `--mode <text\|token\|tree\|graph>` | Diff mode: line text, tokens, syntax tree, or graph events |
| `--context <N>` | Lines of context around text changes (default 3) |
| `--ignore-comments` | Ignore comments; supported languages use token mode automatically |
| `--ignore-whitespace` / `--ignore-case` | Ignore whitespace-only / case-only changes |
| `--key <COLUMN>` | CSV/TSV row alignment column |
| `--ignore-columns <COLUMNS>` | CSV/TSV or spreadsheet columns to ignore (comma-separated, for example `B,D`) |
| `--numeric-tolerance <N>` | Numeric tolerance for CSV/TSV cells; default `0` (exact) |
| `--compare-formulas` | Compare spreadsheet formulas, not just cached values |
| `--exclude <GLOB>` | Exclude paths in directory comparisons; repeatable |
| `--mapping <FILE>` | ProGuard/R8 `mapping.txt` for APK/DEX names (restores names, marks unmapped obfuscated names `[obfuscated]`) |
| `--git-history` | Compare Git repository refs, HEAD and commit metadata (auto-enabled for two `.git` URLs) |
| **Output & filtering** | |
| `-f, --format <ansi\|tui\|json\|markdown\|html\|unified>` | Report format |
| `-o, --output <FILE>` | Write report to a file |
| `--detail <N\|concise\|full>` | Report detail: concise (default 10), full, or N changes. Concise removes equal context; full keeps the complete report and enables decompilation. Also accepts `c`/`f` and numeric limits; `--d` is an alias |
| `--verdict` / `--verd` | Show verdict and measured difference ratio; `--detail full` implies it. JSON exposes `verdict`, `difference_ratio` and `schema_version` (`"2.0"`, see [docs/REPORT-SCHEMA.md](docs/REPORT-SCHEMA.md)) |
| `--style <auto\|plain\|rich>` | ANSI/TUI layout; `auto` uses rich only on a terminal, `plain` keeps the compact piped layout, `rich` forces the decorated layout |
| `--summary-only` / `--name-only` / `--quiet` | Summary and changed paths / changed paths only / no output (exit code only) |
| `--no-color` | Disable ANSI colors |
| `--head <N>` / `--last <N>` | Keep only the first/last N detail units per file or entry |
| `--filter <PATTERN>` | Keep matching paths/labels or content; repeatable, glob supported; text keeps matching lines and `--context` context |
| **Limits** | |
| `--no-limits` | Remove all analysis limits: size, entries, rows, cells, depth and PDF pages |
| `--max-rows <N>` / `--max-table-rows <N>` / `--max-workbook-cells <N>` | Detail/hex rows, changed table rows and changed workbook cells |
| `--max-file-bytes <BYTES>` / `--no-file-size-limit` | Per-file detailed-diff size limit (default 64 MiB), or remove it; removing it may exhaust memory |
| `--max-entries <N>` / `--no-entry-limit` | Directory/archive/document/slide entry limit, or remove it entirely |
| `--max-depth <N>` | Maximum directory/archive recursion depth, default 32 (1..1024) |
| `--max-expanded-bytes <BYTES>` | Total unpacked-bytes budget per comparison (default 1 GiB) |
| `--max-inflight-bytes <BYTES>` | In-flight file bytes held by workers (default 256 MiB, `0` = unlimited) |
| **Performance & progress** | |
| `--lazy` / `-lazy` | Minimal-memory mode: invoke only the parser selected for each input kind, defer tree-sitter probing and ProGuard mappings until needed, skip eager worker pools (defaults to `--jobs 1` unless `--jobs` is explicit), stream equal files, binary diffs, large UTF-8 text windows and file-backed ZIP/TAR inputs. Reports and exit codes stay identical; container comparisons can use an explicit `--jobs N` |
| `--bench` | Run the official 13-case benchmark suite (uses `.private/bench/corpus` or `DIFF_EVERYTHING_BENCH_CORPUS` when present, otherwise generates the deterministic corpus in a temporary directory; best of 5 runs after a warmup) |
| `--jobs <N>` | Worker threads for directories/archives; default 4, `0` = all cores, `1` = sequential |
| `--progress` / `--no-progress` | Force/hide progress on stderr; auto when stderr is a terminal |
| **Media & OCR** | |
| `--image-heatmap <FILE>` / `--image-side-by-side <FILE>` | Write image diff heatmap / side-by-side image |
| `--image-threshold <0..1>` | Image tolerance (0..=1); higher ignores subtle changes, default 0 |
| `--pdf-visual` / `--pdftoppm <FILE>` / `--pdf-dpi <N>` / `--pdf-max-pages <N>` / `--pdf-output-dir <DIR>` | Rendered PDF visual diff (requires pdftoppm), with HTML/PNG/PDF artifacts |
| `--ocr` / `--tesseract <FILE>` / `--tessdata <DIR>` / `--ocr-language <LANG>` | Image/PDF OCR and tool configuration (requires tesseract) |
| **Merge, sync & patches** | |
| `--base <FILE\|DIR>` / `--merge-output <FILE\|DIR>` | Three-way merge base (a directory enables folder merge) and output destination |
| `--sync <MODE>` / `--sync-apply` / `--backup-dir <DIR>` | Folder sync plan / apply / backup overwritten or deleted files |
| `--patch-output <FILE>` | Write a patch from left to right (folder patch for directories) |
| `--patch-format <bsdiff\|hdiff\|hdiff-rust>` | Patch format; `hdiff` uses hdiffz/hpatchz, `hdiff-rust` uses the pure-Rust HDIFF13/HDIFF19 implementation |
| `--patch-compress <none\|zstd\|zlib\|lzma2\|bzip2>` | Compression for hdiff-rust patches |
| `--hdiffz <FILE>` / `--hpatchz <FILE>` | HDiffPatch tool paths (default: PATH) |
| `--apply-patch <FILE>` | Apply a patch to LEFT and write `--merge-output` |
| **Sessions, remote & downloads** | |
| `--save-session <FILE>` / `--load-session <FILE>` | Save / load comparison paths and options |
| `--remote-user` / `--remote-password` | WebDAV / SFTP / SMB credentials |
| `--sftp-known-hosts <FILE>` | OpenSSH known_hosts file for SFTP |
| `--aria2 <FILE>` | aria2c executable for linked files; Windows uses the embedded build, other platforms use PATH, then the built-in HTTP client |
| `--download-timeout <SECONDS>` | Download and Git clone timeout, default 600 |
| **Security** | |
| `--security-scan` / `--no-security-scan` | Force Kaspersky scanning / disable the automatic scan for linked inputs |
| `--kaspersky <FILE>` | Kaspersky `avp.com` path; auto-detected when omitted |
| `--scan-timeout <SECONDS>` | Kaspersky scan timeout, default 300 |
| **Decompilation & approvals** | |
| `-y, --yes` | Assume yes for prompts (decompilation, large downloads over 100 MiB, packed applications) |
| `--no-decompile` / `--no-dex-decompile` / `--no-native-disasm` | Skip all decompilation / skip DEX→Java / skip native disassembly |
| `--include-dex-generated` / `--ignore-dex-generated` | Show generated `R$*`/synthetic DEX classes in full / ignore them entirely |
| `--objdump <FILE>` | External objdump path (embedded pure-Rust decoders are default) |
| **External tools & help** | |
| `--external-tool <PROGRAM>` / `--external-arg <ARG>` | Delegate comparison to an external program; LEFT/RIGHT are appended; extra args repeatable |
| `--support [FORMAT\|categories\|category:<name>\|search:<term>\|all\|list]` | List every supported format grouped by category with counts and quick-use guidance; inspect one format or alias for summary, numbered capabilities, limits/notes, related options, example and related formats; browse categories or full-text search the catalog |

Filtering affects display only; it does not change comparison status, exit codes or summary counts. `--head` / `--last` mark truncated text output as `text lines capped by display selection` (other caps name their specific cause, for example a hunk limit, `--max-table-rows`, `--max-workbook-cells`, `--max-rows` or `--max-file-bytes`).

Exit codes: `0` same, `1` differences or merge conflicts, `2` runtime error, `3` indeterminate (nothing differed among the compared part, but a limit omitted part of the input, so equality is not proven). Detail-only report truncation (`DETAIL TRUNCATED`) does not change exit codes. ANSI, Markdown, HTML and unified reports place the input-truncation notice with named limit categories and the first limit warnings next to the summary, and detail-truncation notices list the specific capped units and affected paths.

## Architecture

```text
CLI
 │
 ▼
diff-core
 │
 ├─ detect       extension + magic bytes + text heuristics
 ├─ read         in-memory read / streaming checks for large files
 ├─ normalize    text / JSON tree / pixels / table / workbook / document text / bytes
 ├─ compare      format-specific algorithms
 ├─ model        DiffReport → DiffNode tree → DiffBody
 └─ render       ANSI / JSON / Markdown / HTML / unified
```

The core model is a `DiffNode` tree: directories and archives are containers; text, structured data, tables, workbooks, images and binaries are leaves. Renderers consume only the model. Module details and format-extension steps are in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## References

| Project | Borrowed idea | Implementation |
|---|---|---|
| [diffoscope](https://diffoscope.org) | Recursive unpacking, comparator/presenter layering, HTML/JSON reports | Recursive ZIP/TAR/CAB/XAR/AR, PDF/Office text, SQLite/ELF/font semantics, multi-format reports, resource limits |
| [Graphtage](https://github.com/trailofbits/graphtage) | Semantic JSON/YAML/TOML/INI/XML/CSV diff, cross-format comparison | Structured semantic diff, array similarity alignment, `YAML+JSON`, CSV table diff |
| [difftastic](https://github.com/Wilfred/difftastic) | tree-sitter parsing, comment ignoring, syntax-tree comparison | 22-language token diff and full syntax-tree diff (content signatures, Hungarian matching, order sliding, Myers fallback) |
| [Open Diff](https://github.com/kygo8/open-diff) | Text/table/image/hex/directory diff, merge, sync, sessions, HTML | Corresponding CLI features, bsdiff, heatmap/side-by-side, sync and sessions |
| [uni-diff](https://github.com/neardws/uni-diff) | PDF/DOCX/XLSX/PPTX, OCR, TUI, multiple outputs, block diff | Document formats, OCR, TUI, ANSI/JSON/Markdown/HTML, block hunks |
| [diff-pdf](https://github.com/vslavik/diff-pdf) | PDF visual comparison | Text layer, page count, poppler rendering, visual reports |
| [nbdime](https://github.com/jupyter/nbdime) | Notebook diff and merge | Cell-level diff, outputs/execution counts, three-way cell merge |
| [HDiffPatch](https://github.com/sisong/HDiffPatch) | Binary and directory diff/patch | bsdiff, directory ZIP patch, pure-Rust HDIFF13/HDIFF19 encode/apply, hdiffz/hpatchz integration |
| [gocompare](https://github.com/jhzhang09/gocompare) | Directory/table/image/merge/sync | Directory, table, image and three-way merge/sync; WebDAV/SFTP/SMB input added |

Twenty reference repositories were reviewed in total. Licenses and detailed mapping are in [docs/REFERENCES.md](docs/REFERENCES.md); per-feature evidence is in [docs/FEATURE-MATRIX.md](docs/FEATURE-MATRIX.md).

## Testing

```powershell
# Workspace unit, integration and CLI tests
cargo test --workspace

# Strict lint
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings

# Optimized shipping binary (also what `cargo test --release` builds against)
cargo build --release -p diff-cli
```

The release was also validated with 189 end-to-end smoke tests and real external fixtures. Maintainer fixture, smoke-test and release scripts are kept local and are not part of the public repository.

Coverage includes every leaf format and key path/cell/line assertions, invalid-input fallbacks, UTF-16 and large-file paths, archive limits, CLI exit codes and report validity, image reports, three-way merges, bsdiff and HDIFF13/HDIFF19 patches, syntax-tree diff, sync/session flows, notebook merges, remote and linked inputs, Git-history comparison, OCR/PDF visual reports, OpenAPI breaking changes, external comparators, and real downloaded PDF/Office/archive fixtures. Full results are in [docs/VERIFICATION.md](docs/VERIFICATION.md).

## Terminal UI, Parallelism, Progress and Security

- ANSI reports use a decorated layout automatically when stdout is a terminal: a labeled banner, aligned inputs, a colored status badge, summary/elapsed fields, section rules, styled markers and line-number gutters. `--style rich` forces it for redirected output; `--style plain` keeps the compact layout for scripts and logs. `--no-color` removes colors but keeps the rich layout.
- CLI help is grouped into 10 task-oriented sections (`Comparison`, `Output & filtering`, `Limits`, `Performance & progress`, `Media & OCR`, `Merge, sync & patches`, `Sessions, remote & downloads`, `Security`, `Decompilation & approvals`, `External tools & help`), wraps to the terminal width, and ends with an option-group overview, common examples and exit codes.
- Runtime errors use a structured layout: missing inputs show the left/right path and a spelling hint; other failures list a concise cause chain with targeted hints. Colors follow `--no-color` and `NO_COLOR`.
- Directory and archive entries are compared in parallel with rayon. `--jobs` defaults to `4`, `--jobs 0` uses all cores, `--jobs 1` is sequential, and larger values cap workers. Results are collected in path order, so reports remain deterministic. `--lazy` (or `-lazy`) defaults to one worker unless `--jobs` is given: it avoids creating a worker pool for single-file runs, resolves only the format parser selected for each input, skips tree-sitter grammar probing for plain line diffs, defers ProGuard mapping loading until a DEX/APK entry actually needs it and bounds packer-sampling reads. Equal inputs, binary diffs, large UTF-8 text pairs and top-level ZIP/TAR archives use streaming paths so both complete files are not materialized; a 48 MiB binary pair drops from about 104 MB to about 8 MB peak working set. Output reports and exit codes are identical to the default mode (verified by comparing JSON reports across formats).
- Progress is written to stderr, never to the report. It uses a spinner plus a `[####----]` bar, item counts and percentage. It is enabled automatically when stderr is a terminal; `--progress` forces it and `--no-progress` (or `--quiet`) disables it.
- Example terminal layout (colors omitted):

```text
DiffEverything 2.0.2 (Cyprus)
========================================================================
left     fixtures\text\old.txt  [text | 105 B]
right    fixtures\text\new.txt  [text | 160 B]
status   [DIFFERENT]
summary  1 files/entries compared | 1 changed | +3 -1 lines
elapsed  7 ms

-- Changes -------------------------------------------------------------
~ text: +3 -1
  @@ -2,1 +2,3 @@
    2     | -- old text
        2 | +- new text
```

- Packed/protected executables and APKs are detected before comparison from executable section names and APK shell-library entries (UPX, ASPack, Themida, VMProtect, Enigma, MPRESS, PECompact, NSPack, Armadillo, Obsidium, PELock, tElock, MoleBox, BoxedApp, 360 Jiagu, Tencent Legu, Bangcle, Alibaba, Baidu, Naqu and NetEase shells). Raw strings inside the binary are not treated as evidence, so the tool's own signature table cannot trigger a false positive. The CLI lists the detected packer and warns that analyzing or unpacking it may violate its license or applicable law, then asks whether to continue. `-y` accepts; non-interactive runs without `-y` stop with exit code `2`.
- Reports measure a difference ratio when the format provides one. Text and binary files use `(changed bytes / left bytes + changed bytes / right bytes) / 2`; images, tables, workbooks, notebooks and audio use semantic ratios (pixels, rows, cells or windows). Directories and archives average each entry's content ratio over the container's total entries, so touching every entry slightly no longer counts as a total change; one-sided entries count as fully changed. Structured formats without a reliable total report an unavailable ratio instead of a fabricated zero.
- The ratio drives `IDENTICAL`, `MINIMAL CHANGES`, `MINOR CHANGES`, `DIFFERENT`, `MOSTLY DIFFERENT` and `COMPLETELY DIFFERENT` verdicts. A complete-change verdict still appears automatically above 99%; `--detail full` and `--verdict`/`--verd` display the verdict and percentage in other cases. JSON exposes `schema_version`, `completely_different`, `difference_ratio` and `verdict`; the versioned envelope is documented in [docs/REPORT-SCHEMA.md](docs/REPORT-SCHEMA.md) with a JSON Schema in [docs/diff-report-v2.schema.json](docs/diff-report-v2.schema.json).
- `--security-scan` uses only Kaspersky's local `avp.com` interface. Common installation paths are auto-detected; `--kaspersky <FILE>` overrides detection. Scans use `/i0` (report only), so files are never disinfected or deleted. Detected threats abort with exit code `2`; a missing Kaspersky installation or stopped service produces a warning and the diff continues. `--scan-timeout` bounds each scan.
- Linked inputs (HTTP(S) files and Git repository URLs) are scanned automatically with the same local Kaspersky interface. `--no-security-scan` disables this default; `--security-scan` still enables it manually for any comparison.

## 2.0 Behavior Contracts: Decompilation and Linked Inputs

- Local file/folder comparison is offline: it performs no network access and no security scan.
- `--detail full` is the code-decompilation opt-in for APK/DEX and executable/shared-library inputs. With an interactive terminal it asks for approval (`Allow decompiled code comparison? [y/N]`); `-y`/`--yes` approves in advance. Non-interactive native disassembly without `-y` is skipped. When stdin is not a terminal, APK/DEX runs may authorize **only the embedded DEX-to-Java decompiler** automatically because `--detail full` already requested it; native disassembly still requires `-y` or interactive approval. Split opt-outs: `--no-native-disasm` keeps DEX semantic comparison while skipping native disassembly, `--no-dex-decompile` keeps native disassembly while skipping DEX decompilation, and `--no-decompile` skips both. Generated `R$*` resource and synthetic DEX classes are folded into a compact summary by default; use `--include-dex-generated` to expand them or `--ignore-dex-generated` to exclude them entirely. Embedded per-instruction decoding and the surrounding disassembly/DEX passes isolate panics: nonconforming ARM instructions fall back to `.hword`/`.word` and an unexpected disassembly panic degrades to the binary comparison with a warning instead of aborting the run. Explicit `--detail concise`/numeric detail clears any decompile options loaded from a session.
- Linked inputs (HTTP(S) files, Git repository URLs) are downloaded into a temporary directory and scanned by default with the local Kaspersky installation when available; `--no-security-scan` turns that off. A missing Kaspersky installation only warns and the comparison continues. Downloads with a declared size above 100 MiB ask for confirmation; `-y` accepts and non-interactive runs without `-y` fail. URL credentials are redacted from reports and error messages.
- These defaults are unchanged from 1.3.x but are documented as explicit 2.0 contracts so scripts can rely on them.

## Linked Files and Git History

- Any HTTP(S) URL can be used as LEFT or RIGHT. Files are downloaded into a temporary directory and compared locally; report paths keep the original URL.
- Windows builds embed aria2 1.37.0 and extract it to the temporary directory on first use. Other platforms use `aria2c` from PATH; if it is unavailable, the built-in HTTP client is used. `--aria2 <FILE>` selects a specific aria2c.
- A download whose declared size exceeds 100 MiB prints a warning and asks for confirmation. `-y` / `--yes` skips the prompt; non-interactive runs without `-y` stop with an error. `--download-timeout` bounds each download and clone.
- `--git-history` compares repository refs, HEAD, commit count and commit metadata (SHA, author, email, date, subject). Up to 2,000 commits are included per side; older history is summarized in a warning.
- Remote Git repositories are cloned as bare mirrors into the temporary directory. The clone first requests a blob-filtered mirror and retries a full mirror when the server does not support partial clones.
- Two `.git` URLs (HTTP(S), `file://`, `git://`, `ssh://` or `git@host:path`) enable Git-history mode automatically. One repository URL mixed with a local path requires `--git-history`.
- Linked inputs run the Kaspersky scan by default. Use `--no-security-scan` for an offline or non-Windows environment that has no Kaspersky installation.
- URL credentials are redacted from report left/right labels and error messages.

## Performance, Size and Hardening

- The 1.2.23 engine avoids repeated parsing: PDF text, positioned blocks, metadata and page geometry come from one `lopdf::Document` per side; DOCX/PPTX/ODT/ODP and XLSX metadata share one open ZIP `Package` per side; left and right document/workbook parsing runs through `rayon::join`. The PDF path decodes each page content stream once and derives both the text layer and positioned blocks from it; Office/OpenDocument media hashes stream through one reused 64 KiB buffer. Measured on the benchmark corpus, a 1000-page PDF is 8.3× faster, multipart DOCX 3.8×, multipart ODT 3.7×, PPTX 2.2× and XLSX 1.33×. See [docs/PERFORMANCE.md](docs/PERFORMANCE.md).
- Text comparison strips common line prefixes/suffixes before running Myers/patience, switches to patience for large changed middles, stops building hunks at the detail cap, skips word-level spans above a threshold, and avoids a full normalization copy when `--ignore-whitespace`/`--ignore-case` are off. On a 49 MB file with ten changed lines this is about 10× faster with 47% lower peak RSS, and memory is 80% lower on the 4.8 MB variant.
- Structured comparison returns immediately for equal subtrees, trims equal array edges, and aligns large arrays on stable 128-bit content fingerprints rather than serialising every value. The 50k-record JSON benchmark is about 1.46× faster with 13% lower peak RSS.
- Directories and archives pair unmatched entries by `(size, SHA-256)` and report `renamed_from`, so a rename is one moved entry instead of add+remove. Only unmatched entries are hashed, directory hashes hold an in-flight permit sized to the file, duplicate content is paired stably, and explicit CSV keys still win over implicit keys. Rename detection never changes `completeness` or exit codes.
- ZIP comparison scans the central directory once, keeps only entry metadata, pre-checks unpacked sizes, reads payloads on demand, and materialises changed pairs in bounded 32 MiB batches. On the 10k-entry / 82 MB ZIP case this cuts peak RSS by 89% and is about 1.66× faster. Uncompressed TAR, CPIO and AR/DEB use the same catalog-plus-byte-range approach; 10k-entry TAR drops peak RSS by 48% and is 1.36× faster. Compressed TAR, 7z, RPM, CAB, ISO and XAR still materialise entries.
- Single large-file comparisons show a byte progress bar with a live spinner while the parser runs; for archives progress uses two lines: the top line keeps the APK/file bar next to the entry-count bar, and the bottom line shows the actively unpacked entry with its own byte bar while ZIP data is decompressed. The spinner is driven by a background ticker, so a long PDF/DEX/document parse does not look frozen.
- Binary diffs detect a common prefix followed by a one-sided tail and collapse it into one summary such as `left has 2,000,000 extra byte(s) at 0x00562140 (all 0xff)` instead of printing thousands of `--` hex rows.
- Full-detail APK comparison can spend most of its time in embedded DEX-to-Java decompilation and native disassembly. Use `--no-native-disasm` to keep DEX semantic comparison, `--no-dex-decompile` to keep native disassembly, or `--no-decompile` to skip both and compare those entries as binaries.
- `--detail concise` is enforced while comparing, not only after the full report is built: text hunks, table rows, workbook cells, document blocks and slides stop at the display cap (default 10, configurable with `--detail <N>`). The cap is display-only; it does not change `completeness` (neither `Truncated` nor `DetailTruncated`) or turn an equal comparison into exit code `3`.
- `cargo build --release` is the only optimized profile: `opt-level = 3`, thin LTO, four codegen units and symbol stripping. Thin LTO keeps the binary close to a fat-LTO build while building roughly three times faster, and `cargo test --release` shares the same dependency artifacts, so the tested and the shipped binary come from one profile.
- `crates/diff-core/tests/integration.rs` is the single integration-test target; the six case modules are included from `tests/cases/` and no longer produce six separate link steps.
- Unit tests live outside `src/` in `tests/unit/<source path>.rs`; each source file mounts them with `#[cfg(test)] #[path]`, keeping private access without test code in the source files.
- Every comparison carries a shared `ResourceBudget`: archive readers and decompressors charge the bytes they unpack atomically, so rayon workers cannot race past the cap, and the budget latches when spent. Containers that omitted entries (archive entry caps, directory scan stop, depth limit, budget exhaustion) propagate `ComparisonCompleteness::Truncated` (input skipped) up the `DiffNode` tree into `DiffReport.completeness`; the CLI then exits `3` instead of `0` when nothing differed but the input was not fully compared. Report-detail caps (changed table rows, workbook cells, structured changes, DEX class bodies/one-sided class sets, hunks, binary rows) propagate `ComparisonCompleteness::DetailTruncated` instead: all input was compared, the verdict covers it, and exit codes are unchanged. Summary counters carry a partial-comparison qualifier, the input-truncation notice names the affected limit categories and the first limit warnings appear next to the summary in every renderer, while detail-truncation notices and per-node headers name the specific format/unit cap (text hunks, table rows, workbook cells, binary hex rows, image regions, waveform windows, decompiled bodies/hunks, and so on).
- Every format parser runs inside a panic guard with a child context: if a malformed input makes a parser panic, that parser's partial counters and warnings are discarded and the entry falls back to the binary comparison with a `{parser} parser panicked` warning. Directory and archive workers isolate panics per entry, shared ZIP/TAR/in-flight mutexes recover from poison, and the CLI reports any remaining root-level unwind as one clean `internal error` line with exit code `2`.
- Parsing safety hardening removes `unwrap`/`expect`/`unreachable!` panic paths from the format parsers, bounds ISO directory-record iteration (corrupt ISO images cannot spin the directory iterator forever and mark input truncation at the record cap), grows WOFF decompression buffers lazily instead of trusting declared table sizes, and validates fixed-width serialization fields with checked reads. A corrupted-fixture corpus test mutates representative fixtures for every format family and asserts no parser-panic warning or error escape.
- The scheduler bounds the parallel work set instead of only the thread count: every file task acquires its footprint (left + right size) from an in-flight gate (`--max-inflight-bytes`, default 256 MiB) before its contents are read. Leaf tasks release it when the node is built; container tasks release it before expanding nested entries, so a parent archive can never wait for children that need capacity the parent holds. A task larger than the budget is clamped and runs alone, and finished entry results are aggregated chunk by chunk.
- Office/OpenDocument ZIP parts are charged to the same expanded-byte budget used by archives: DOCX/PPTX/ODT/ODP/OFD XML and media reads, XLSX metadata/preflight and declared shared strings consume the budget, and exhaustion yields a truncated document node instead of an unbudgeted fallback. OFD also propagates the shared `max_doc_blocks` limit through the budgeted document entry. XLSX worksheets are preflighted from the actual cell bounding box before Calamine's dense allocation; a sheet using `A1` and `XFD1048576` is skipped safely and marked truncated. `max_workbook_cells` is shared across all sheets, 7z counts skipped entries toward its cap and marks the comparison incomplete, and `DirectoryDiff.truncated` mirrors the merged scan/comparison state.
- Format comparison is dispatched through a parser registry: every `FileKind` maps to a `FormatParser` (text, structured, notebook, sqlite, executable, dex, font, table, image, compression, archive, document, workbook, binary). Parsers charge unpacked bytes through the shared context, so a new format plugs in without touching the dispatcher or the resource model.
- The embedded Windows aria2 executable is stored zstd-compressed in the binary (2.07 MiB instead of 5.65 MiB) and decompressed to the temporary directory on first use. Raw binary SHA-256 is recorded in `THIRD_PARTY_LICENSES.md`.
- Directory and archive entry comparison shares one `Arc<GlobSet>` instead of cloning the matcher per entry, merges sorted key sets linearly, avoids a per-entry result-key clone, and skips progress-message formatting when progress is disabled.
- Every archive reader reads entries through one shared bounded read (`limit + 1` bytes), including CAB; XAR validates its header version, declared table-of-contents size before allocating, TOC/payload checksums and trailing compressed/heap data while bounding TOC and payload decoding; ZIP LZMA bounds the compressed stream as well as its output and validates decoded length and CRC-32. `--max-depth` counts container levels from the input root: leaves compare at `depth <= max_depth`, containers expand only below it, and a directory at the limit is reported as one `directory depth limit reached` node instead of being scanned.
- Both crates use `#![forbid(unsafe_code)]`.
- ANSI reports replace C0/C1 control characters (except tab) in untrusted paths and content, preventing terminal escape injection from malicious file contents or archive entry names.
- The TUI restores cursor, alternate-screen and raw-mode state through an RAII guard, including early errors and unwinding panics.
- Kaspersky report parsing reads at most 4 MiB from the temporary report file.

## Limitations

- PDF uses the text layer by default; `--pdf-visual` requires poppler `pdftoppm`, and `--ocr` requires Tesseract. Portable builds can be installed separately.
- PDF visual output includes `report.pdf` (side-by-side + heatmap) and `report-overlay.pdf` (raster red overlay) when built with `pdf-report` (the `full` variant), `report-vector.pdf` (vector rectangles appended to page content), `report.json` (machine-readable page summary), plus HTML/PNG; `report.html` embeds base64 PNGs and is self-contained. `minimal`/`standard` still write `report-vector.pdf`, `report.html`, `report.json` and the page images, but skip `report.pdf`/`report-overlay.pdf`.
- HTTP(S) file links, embedded Windows aria2 and WebDAV/SFTP/SMB remote inputs require the `linked-input`/`remote` features and are included in the `full` variant. `minimal`/`standard` are local-only and report a clear error for URL inputs. Local Git history via `--git-history` and `git` still works in every variant.
- Tree-sitter token/tree/graph modes only cover grammars compiled into the binary: `standard` includes Rust, Python, JavaScript, C, Go, Java and Lua; `full` includes all 22 languages (adds Bash, C++, C#, Ruby, Swift, TypeScript/TSX, Kotlin, PHP, SQL, PowerShell, Scala, Dart, Elixir, Haskell and Zig). Other languages fall back to text diff with a warning. `pdf-fallback` (the extra `pdf-extract` pass after the built-in `lopdf` page extractor) is included only in `full`.
- Animated/multi-frame images (GIF/APNG/WebP) get a bounded frame-by-frame comparison (up to 256 frames and 64M total decoded pixels per comparison) on top of the first-frame pixel diff; frames beyond the caps or undecodable frames are marked with `animation.truncated`/`decode_mode` (`decoded`, `partial` or `metadata-only`). AVIF/HEIC/HEIF have no pixel decoder in the standard dependency set and compare parsed ISOBMFF metadata plus payload digests only (`metadata_only: true`, with a warning). PSD/PSB layer pixel data is hashed without decompression, ORA layer bitmaps are hashed from the ZIP, and EXR chunk pixels are not decoded. Font `width_metrics.unicode_advances` lists every mapped codepoint, so very large CJK fonts can produce substantial structured-diff detail even though `--detail concise` caps the number of reported changes.
- GLB hashing covers at most 16 MiB per resource and 64 MiB total with `hash_truncated`/`hashed_bytes` markers; external buffer/image URIs are recorded but not fetched. Unknown GLB chunks after the JSON/BIN chunk are ignored for glTF document parsing but recorded with bounded digests so payload changes remain diff-visible; malformed containers and invalid buffer/accessor references fall back to binary diff.
- Structured-diff truncation (`StructuredDiff.truncated`) propagates as `ComparisonCompleteness::DetailTruncated` in full detail (it never changes status or exit code); concise display caps stay display-only. PDF page size/rotation metadata is keyed by absolute page index, so inserting a page with different geometry can shift those metadata entries; content-aligned PDF geometry metadata is a follow-up. DEX annotation diagnostics (`parse_errors`/`invariant_violations`) are not yet surfaced as detailed warnings.
- Embedded native disassembly is panic-isolated per instruction (nonconforming encodings become endian-aware raw `.hword`/`.word` lines) and at the comparison boundary (an unexpected panic degrades that file to the binary comparison with a warning). Every format parser and directory/archive worker is also panic-isolated with binary/truncated-unsupported fallback, shared locks recover from poison, and remaining root-level unwinds are reported as a single clean `internal error` with exit code `2`. Embedded decoders cover x86/x64, ARM/AArch64 (little/big endian), RISC-V RV32I/RV64I (M/A, common compressed RVC, rotations and added FP/vector subsets) and PowerPC/PowerPC64 (big/little endian, 64-bit rotates and added FP forms), with section instruction caps; unsupported encodings fall back to raw words and per-function structured report records remain a model follow-up.
- WebDAV / HTTP(S) / SFTP / SMB support file input; WebDAV / SFTP / SMB recursive directories.
- aria2 is embedded only in Windows builds. The executable is stored zstd-compressed in the binary and extracted to the temporary directory on first use; Linux and macOS use `aria2c` from PATH when present and otherwise fall back to the built-in HTTP downloader.
- Git history requires `git` on PATH. Remote histories are capped at 2,000 commits per side, and refs/commit metadata are compared rather than every commit patch.
- RPM supports gzip/xz/zstd payloads; ZIP supports bzip2, LZMA (method 14) and zstd entries.
- `--sync` only applies to local directories; remote inputs are rejected to avoid modifying temporary copies.
- `--external-tool` receives resolved local paths; remote inputs are downloaded to a temporary directory first.
- SFTP does not verify host fingerprints by default. Use `--sftp-known-hosts <FILE>` in production; missing or mismatched keys are rejected.
- Legacy `.doc` / `.ppt` are read through the shared OLE/CFB reader for text, piece-table/text-atom structure and core metadata (not full formatting/layout semantics); encrypted `.doc` payloads report only container metadata/digest, and malformed OLE inputs fall back to binary. `.msg` and `.msi` parsing is bounded to metadata/table rows and does not decode embedded messages or extract embedded MSI binary streams. `.xls` / `.ods` remain calamine-backed.
- DOCX/PPTX comparison covers text, paragraph/table structure, media hashes, run formatting and precise font/paragraph metrics (family, point size, bold/italic/underline, color, baseline, line spacing, indents), resolved styles/theme/numbering metadata, hyperlink targets, section-scoped header/footer references, shape geometry, slide size, comments, sections, layout/master summaries, semantic chart data with embedded chart workbook hashes and hidden-slide state. Pixel-accurate rendered layout is not compared. The ODF block parser and `documents_extra.rs` now share entity/whitespace/annotation/tracked-change semantics.
- Audio waveform comparison exposes left-side sample rate/channel metadata and only the first/default audio track for video containers; per-track waveforms and right-side layout metadata need a model extension. Executable byte-level offset snippets still inspect sections only (fat Mach-O byte snippets are skipped), and `detect.rs` does not yet recognize 64-bit byte-swapped fat Mach-O magic (`FAT_CIGAM_64`), though `executable.rs` handles it if reached.
- Parquet/Avro traverse all row groups/blocks up to the configured tabular input row cap (`max(10,000, max_table_rows * 64)`) and the shared expanded-byte budget; truncation sets `rows_truncated` and marks the node incomplete. ORC decodes primitive flat column data (Direct/RLEv1/RLEv2/boolean/dictionary, PRESENT, common compression) within row/byte caps, while nested LIST/MAP/STRUCT/UNION columns, encrypted streams and LZO data/metadata remain unsupported with explicit per-column markers. Arrow IPC decodes flat and nested/complex columns, interval (YearMonth/DayTime/MonthDayNano) columns and dictionary batches under per-batch caps, plus LZ4_FRAME/ZSTD compressed record-batch/dictionary bodies with bounded exact-size per-buffer decompression; unsupported dictionary payloads and compression codecs remain summarized. HDF5 decodes compact/contiguous/chunked datasets (common filters and v1/v2/fixed-array chunk indexes) and traverses compact, old-style group and bounded dense fractal-heap links; unsupported filters, extensible-array indexes, filtered/huge fractal heaps and legacy v1/v2 layouts remain metadata-only with explicit markers. DuckDB decodes header/checkpoint/free-list and catalog schema/table/column metadata (storage versions 64-70; row-group/table data, complex logical types and encrypted catalogs remain metadata-only). Redis RDB verifies CRC64 footers for version 5+ (zero checksum is recorded as disabled, non-zero mismatches reject the file), decodes listpack/ziplist/intset/zipmap/quicklist compact encodings semantically with bounded per-key fallback markers, while stream listpack contents remain digest/summary based and key-metadata/pre-GA module records are unsupported; LMDB LEAF2/sub-pages are not decoded; Berkeley DB support targets modern 4.x/5.x btree/hash metadata and omits encrypted, legacy 1.85/1.86, off-page duplicate and recno/queue data pages. RocksDB SSTable support covers standard block-based tables; custom index builders, compressed-block dictionaries (files whose blocks need a dictionary fall back), Xpress compression, encrypted files and format_version 8 common-prefix blocks are not decoded. Package parsers use fixed internal limits rather than the shared `ResourceBudget`, and AppImage SquashFS candidate validation/SquashFS/Snap panic recovery plus MSIX/AAB duplicate-entry inventory checks remain follow-ups.
- Java class comparison covers runtime/parameter/type annotations, AnnotationDefault, Module/ModulePackages/ModuleMainClass and MethodParameters; record-component annotations and exotic custom attributes remain hashed rather than semantically decoded. StackMapTable/debug tables are intentionally treated as non-semantic. Git split-index (`link`) files and unknown mandatory lowercase extensions fall back to binary comparison, and true split-index merging would need sibling `sharedindex.<hash>` file context. CBOR `undefined`/unassigned simple values and schema-dependent Protobuf interpretations (signed/zigzag/packed) remain generic-decoder follow-ups.
- Text decoding lossiness is reported as an additive warning and `DetailTruncated` completeness marker; BOM-less UTF-16 is handled consistently by merge/detection within conservative checks, and extensionless GBK uses bounded chardetng+strict-decode sniffing. `detect.rs` validates option-prefixed `authorized_keys` lines by parsing the full known key blob; OpenSSH certificate fields, ECDSA/SK signature parts and security-key/WebAuthn attributes are modeled. ICO and CUR still both report top-level `"format": "ico"`. Native disassembly supports big-endian ARM/AArch64, `$a`/`$t`/`$d` mode inference and added RISC-V/PowerPC FP/vector/rotate subsets; per-function structured report records still require a model extension and unsupported encodings fall back to raw words. REGF `db` big-data cells are reassembled and transaction-log/backup metadata roles are exposed (transaction logs with missing bins are metadata-only); LNK decodes typed PropertyStore payloads and common ID-list item bodies with raw fallbacks for exotic types; EVTX decodes nested BinXML substitutions, namespace mappings and structured arrays within caps, while message/provider metadata rendering remains out of scope.
- OFD uses the budgeted document entry so `max_doc_blocks`/`ResourceBudget` truncation and fallback are propagated in the engine, but separate OFD annotation/font-resource definitions are not semantically resolved. Archive entries still lack per-entry metadata comparison (mtime/mode/uid/gid/codec), and XAR hardlink/special-file entries remain ignored as archive members (payload ranges are only accounted for trailing-data validation). Syntax graph reports expose only the left/source path for moved nodes (no destination path) and cross-parent moves are not detected. Decompiled Java bodies still contain raw DEX names (mapping applies to headers/semantic snapshots), `dex_semantic.rs` does not yet mirror first-wins handling for malformed duplicate descriptors, and mapping inline-frame line ranges are discarded.
- PDF visual reports do not carry a truncation/completeness field for `--pdf-max-pages`, and external pdftoppm/tesseract processes have no shared timeout; sync keys use lossy string/backslash normalization (literal-backslash/non-UTF-8 filenames can collide on Unix). Folder-patch base verification still uses `DefaultHasher` (SHA-256 would need a format-version bump), HDIFF19 does not carry symlinks/modes, and the 1 GiB HDIFF/bsdiff output cap is a private constant.
- XLSX/ODS comparison covers sheet order, visibility, values, formulas, row alignment, merged ranges, defined names, hidden dimensions, drawing references, chart XML hashes and conditional-formatting rule attributes/formulas. Differential-style (`dxf`) font/fill/border attributes are expanded into the rule details.
- PDF/OFD comparison is page- and text-block-aligned and includes PDF metadata, XMP metadata, embedded font descriptor summaries, content-aligned page geometry, page sizes and positioned text blocks; rendered layout and font metric matching are not compared. `--pdf-visual` artifacts are summarized inside the document report and JSON, and remain available as separate HTML/PNG/PDF/`report.json` files.
- Cross-format PDF/DOCX/ODT/PPTX/ODP/EPUB comparisons use normalized block paths where both sides expose them; remaining mixed document pairs still use extracted text with a type-mismatch warning. EPUB chapter paragraph/heading block extraction is bounded by `max_doc_blocks`.
- XLSX worksheets whose actual used range exceeds a safety cap derived from `max_workbook_cells` are skipped before Calamine allocates the dense bounding box and reported as truncated. CSV input parsing stops at `max(10,000, max_table_rows × 64)` rows, and DOCX table retention stops at `max_table_rows`; both propagate truncation.
- Default limits are 64 MiB per file, 10,000 directory entries and 2,000 archive entries; all are configurable. `--no-file-size-limit` removes the per-file limit, `--no-entry-limit` removes directory/archive entry caps, and `--no-limits` removes all analysis limits. These flags can consume a lot of memory or time on huge inputs.
- Unpacked data is additionally bounded by a shared expanded-bytes budget (default 1 GiB): every archive reader and decompressor charges the bytes it materializes across both sides and all nesting levels, and once the budget is spent the remaining entries are skipped and the report is marked truncated. Document package entries reserve their declared size before decompression and settle to the bytes actually read, so the same cap also bounds in-flight memory when `--no-file-size-limit` is used. Directory scans also stop at the entry limit instead of enumerating trees that cannot be compared anyway.
- Encrypted ZIPs and archives with unsupported compression fall back to binary with a warning.
- PyTorch support targets the current ZIP checkpoint format (`.pt`/`.pth`/`.ckpt`): pickle opcodes are interpreted by a bounded, no-execution virtual machine that symbolically reconstructs reducers (arbitrary Python objects are never instantiated); tensor payloads are mapped to storage entries with sizes/SHA-256 and bounded per-tensor numeric statistics (F64/F32/F16/BF16/I64/I32/I16/I8/U8/BOOL; byteorder, storage_offset and stride aware with sampled markers and explicit status markers for unsupported dtypes, invalid layouts or gather limits), with pairwise numeric delta metrics for matching tensors (`numeric_comparisons`); complex/quantized dtypes remain unsummarized, and legacy non-ZIP torch streams, encrypted/unsupported ZIP entries, out-of-band pickle buffers and malformed archives fall back to binary diff. TFLite parsing validates FlatBuffers structure and metadata (builtin options/custom option payloads are not decoded beyond type and digest; buffers are hashed in place without copying). FlatBuffers binary files have no magic number, so generic `.fb`/`.flatbuffer` detection relies on the extension while `TFL3` stays TFLite; the generic binary summary validates structure and hashes the whole buffer (`schema_decoded: false`) without schema-aware field decoding, and `.fbs` schema text uses a practical bounded parser (preprocessor directives and advanced schema features are unsupported and fall back to binary).
- RAR support is a bounded pure-Rust parser (no `unrar`/`7z`/`rar` subprocess and no decompression); stored-method entry payloads get bounded SHA-256/previews and explicit status markers, while compressed/encrypted/split entries are marked unavailable and malformed/encrypted-header archives fall back to binary diff. FAT/NTFS/HFS+/HFSX/exFAT/UDF now perform bounded recursive directory traversal and file payload hashing (caps for depth, entries, per-file/total bytes, cycles and unsafe paths; HFS classic remains metadata-only; NTFS traversal is bounded by the MFT scan and hashes the default unnamed stream; UDF indirect entries and full decompression are not decoded; exFAT up-case/allocation bitmaps are not decoded). Android LP remains metadata/extent-summary only without reading partition payloads. `docs/FORMAT-EVALUATIONS.md` records the limits, detection rules and design rationale. Detection reads a 64 KiB header window so the UDF Volume Recognition Sequence at sector 16 and Android LP metadata can be recognized by magic.

## License

MIT. See [LICENSE](LICENSE) and [THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md) for the project license and third-party notices. The Windows build bundles the unmodified GPL-2.0-or-later aria2 1.37.0 executable and invokes it as a separate process; its GPL text, OpenSSL notice and authors are reproduced under `crates/diff-cli/assets/` and in `THIRD_PARTY_LICENSES.md`. Reference projects were used to study algorithms and design; GPL/LGPL code from diffoscope, diff-pdf, Graphtage and others was not copied.
