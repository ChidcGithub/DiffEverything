use anyhow::Result;
use diff_core::model::TOOL_VERSION;

struct FormatInfo {
    name: &'static str,
    category: &'static str,
    aliases: &'static [&'static str],
    summary: &'static str,
    features: &'static [&'static str],
    notes: &'static [&'static str],
}

const FORMATS: &[FormatInfo] = &[
    FormatInfo {
        name: "text",
        category: "Text and code",
        aliases: &["txt", "log", "reg", "plain"],
        summary: "Plain text and source files, including UTF-8, UTF-16 and GBK input.",
        features: &[
            "Line diff with configurable context",
            "Word-level inline highlights on changed lines",
            "Ignore whitespace, case or comments",
            "Tree-sitter token, syntax-tree and graph modes for supported languages",
            "Streaming summary fallback for files above the detailed-diff limit",
            "Lossy decoding warnings and completeness markers",
            "Conservative BOM-less UTF-16, UTF-16 merge and extensionless GBK sniffing",
        ],
        notes: &[
            "Concise mode drops equal context and caps detail; full mode keeps everything.",
            "Capabilities shared with the `code` language families.",
        ],
    },
    FormatInfo {
        name: "code",
        category: "Text and code",
        aliases: &[
            "rust",
            "python",
            "javascript",
            "typescript",
            "js",
            "ts",
            "c",
            "cpp",
            "c++",
            "go",
            "java",
            "bash",
            "shell",
            "ruby",
            "csharp",
            "c#",
            "swift",
            "lua",
            "kotlin",
            "php",
            "sql",
            "powershell",
            "scala",
            "dart",
            "elixir",
            "haskell",
            "zig",
        ],
        summary: "Source code with language-aware token and syntax-tree comparison.",
        features: &[
            "Line, token, syntax-tree and graph-event modes",
            "Comment ignoring for supported grammars",
            "Syntax-aware matching across moved or reformatted nodes",
            "Word-level highlights in line mode",
        ],
        notes: &[
            "Language is selected from the file extension.",
            "`--mode tree` and `--mode graph` fall back to text when parsing fails.",
        ],
    },
    FormatInfo {
        name: "json",
        category: "Structured data",
        aliases: &["json", "json5", "openapi", "swagger"],
        summary: "JSON and JSON5 objects, arrays and OpenAPI documents.",
        features: &[
            "Semantic path-level added, removed and changed values",
            "Array similarity alignment instead of strict index matching",
            "OpenAPI breaking-change markers",
            "Cross-format comparison with YAML, TOML, INI, XML, HTML, Plist and Pickle",
        ],
        notes: &[
            "Concise caps changes; full shows every change up to the configured limit.",
            "Limits: `--max-rows`, `--no-limits`.",
        ],
    },
    FormatInfo {
        name: "yaml",
        category: "Structured data",
        aliases: &["yaml", "yml"],
        summary: "YAML mappings, sequences and scalar values.",
        features: &[
            "Semantic path-level diff",
            "Array similarity alignment",
            "Cross-format comparison with JSON and other structured formats",
        ],
        notes: &["Malformed YAML falls back to text comparison."],
    },
    FormatInfo {
        name: "toml",
        category: "Structured data",
        aliases: &["toml"],
        summary: "TOML tables, arrays and values.",
        features: &[
            "Semantic table and key diff",
            "Cross-format comparison with JSON and other structured formats",
        ],
        notes: &["Malformed TOML falls back to text comparison."],
    },
    FormatInfo {
        name: "ini",
        category: "Structured data",
        aliases: &["ini", "cfg", "conf"],
        summary: "INI-style sections and keys.",
        features: &[
            "Section/key-level added, removed and changed values",
            "Cross-format structured comparison",
        ],
        notes: &["Malformed INI falls back to text comparison."],
    },
    FormatInfo {
        name: "xml",
        category: "Structured data",
        aliases: &["xml"],
        summary: "XML element trees, attributes and text.",
        features: &[
            "Element and attribute path diff",
            "Cross-format structured comparison",
        ],
        notes: &["Malformed XML falls back to text comparison."],
    },
    FormatInfo {
        name: "html",
        category: "Structured data",
        aliases: &["html", "htm"],
        summary: "HTML documents parsed into a semantic tree.",
        features: &[
            "Element and attribute diff",
            "Cross-format structured comparison",
        ],
        notes: &["Malformed HTML falls back to text comparison."],
    },
    FormatInfo {
        name: "plist",
        category: "Structured data",
        aliases: &["plist", "mobileconfig"],
        summary: "XML and binary Apple property lists.",
        features: &[
            "Semantic property-list diff",
            "Cross-format structured comparison",
        ],
        notes: &["Both XML and binary plist encodings are supported."],
    },
    FormatInfo {
        name: "pickle",
        category: "Structured data",
        aliases: &["pickle", "pkl"],
        summary: "Python pickle objects with readable fallback for unknown globals.",
        features: &["Semantic object diff", "Cross-format structured comparison"],
        notes: &["Unsafe or unknown globals are rendered readably instead of executed."],
    },
    FormatInfo {
        name: "gettext",
        category: "Structured data",
        aliases: &["mo", "gettext"],
        summary: "Compiled gettext .mo message catalogs.",
        features: &["Header, charset, message and plural-form diff"],
        notes: &["Malformed catalogs fall back to binary comparison."],
    },
    FormatInfo {
        name: "jsonl",
        category: "Structured data",
        aliases: &["jsonl", "ndjson", "json-lines"],
        summary: "JSON Lines / NDJSON record streams.",
        features: &[
            "Each non-blank line parsed as JSON and compared as an array of records",
            "Line-level add/remove/change paths with semantic JSON diffing",
        ],
        notes: &["Invalid JSON reports the failing line and falls back to text diff."],
    },
    FormatInfo {
        name: "properties",
        category: "Structured data",
        aliases: &["properties", "env", "dotenv"],
        summary: "Java .properties and .env key/value files.",
        features: &[
            "Key-level added, removed and changed values",
            "Comments, escapes, line continuations, quoted values and export prefixes",
        ],
        notes: &["Malformed data falls back to text diff."],
    },
    FormatInfo {
        name: "hcl",
        category: "Structured data",
        aliases: &["hcl", "tf", "tfvars", "terraform", "nomad"],
        summary: "HCL / Terraform configuration subset.",
        features: &[
            "Attribute and labelled block tree comparison",
            "Strings, heredocs, numbers, booleans, null, lists, maps and raw expressions",
        ],
        notes: &[
            "Unknown expression syntax is preserved as raw expression text; parse errors fall back to text diff.",
        ],
    },
    FormatInfo {
        name: "structured",
        category: "Structured data",
        aliases: &["structured", "cross-format", "json+yaml", "yaml+json"],
        summary: "Cross-format semantic comparison (for example JSON against YAML).",
        features: &[
            "Parse both sides into one common tree",
            "Path-level semantic diff across formats",
        ],
        notes: &["Available whenever both inputs have a structured representation."],
    },
    FormatInfo {
        name: "bson",
        category: "Structured data",
        aliases: &["bson"],
        summary: "BSON binary documents.",
        features: &[
            "Recursive document, array and typed-value comparison",
            "ObjectId, binary, regex, date, timestamp, decimal128, code-with-scope and min/max keys",
            "Concatenated top-level documents exposed as $documents",
        ],
        notes: &["Malformed BSON falls back to binary/text diff."],
    },
    FormatInfo {
        name: "notebook",
        category: "Structured data",
        aliases: &["ipynb", "notebook", "jupyter"],
        summary: "Jupyter notebooks with cell-level comparison.",
        features: &[
            "Cell-level source, output and execution-count diff",
            "Global cell-id alignment and moved-cell detection",
            "Three-way notebook merge",
        ],
        notes: &["Concise caps cells; full shows all changed cells."],
    },
    FormatInfo {
        name: "csv",
        category: "Tables and spreadsheets",
        aliases: &["csv", "tsv"],
        summary: "Delimited tables with row and cell comparison.",
        features: &[
            "Header, column, row and cell diff",
            "Keyed or LCS-aligned rows, including row moves and duplicate keys",
            "UTF-8/UTF-16/legacy encoding and BOM detection",
            "`--ignore-columns` and `--numeric-tolerance`",
            "Added, removed, changed and moved row markers",
        ],
        notes: &["Limits: `--max-table-rows`, `--no-limits`."],
    },
    FormatInfo {
        name: "workbook",
        category: "Tables and spreadsheets",
        aliases: &["xlsx", "xls", "ods", "spreadsheet"],
        summary: "Excel and OpenDocument spreadsheets.",
        features: &[
            "Worksheet and cell diff by address",
            "Sheet added/removed/reordered/renamed detection",
            "Hidden-sheet, hidden-row and hidden-column state changes",
            "Merged-cell ranges and defined names",
            "Cached values plus optional formula comparison (`--compare-formulas`)",
            "Row insertion/deletion alignment to avoid shifted-cell noise",
            "Drawing references, chart XML hashes, conditional-formatting rules and `--ignore-columns` column letters",
        ],
        notes: &["Limits: `--max-workbook-cells`, `--no-limits`."],
    },
    FormatInfo {
        name: "sqlite",
        category: "Tables and spreadsheets",
        aliases: &["sqlite", "sqlite3", "db"],
        summary: "SQLite databases compared semantically.",
        features: &[
            "Table, column, row, index and trigger diff",
            "Physical-layout differences can compare equal",
        ],
        notes: &["Equal databases with different page sizes or layouts compare equal."],
    },
    FormatInfo {
        name: "duckdb",
        category: "Tables and spreadsheets",
        aliases: &["duckdb", "ddb"],
        summary: "DuckDB single-file database headers, storage and checkpoint catalog metadata.",
        features: &[
            "Bounded main-header validation (DUCK magic, version, flags, git metadata, encryption state)",
            "Dual database-header slot decoding, active checkpoint selection and checksum verification",
            "Metadata sub-block chaining with cycle detection, free-list checkpoint metadata and sorted entries",
            "Bounded catalog decoding for schemas, tables, columns, table checkpoint pointers and block index pointers",
            "Block allocation/vector size, block count and file-size consistency summary",
        ],
        notes: &[
            "Catalog decoding supports storage versions 64-70; row-group/table data blocks, complex logical types and encrypted catalogs remain metadata-only with explicit markers.",
            "Malformed/truncated headers or metadata fall back to binary diff.",
        ],
    },
    FormatInfo {
        name: "redis-rdb",
        category: "Tables and spreadsheets",
        aliases: &["redis-rdb", "rdb"],
        summary: "Redis RDB snapshot files.",
        features: &[
            "Bounded header, AUX, module-aux, SELECTDB/RESIZEDB and expiry/idle/frequency metadata parsing",
            "Strings with integer and LZF encodings, lists, sets, zsets, hashes (including field expiry), quicklists and streams",
            "Digest/preview summaries for compact encodings (listpack, ziplist, intset, zipmap) with canonical value digests",
            "Per-database key/type counts, sorted keys and safe fallback on truncation or unsupported types",
        ],
        notes: &[
            "Keys are sorted canonically and values carry SHA-256/digest summaries for layout-independent comparison.",
            "RDB CRC64 footer is recorded but not verified; key-metadata and pre-GA module opcodes fall back.",
        ],
    },
    FormatInfo {
        name: "lmdb",
        category: "Tables and spreadsheets",
        aliases: &["lmdb"],
        summary: "LMDB data files (MDB_MAGIC 0xBEEFC0DE).",
        features: &[
            "Bounded 64-bit/32-bit meta-page parsing and active transaction selection",
            "B+tree branch/leaf traversal with cycle, depth, page and entry caps",
            "Overflow and named sub-database handling; sorted logical key/value summaries",
        ],
        notes: &[
            "Physical meta-page/page-layout fields are excluded from semantic comparison so logical entries compare equal across layouts.",
            "LEAF2 duplicate-fixed pages and sub-pages are not decoded; files using them fall back to binary diff.",
        ],
    },
    FormatInfo {
        name: "berkeley-db",
        category: "Tables and spreadsheets",
        aliases: &["berkeley-db", "bdb"],
        summary: "Berkeley DB 4.x/5.x btree and hash files.",
        features: &[
            "Metadata page validation (magic, version, page size, type, free/last page, key/record counts)",
            "Btree internal/leaf traversal and hash bucket page entry extraction with overflow handling",
            "Per-entry key/value digests plus bounded cycle/page/depth caps",
        ],
        notes: &[
            "Encrypted databases, legacy 1.85/1.86 headers, off-page duplicate leaves/items and recno/queue data pages are not decoded.",
            "Physical metadata and page visitation are stripped before semantic entry comparison.",
        ],
    },
    FormatInfo {
        name: "rocksdb-sstable",
        category: "Tables and spreadsheets",
        aliases: &["rocksdb-sstable", "rocksdb", "sst", "ldb", "rocksdb-sst"],
        summary: "RocksDB block-based SSTable and legacy LevelDB-compatible .ldb files.",
        features: &[
            "Legacy 48-byte and 53-byte v1-v8 footer validation with table magic, checksum and index type metadata",
            "Metaindex, properties, range deletion, index and data block traversal including two-level indexes",
            "Prefix-compressed blocks, restart validation, optional index value delta encoding and CRC32C block/footer verification",
            "None, Snappy, zlib/deflate, bzip2, LZ4/LZ4HC and zstd block decompression with size caps",
            "Sorted logical key/value summaries, SHA-256 digests, bounded properties and truncation markers",
        ],
        notes: &[
            "Custom index builders, compressed-block dictionaries, format_version 8 common-prefix blocks and Xpress compression fall back to binary comparison.",
            "Physical block layout, checksums, block counts and compression histograms are excluded from semantic comparison.",
        ],
    },
    FormatInfo {
        name: "pdf",
        category: "Documents and mail",
        aliases: &["pdf"],
        summary: "PDF text layer, page structure, metadata and optional visual comparison.",
        features: &[
            "Page-aligned text-layer diff with added/removed/moved page detection",
            "Page count, page sizes, metadata, positioned text blocks and stable `page[n]` paths",
            "Bounded XMP metadata extraction and embedded font descriptor summaries",
            "`--pdf-visual` page comparison summarized in the document report/JSON, with HTML/PNG/PDF artifacts",
            "`--ocr` scanned-page text extraction with Tesseract",
        ],
        notes: &[
            "Visual mode requires poppler `pdftoppm`; OCR requires Tesseract.",
            "Limits: `--pdf-max-pages`, `--no-limits`.",
        ],
    },
    FormatInfo {
        name: "ofd",
        category: "Documents and mail",
        aliases: &["ofd"],
        summary: "Open Fixed-layout Document page text.",
        features: &[
            "ZIP container parsing",
            "Page-aligned text diff with added/removed/moved page detection",
        ],
        notes: &[],
    },
    FormatInfo {
        name: "docx",
        category: "Documents and mail",
        aliases: &["docx"],
        summary: "Word documents compared by block and table structure.",
        features: &[
            "Body, header, footer, footnote, endnote and comment block diff",
            "Paragraph, heading, list and table structure with stable paths",
            "Resolved styles, theme fonts/colors and numbering definitions",
            "Hyperlink relationship targets and section-scoped header/footer mapping",
            "Precise run/paragraph metrics (font family, point size, bold/italic/underline, color, alignment, spacing, indents)",
            "Moved-block detection and embedded media hashes",
        ],
        notes: &[
            "Legacy .doc files use the OLE/CFB Word text extractor (see the `doc` entry).",
            "DOCX vs ODT/PDF/EPUB uses normalized block mapping; remaining mixed document pairs use extracted text with a type-mismatch warning.",
        ],
    },
    FormatInfo {
        name: "pptx",
        category: "Documents and mail",
        aliases: &["pptx"],
        summary: "PowerPoint presentations compared by slide, shape and presentation metadata.",
        features: &[
            "Presentation-order slide diff with added/removed/moved slides",
            "Shape-level text, tables, media and notes mapping",
            "Shape geometry, run font metrics and hidden-slide state",
            "Slide size, slide sections, comments and layout/master summaries",
            "Semantic chart series/categories/values and embedded chart workbook hashes",
            "Slide layout relationship tracking",
        ],
        notes: &[
            "Legacy .ppt files use the OLE/CFB PowerPoint text/record extractor (see the `ppt` entry).",
            "PPTX vs ODP/PDF/DOCX/ODT/EPUB uses normalized slide/page/block paths where supported.",
        ],
    },
    FormatInfo {
        name: "doc",
        category: "Documents and mail",
        aliases: &["doc", "legacy-doc", "word"],
        summary: "Legacy Word 97-2003 binary documents (OLE/CFB).",
        features: &[
            "FIB parsing with flags, encryption marker and table-stream selection",
            "Bounded Clx piece-table extraction (compressed and UTF-16LE pieces)",
            "Core SummaryInformation metadata where present",
            "Malformed or encrypted structures fall back cleanly",
        ],
        notes: &[
            "Extracts text and document metadata, not full paragraph formatting.",
            "Use DOCX for Word Open XML structure, tables and media.",
        ],
    },
    FormatInfo {
        name: "ppt",
        category: "Documents and mail",
        aliases: &["ppt", "legacy-ppt", "powerpoint"],
        summary: "Legacy PowerPoint 97-2003 binary presentations (OLE/CFB).",
        features: &[
            "Bounded record-tree traversal with depth and record caps",
            "TextCharsAtom/TextBytesAtom extraction with slide persist metadata",
            "Current User stream metadata and SummaryInformation where present",
        ],
        notes: &[
            "Concise text and record summary rather than full shape/layout semantics.",
            "Use PPTX for shape, font, geometry and notes comparison.",
        ],
    },
    FormatInfo {
        name: "msg",
        category: "Documents and mail",
        aliases: &["msg", "outlook", "ole-msg"],
        summary: "Outlook MSG message containers (OLE/CFB).",
        features: &[
            "Message metadata: subject, sender, message class, conversation topic and headers",
            "UTF-16LE/UTF-8 property decoding for body, HTML body and timestamps",
            "Recipient and attachment storages with filenames, methods and data digests",
            "Bounded body previews plus full SHA-256 digests",
        ],
        notes: &["Embedded messages and custom property streams are not decoded."],
    },
    FormatInfo {
        name: "msi",
        category: "Documents and mail",
        aliases: &["msi", "windows-installer", "installer"],
        summary: "Windows Installer MSI databases (OLE/CFB).",
        features: &[
            "_StringPool/_StringData resolution with codepage and 2/3-byte string refs",
            "_Columns/_Tables schema discovery including encoded MSI stream names",
            "Column-major table row decoding for string, integer (biased) and binary columns",
            "Row caps with explicit rows_truncated/truncated markers",
        ],
        notes: &[
            "Embedded binary table streams are reported as raw flags, not extracted payloads.",
        ],
    },
    FormatInfo {
        name: "office",
        category: "Documents and mail",
        aliases: &["office", "ole-office"],
        summary: "Unclassified legacy OLE Office containers.",
        features: &["Binary comparison fallback"],
        notes: &["Use `doc`, `ppt`, `msg` or `msi` for supported OLE/CFB formats."],
    },
    FormatInfo {
        name: "odt",
        category: "Documents and mail",
        aliases: &["odt"],
        summary: "OpenDocument text documents compared by block and table.",
        features: &[
            "Paragraph, heading and table block diff with stable paths",
            "Entity-decoded text with whitespace/annotation/tracked-change parity",
            "Metadata and embedded media hashes",
            "Mixed-document block mapping against DOCX/PDF/EPUB",
        ],
        notes: &[],
    },
    FormatInfo {
        name: "odp",
        category: "Documents and mail",
        aliases: &["odp"],
        summary: "OpenDocument presentations compared by slide block.",
        features: &[
            "Slide-order block diff with stable `slide[n]` paths",
            "Entity-decoded text with whitespace/annotation/tracked-change parity",
            "Metadata and embedded media hashes",
        ],
        notes: &[],
    },
    FormatInfo {
        name: "epub",
        category: "Documents and mail",
        aliases: &["epub"],
        summary: "EPUB books with structured metadata, spine and chapter/block comparison.",
        features: &[
            "Metadata, spine, encryption and chapter text diff",
            "Bounded chapter paragraph/heading block extraction for mixed-document block mapping",
            "Cross-format block comparison with PDF/DOCX/ODT/PPTX",
        ],
        notes: &[],
    },
    FormatInfo {
        name: "xps",
        category: "Documents and mail",
        aliases: &["xps", "oxps", "openxps"],
        summary: "XPS and OpenXPS fixed-document packages.",
        features: &[
            "OPC `[Content_Types].xml`, root relationships and `FixedDocumentSequence.fdseq` validation",
            "FixedDocument (`*.fd`) / FixedPage (`*.fxml`) page order with relationship and deterministic entry fallbacks",
            "Page dimensions, positioned `Glyphs` text runs, `Path` geometry and image references",
            "Core metadata and SHA-256/size hashes for referenced fonts and images",
        ],
        notes: &[
            "Bounded ZIP and XML readers; malformed or over-limit packages fall back to binary diff.",
            "Glyph outlines are not rasterized or decoded; referenced resources are hashed.",
        ],
    },
    FormatInfo {
        name: "visio",
        category: "Documents and mail",
        aliases: &["visio", "vsdx", "vsdm", "vssx", "vstx"],
        summary: "Visio Drawing packages (.vsdx / .vsdm).",
        features: &[
            "`visio/document.xml` metadata, style sheets, document sheet cells and sections",
            "`visio/pages/pages.xml` page order, IDs, names and page sizes",
            "Per-page shapes with cells, Line/Char/Paragraph/Geometry sections, rows and decoded text",
            "Connectors, connects, theme and masters summaries plus `visio/media/*` hashes",
        ],
        notes: &[
            "Bounded XML depth/element caps; malformed or over-limit packages fall back to binary diff.",
            "Geometry is compared as cell/row data rather than rendered paths; masters/theme are summarized.",
        ],
    },
    FormatInfo {
        name: "rtf",
        category: "Documents and mail",
        aliases: &["rtf"],
        summary: "Rich Text Format documents.",
        features: &["Paragraph text and control-word extraction and diff"],
        notes: &[],
    },
    FormatInfo {
        name: "eml",
        category: "Documents and mail",
        aliases: &["eml", "email"],
        summary: "Email messages.",
        features: &["Header, text/HTML body, attachment and attachment-hash diff"],
        notes: &[],
    },
    FormatInfo {
        name: "markdown",
        category: "Documents and mail",
        aliases: &["markdown"],
        summary: "Markdown documents compared by block structure.",
        features: &[
            "Headings, paragraphs, code fences, lists, blockquotes, rules and pipe tables",
            "Optional YAML front matter captured separately",
        ],
        notes: &["Malformed Markdown falls back to text diff."],
    },
    FormatInfo {
        name: "subtitle",
        category: "Documents and mail",
        aliases: &["subtitle", "srt", "vtt", "ass", "ssa"],
        summary: "Subtitle files (SRT, WebVTT, ASS/SSA).",
        features: &[
            "Cue timing, speaker, style and text comparison",
            "Auto-detects SRT, WebVTT and ASS/SSA",
        ],
        notes: &["Malformed or empty subtitle files fall back to text diff."],
    },
    FormatInfo {
        name: "image",
        category: "Images and media",
        aliases: &[
            "png", "jpg", "jpeg", "gif", "webp", "bmp", "tiff", "tif", "avif", "heic", "heif",
            "image",
        ],
        summary: "Raster images.",
        features: &[
            "Pixel difference ratio and changed-region bounding boxes",
            "YIQ perceptual tolerance with `--image-threshold`",
            "Container/animation metadata (format, frame count, loop count, bit depth, animation timing digest)",
            "Bounded frame-level diff for animated GIF, APNG and animated WebP (frame timing/disposal/rect metadata, decoded pixel differences and payload digests)",
            "AVIF/HEIC/HEIF ISOBMFF metadata (boxes, ispe dimensions, pixel format/depth, items, tracks, alpha/auxiliary items, irot/imir transforms, payload digest)",
            "Heatmap and side-by-side image output",
            "Optional OCR text comparison",
        ],
        notes: &[
            "Still pixel comparison uses the first decoded frame; animated images add a frame-by-frame comparison with bounded frame/pixel caps and a truncation marker.",
            "AVIF/HEIC/HEIF have no pixel decoder in the standard build, so they compare parsed ISOBMFF metadata only (reported as metadata-only with a warning).",
            "OCR requires Tesseract.",
        ],
    },
    FormatInfo {
        name: "ico",
        category: "Images and media",
        aliases: &["ico", "cur"],
        summary: "Windows icon and cursor containers.",
        features: &["Image entry semantics, dimensions and payload comparison"],
        notes: &[],
    },
    FormatInfo {
        name: "psd",
        category: "Images and media",
        aliases: &["psd", "psb", "photoshop"],
        summary: "Adobe Photoshop PSD and PSB layered images.",
        features: &[
            "Header, color mode, bit depth, dimensions and channel count",
            "Bounded image resource table with IDs, names and SHA-256 digests",
            "Layers with bounds, channels, blend mode, opacity, visibility, names, section dividers and layer IDs",
            "Compressed layer/merged pixel data digests without decompression",
        ],
        notes: &[
            "Layer pixel payloads are hashed, not decoded or decompressed.",
            "Malformed files fall back to binary diff.",
        ],
    },
    FormatInfo {
        name: "ora",
        category: "Images and media",
        aliases: &["ora", "openraster"],
        summary: "OpenRaster layered image ZIP archives.",
        features: &[
            "ZIP mimetype (`image/openraster`) and `stack.xml` validation",
            "Layer/stack tree with name, opacity, visibility, composite-op, position and source paths",
            "Referenced image entry presence, size and SHA-256 digests",
        ],
        notes: &[
            "Layer bitmaps are hashed, not decoded.",
            "Malformed archives fall back to binary diff.",
        ],
    },
    FormatInfo {
        name: "exr",
        category: "Images and media",
        aliases: &["exr", "openexr"],
        summary: "OpenEXR high-dynamic-range images.",
        features: &[
            "Magic/version flags including tiled, long names, multipart and deep data",
            "Bounded multipart headers with channels (pixel type, pLinear, sampling), compression, data/display windows, line order, aspect ratio, screen window and standard/custom attributes",
            "Chunk offset-table summary with entry and bounds caps",
        ],
        notes: &[
            "Header and offset-table metadata only; pixel chunks are not decoded.",
            "Malformed files fall back to binary diff.",
        ],
    },
    FormatInfo {
        name: "audio",
        category: "Images and media",
        aliases: &[
            "mp3", "flac", "ogg", "m4a", "wav", "aac", "opus", "wma", "audio",
        ],
        summary: "Audio metadata and content.",
        features: &[
            "Format, duration, bitrate, sample rate, channels and tags",
            "RMS waveform window comparison in full mode",
        ],
        notes: &["Concise caps waveform/tag detail; full shows more."],
    },
    FormatInfo {
        name: "midi",
        category: "Images and media",
        aliases: &["midi", "mid"],
        summary: "Standard MIDI files.",
        features: &[
            "Format, timing division, tracks and per-track event digests",
            "Notes, channels, programs, tempo/time-signature/key-signature changes and text events",
        ],
        notes: &["Malformed or truncated MIDI falls back to binary diff."],
    },
    FormatInfo {
        name: "video",
        category: "Images and media",
        aliases: &["mp4", "mkv", "avi", "mov", "webm", "video"],
        summary: "Video container metadata and packet-level hashes.",
        features: &["Stream metadata, duration and packet-hash comparison"],
        notes: &["Comparison is metadata/packet-level; it does not decode frames."],
    },
    FormatInfo {
        name: "font",
        category: "Images and media",
        aliases: &["ttf", "otf", "ttc", "woff", "woff2", "font"],
        summary: "TrueType/OpenType collections and web fonts.",
        features: &["Name, metrics, glyph counts and advance-width comparison"],
        notes: &["WOFF/WOFF2 are unpacked to SFNT before comparison."],
    },
    FormatInfo {
        name: "archive",
        category: "Archives and packages",
        aliases: &[
            "zip", "jar", "7z", "sevenzip", "tar", "tar.gz", "tgz", "tar.bz2", "tar.xz", "tar.zst",
            "tar.lz4", "gz", "gzip", "bz2", "bzip2", "xz", "zst", "zstd", "lz4", "lzma", "sz",
            "snappy", "cpio", "cab", "xar", "pkg", "ar",
        ],
        summary: "Recursive archive containers and single-file compression.",
        features: &[
            "Recursive entry tree and per-entry format dispatch",
            "ZIP bzip2/LZMA/zstd, TAR.gz/bz2/xz/zst/lz4, LZMA-Alone and Snappy framed, CAB MSZIP/LZX, XAR/AR/CPIO",
            "Per-entry and entry-count limits",
        ],
        notes: &["Limits: `--max-entries`, `--no-entry-limit`, `--no-limits`."],
    },
    FormatInfo {
        name: "apk",
        category: "Archives and packages",
        aliases: &["apk", "android"],
        summary: "Android APK packages.",
        features: &[
            "Recursive ZIP comparison plus binary AndroidManifest semantics",
            "Full mode DEX-to-Java decompilation and embedded .so disassembly",
            "Method-level DEX opcode semantics with lambda/anonymous-class and class-rename matching",
            "Semantic `resources.arsc` diff by package, type, config and resource ID",
            "Native function boundaries, symbols, call graph and basic-block hashes",
            "Optional `--mapping mapping.txt` restores ProGuard/R8 names",
            "Large one-sided class sets summarized by descriptor",
            "Generated R$*/synthetic DEX classes folded by default; `--include-dex-generated` / `--ignore-dex-generated` control them",
            "Panic-safe embedded native disassembly (ARM/AArch64/x86/x64/RISC-V/PowerPC) with raw-word fallback",
            "Packed/APK-shell detection with legal confirmation",
        ],
        notes: &[
            "Full DEX/native detail uses the decompilation prompt; `-y` accepts.",
            "Split opt-outs: `--no-dex-decompile`, `--no-native-disasm` (or `--no-decompile` for both).",
            "Unmapped obfuscated names are kept and marked `[obfuscated]`.",
        ],
    },
    FormatInfo {
        name: "deb",
        category: "Archives and packages",
        aliases: &["deb", "debian"],
        summary: "Debian packages.",
        features: &["ar container, control/data tar recursion and per-entry diff"],
        notes: &[],
    },
    FormatInfo {
        name: "rpm",
        category: "Archives and packages",
        aliases: &["rpm", "redhat"],
        summary: "RPM packages.",
        features: &["Metadata and gzip/xz/zstd payload comparison"],
        notes: &[],
    },
    FormatInfo {
        name: "iso",
        category: "Archives and packages",
        aliases: &["iso", "iso9660"],
        summary: "ISO9660 disc images.",
        features: &["Directory tree and file entry comparison"],
        notes: &[],
    },
    FormatInfo {
        name: "package-image",
        category: "Archives and packages",
        aliases: &["squashfs", "snap", "appimage", "flatpak", "dmg", "msix"],
        summary: "Application and disk image packages.",
        features: &[
            "SquashFS/Snap/AppImage entry trees, modes and contents",
            "Flatpak ref/commit metadata and payload hashes",
            "DMG UDIF/block-map metadata and MSIX manifest/block map",
        ],
        notes: &["Deep extraction is format-dependent; see the specific format notes."],
    },
    FormatInfo {
        name: "aab",
        category: "Archives and packages",
        aliases: &["aab", "android-app-bundle"],
        summary: "Android App Bundles.",
        features: &["Bundle protobuf, manifest and module entry comparison"],
        notes: &[],
    },
    FormatInfo {
        name: "ext4",
        category: "Archives and packages",
        aliases: &["ext4"],
        summary: "ext4 filesystem images.",
        features: &["Inode, mode, owner, xattr and file-data comparison"],
        notes: &[],
    },
    FormatInfo {
        name: "rar",
        category: "Archives and packages",
        aliases: &["rar", "rar4", "rar5"],
        summary: "RAR4/RAR5 archives (bounded header metadata and stored-entry content comparison).",
        features: &[
            "Archive main header flags and volume metadata",
            "File header names, sizes, CRC32, timestamps, attributes and split/encryption flags",
            "RAR5 extra records (BLAKE2sp hashes, extra times, versions, redirections, owners)",
            "Packed-payload SHA-256 without decompressing or spawning external tools",
            "Stored (method 0) entry content SHA-256/preview and explicit content status markers",
        ],
        notes: &[
            "No `unrar`/`7z`/`rar` process is required; compressed payload contents are not decompressed and encrypted/split entries are marked unavailable.",
            "Bounded header/extra-record/name and stored-content caps; malformed or encrypted-header archives fall back to binary diff.",
        ],
    },
    FormatInfo {
        name: "fat",
        category: "Archives and packages",
        aliases: &["fat", "fat12", "fat16", "fat32", "vfat", "ima"],
        summary: "FAT12/FAT16/FAT32 filesystem images with bounded metadata and recursive directory/payload comparison.",
        features: &[
            "Boot sector/BPB as well as volume label, serial, media and geometry",
            "FAT allocation summary (clusters, free/used/EOF/bad, links, cycle detection)",
            "Bounded root directory entries with attributes, sizes, first cluster, timestamps, digests and VFAT LFN names",
            "Recursive directory traversal with normalized paths, cycle/depth/entry caps and unsafe-path rejection",
            "Bounded file payload SHA-256, size/completeness and previews",
        ],
        notes: &[
            "Payload hashing is capped per file/total bytes and marks truncated digests.",
            "Caps cluster scans/entries/depth; malformed images fall back to binary diff.",
        ],
    },
    FormatInfo {
        name: "ntfs",
        category: "Archives and packages",
        aliases: &["ntfs"],
        summary: "NTFS filesystem images with bounded MFT, index and payload comparison.",
        features: &[
            "Boot sector/BPB: OEM, geometry, cluster size, MFT/MFTMirr location, record sizes and volume serial",
            "Bounded $MFT record parsing with FILE signature and update-sequence fixup validation",
            "$STANDARD_INFORMATION, $FILE_NAME and $DATA metadata (names, parent, flags, sizes, timestamps, resident digests)",
            "Signed non-resident $DATA runlists with sparse runs and bounded $ATTRIBUTE_LIST merging",
            "$INDEX_ROOT/$INDEX_ALLOCATION directory traversal with normalized paths and bounded file payload SHA-256",
        ],
        notes: &[
            "Traversal/payload extraction is capped (MFT records, depth, entries, per-file/total bytes) and marks truncation.",
            "Malformed records, runlists or fixups fall back to binary diff.",
        ],
    },
    FormatInfo {
        name: "hfs",
        category: "Archives and packages",
        aliases: &["hfs", "hfs+", "hfsplus", "hfsx"],
        summary: "HFS, HFS+ and HFSX filesystem images with bounded catalog and payload comparison.",
        features: &[
            "HFS+/HFSX volume header: block size/count, free blocks, timestamps, attributes, finder info and encodings",
            "Allocation/extents/catalog/attributes/startup fork extents and journal info",
            "Bounded catalog B-tree leaf traversal with reconstructed directory paths",
            "Extents-overflow resolution and bounded data/resource fork payload SHA-256",
            "decmpfs compression metadata and hash comparison",
            "HFS classic MDB fields, volume name and extents overflow/catalog extents",
        ],
        notes: &[
            "HFS+ catalog traversal and payloads are capped (nodes, entries, depth, bytes) with truncation markers; HFS classic remains metadata-only.",
            "Malformed or implausible headers are rejected so arbitrary binaries are not misdetected.",
        ],
    },
    FormatInfo {
        name: "udf",
        category: "Archives and packages",
        aliases: &["udf", "ecma-167"],
        summary: "UDF / ECMA-167 filesystem images with bounded volume, directory and payload comparison.",
        features: &[
            "Volume Recognition Sequence (BEA01/NSR02/NSR03/TEA01) and Anchor Volume Descriptor Pointer validation",
            "Primary, Partition, Logical Volume, Implementation Use, Unallocated Space and Terminating descriptors with tag identifier/checksum/location checks",
            "Volume set/volume/logical volume identifiers, logical block size, partition starts/lengths, domain and implementation IDs, timestamps",
            "Bounded recursive directory walk through FID ICBs and File Entry allocation descriptors",
            "Bounded file payload SHA-256 with normalized paths, cycle detection and unsafe-path rejection",
        ],
        notes: &[
            "Payload extraction is capped (depth, entries, chunks, per-file/total bytes) and marks truncation; indirect entries and compressed data stay summarized.",
            "Image SHA-256 prevents payload-only false equality; malformed or truncated descriptors fall back to binary diff.",
        ],
    },
    FormatInfo {
        name: "exfat",
        category: "Archives and packages",
        aliases: &["exfat"],
        summary: "exFAT filesystem images with bounded metadata, recursive directory and payload comparison.",
        features: &[
            "Boot sector/BPB validation: OEM identifier, 55AA signature, shifts, volume geometry, serial, revision and flags",
            "Bounded active-FAT allocation summary (free/used/EOF/bad/reserved, invalid links, cycle detection)",
            "Root directory entry sets: file/directory, stream extension (name length, valid data length, first cluster, flags), UTF-16LE names, attributes, timestamps, set checksums and digests",
            "Recursive directory traversal via FAT chains and NoFatChain contiguous runs with normalized paths and cycle/depth/entry caps",
            "Bounded file payload SHA-256, size/completeness and previews",
        ],
        notes: &[
            "Payload hashing is capped (per-file/total bytes) and marks truncated digests; up-case tables and allocation bitmaps are not decoded.",
            "Caps FAT/root/recursive scans; malformed boots or truncated chains are reported or fall back to binary diff.",
        ],
    },
    FormatInfo {
        name: "android-lp",
        category: "Disk images",
        aliases: &["android-lp", "lp", "super", "super.img"],
        summary: "Android dynamic partition (liblp) metadata / super images.",
        features: &[
            "Geometry at offsets 4096/8192 with magic, struct size and SHA-256 checksum validation",
            "Primary/backup metadata slots, version 1.0/1.2 headers, header/table SHA-256 checksums and descriptor offsets",
            "Partition, extent (linear/zero), group and block-device tables with entry-size, range and reference validation",
            "Checked partition extent byte ranges, bounds flags and per-slot extent summaries",
        ],
        notes: &[
            "Metadata-level parser: partition payloads are not read or mapped (payload_analysis marks metadata_only).",
            "Malformed geometry/headers/tables fall back to binary comparison.",
        ],
    },
    FormatInfo {
        name: "wim",
        category: "Disk images",
        aliases: &["wim", "esd", "swm", "esf"],
        summary: "Windows Imaging (WIM) and ESD/ESF containers.",
        features: &[
            "Header version, compression flags, chunk size, GUID, part and image counts",
            "Blob table resource entries with offsets, sizes, flags, reference counts and SHA-1 digests",
            "UTF-16 XML metadata decoding for image names, directory/file counts, sizes and Windows fields",
        ],
        notes: &[
            "WIM resource payloads (XPRESS/LZX/LZMS) are not decompressed; compressed XML is summarized but not decoded.",
            "Malformed WIM headers fall back to binary comparison.",
        ],
    },
    FormatInfo {
        name: "vhd",
        category: "Disk images",
        aliases: &["vhd", "vpc"],
        summary: "Microsoft Virtual PC / Hyper-V VHD images.",
        features: &[
            "Fixed, dynamic and differencing footer metadata with checksum validation",
            "Disk geometry, virtual/original sizes, creator, timestamp, unique ID and saved state",
            "Dynamic header, parent locator/name and bounded BAT allocation summary",
        ],
        notes: &[
            "Fixed VHDs are detected by `.vhd` extension; dynamic VHDs also by `conectix`/`cxsparse` magic.",
        ],
    },
    FormatInfo {
        name: "vhdx",
        category: "Disk images",
        aliases: &["vhdx"],
        summary: "Hyper-V VHDX virtual hard disks.",
        features: &[
            "File identifier, dual header selection and CRC-32C checksum validation",
            "Region table entries (BAT/metadata) with bounds validation",
            "Metadata table items: block size, virtual disk size, logical/physical sector size, parent locator",
            "Bounded BAT region state summary and digest",
        ],
        notes: &["Malformed or truncated VHDX regions fall back to binary comparison."],
    },
    FormatInfo {
        name: "vmdk",
        category: "Disk images",
        aliases: &["vmdk", "vmware"],
        summary: "VMware VMDK sparse extents and disk descriptors.",
        features: &[
            "Sparse header version, flags, capacity, grain size and descriptor offsets",
            "Descriptor text parsing: createType, CID/parentCID, geometry, extents and parent hints",
            "Bounded grain directory/grain table allocation summary",
        ],
        notes: &[
            "COWD/VMDK3 and descriptor-only files are supported at metadata level.",
            "External extent files are not opened; grain payloads are not decompressed.",
        ],
    },
    FormatInfo {
        name: "qcow2",
        category: "Disk images",
        aliases: &["qcow2", "qcow", "qemu"],
        summary: "QEMU QCOW2 (and QCOW) virtual disk images.",
        features: &[
            "Version 2/3 header fields, cluster geometry, virtual size and crypt method",
            "Bounded backing file name, L1 table, refcount table and snapshot parsing",
            "Incompatible/compatible/autoclear feature flags and refcount order",
        ],
        notes: &[
            "Cluster payloads are not read; huge cluster sizes never trigger cluster allocations.",
        ],
    },
    FormatInfo {
        name: "android-sparse",
        category: "Disk images",
        aliases: &["android-sparse", "sparse", "simg"],
        summary: "Android sparse system images.",
        features: &[
            "Header validation: versions, block size, block/chunk counts and image checksum",
            "Bounded RAW/FILL/DONT_CARE/CRC32 chunk table with counts and offsets",
            "Bounded expanded-image digest, fill-value histogram and optional checksum verification",
        ],
        notes: &[
            "Chunk payloads are hashed within limits and never expanded into full image memory.",
            "CRC32 chunk verification is reported as stored metadata.",
        ],
    },
    FormatInfo {
        name: "erofs",
        category: "Disk images",
        aliases: &["erofs"],
        summary: "EROFS read-only filesystem images.",
        features: &[
            "Superblock metadata: block size, root inode NID, feature flags, UUID and volume name",
            "Compact/extended root inode fields and data layout",
            "Bounded root directory extraction with entry names, NIDs and file types",
        ],
        notes: &[
            "Compressed and chunk-based root directory layouts are summarized without decoding data.",
            "Bounded directory entry/name limits report `truncated: true`.",
        ],
    },
    FormatInfo {
        name: "parquet",
        category: "Serialized data",
        aliases: &["parquet"],
        summary: "Apache Parquet columnar files.",
        features: &[
            "Schema and full row-group value comparison within configured row and expanded-byte bounds",
            "Compression codec handling",
        ],
        notes: &[],
    },
    FormatInfo {
        name: "avro",
        category: "Serialized data",
        aliases: &["avro"],
        summary: "Apache Avro containers.",
        features: &[
            "Schema-aware record comparison across all blocks within configured row and expanded-byte bounds",
        ],
        notes: &[],
    },
    FormatInfo {
        name: "orc",
        category: "Serialized data",
        aliases: &["orc"],
        summary: "Apache ORC files with bounded schema/statistics and decoded primitive column rows.",
        features: &[
            "Column schema/types, file/stripe/row-index statistics and stripe stream/encoding metadata",
            "Bounded decoding of flat primitive columns: boolean, byte/short/int/long, float/double, string/varchar/char, binary, date, timestamp and decimal",
            "PRESENT bitfields and Direct/RLEv1/RLEv2/dictionary encodings with row/byte budgets",
            "Zlib/Snappy/Zstd/LZ4 stream decompression; unsupported nested/LZO streams marked per column",
            "Payload-hash comparison retained for undecoded columns",
        ],
        notes: &[
            "Decoded rows are sampled/capped with explicit truncated markers; nested LIST/MAP/STRUCT/UNION and encrypted streams remain summarized.",
            "Malformed/truncated streams return parser errors or per-column unsupported markers.",
        ],
    },
    FormatInfo {
        name: "arrow-ipc",
        category: "Serialized data",
        aliases: &["arrow-ipc", "arrow", "ipc", "arrows"],
        summary: "Apache Arrow IPC files and streams.",
        features: &[
            "Bounded minimal FlatBuffers reader for footer, schema and message metadata",
            "Schema fields, logical types, nullability, dictionaries and custom metadata",
            "Record batch row counts, field nodes, column buffer metadata and body SHA-256 digests",
            "Bounded decoding of flat and nested columns: list/large/fixed-size list, struct, sparse/dense union, map, list view, run-end encoded, binary/utf8 view",
            "Dictionary batch payload decoding (replacement and delta) with dictionary-encoded column substitution",
            "Streaming message header parsing with end-of-stream detection",
        ],
        notes: &[
            "Nested/column decoding is capped per batch/values/string length and marks truncated/sampled; interval and compressed bodies remain summarized.",
            "Malformed FlatBuffers metadata or truncated bodies fall back to binary diff.",
        ],
    },
    FormatInfo {
        name: "hdf5",
        category: "Serialized data",
        aliases: &["hdf5", "h5", "hdf", "he5"],
        summary: "HDF5 files with bounded metadata, dataset values and group traversal.",
        features: &[
            "Superblock versions 0-3 including lookup3 checksum validation for versions 2/3",
            "Object header v1/v2 parsing with continuation chunks and cycle/size caps",
            "Root group links/link-info, compact link messages, dataspace/datatype and attribute metadata",
            "Bounded traversal of linked child object headers, old-style group B-trees/local heaps and dense fractal-heap links",
            "Bounded compact/contiguous dataset decoding and chunked dataset decoding (v1/v2 B-tree, single, implicit, fixed-array indexes)",
            "Chunk filter pipeline support for shuffle, deflate, fletcher32, snappy, zstd and lz4 with unsupported-filter markers",
        ],
        notes: &[
            "Chunk/row caps and sampling apply; unsupported filters, extensible-array indexes, filtered fractal heaps and legacy v1/v2 data layouts remain metadata-only with explicit markers.",
            "Malformed metadata falls back to binary diff.",
        ],
    },
    FormatInfo {
        name: "cbor",
        category: "Serialized data",
        aliases: &["cbor"],
        summary: "CBOR values.",
        features: &["Recursive value comparison and structured path diff"],
        notes: &[],
    },
    FormatInfo {
        name: "messagepack",
        category: "Serialized data",
        aliases: &["msgpack", "messagepack"],
        summary: "MessagePack values.",
        features: &["Recursive value comparison and structured path diff"],
        notes: &[],
    },
    FormatInfo {
        name: "protobuf",
        category: "Serialized data",
        aliases: &["protobuf", "pb", "proto"],
        summary: "Generic protobuf wire data.",
        features: &[
            "Generic field-number/value comparison",
            "Nested message and repeated-field diff",
        ],
        notes: &["Schema is inferred from wire data; use JSON for schema-aware comparison."],
    },
    FormatInfo {
        name: "numpy",
        category: "AI and model files",
        aliases: &["numpy", "npy", "npz"],
        summary: "NumPy .npy arrays and .npz archives.",
        features: &[
            "Safe NumPy header parsing (dtype, shape, Fortran order) and payload SHA-256",
            "Numeric tensor statistics (min/max/mean/std, zero and non-finite counts) with sampled marking",
            "Pairwise numeric deltas (changed values, absolute delta, relative L2, cosine similarity)",
            "NPZ archives recurse through the standard ZIP reader into .npy entries",
        ],
        notes: &[
            "Structured headers are parsed without executing Python; invalid headers fall back.",
            "Statistics cover the first 16M elements deterministically when a tensor is larger and set sampled: true.",
        ],
    },
    FormatInfo {
        name: "safetensors",
        category: "AI and model files",
        aliases: &["safetensors"],
        summary: "Hugging Face safetensors model files.",
        features: &[
            "JSON header metadata and tensor dtype/shape/offset validation",
            "Per-tensor byte length, SHA-256 digest, element count and numeric statistics",
            "Model summary (parameter/byte totals, dtype histogram, zero/non-finite counts)",
            "Pairwise numeric deltas for matching named tensors (delta, relative L2, cosine similarity)",
        ],
        notes: &[
            "Invalid offsets or truncated payloads fall back to binary diff.",
            "Statistics cover the first 16M elements deterministically when a tensor is larger and set sampled: true.",
        ],
    },
    FormatInfo {
        name: "gguf",
        category: "AI and model files",
        aliases: &["gguf"],
        summary: "GGUF model files (llama.cpp ecosystem).",
        features: &[
            "Typed metadata key/value decoding and tensor directory",
            "Per-tensor type names, dimensions, exact tensor bytes/SHA-256 and padding bytes",
            "Dequantized statistics for Q4_0/Q4_1/Q5_0/Q5_1/Q8_0 and scalar tensor types",
            "Model summary (parameter/byte totals, type histogram, zero/non-finite counts)",
            "Pairwise numeric deltas for matching tensors, including supported quantized blocks",
        ],
        notes: &[
            "Malformed metadata/tensor tables fall back to binary diff.",
            "Statistics cover the first 16M elements deterministically when a tensor is larger and set sampled: true.",
        ],
    },
    FormatInfo {
        name: "onnx",
        category: "AI and model files",
        aliases: &["onnx"],
        summary: "ONNX model protobuf files.",
        features: &[
            "Schema-aware protobuf decoding of graph nodes, inputs/outputs, opsets and initializers",
            "Tensor dtype/shape metadata plus raw/typed data digests; unknown fields preserved",
            "Graph summary (node/operator counts, initializer/parameter totals, zero/non-finite counts)",
            "Tensor statistics and pairwise numeric deltas for matching raw initializers",
        ],
        notes: &[
            "Malformed protobuf falls back to binary diff.",
            "Statistics cover the first 16M elements deterministically when a tensor is larger and set sampled: true.",
        ],
    },
    FormatInfo {
        name: "pytorch",
        category: "AI and model files",
        aliases: &["pytorch", "pt", "pth", "ckpt", "torch"],
        summary: "ZIP-based PyTorch checkpoints (.pt, .pth, .ckpt).",
        features: &[
            "Bounded ZIP directory validation with entry count/size caps and streaming SHA-256 digests",
            "No-execution bounded pickle virtual machine for protocol 0-5 metadata containers",
            "Tensor metadata extraction for _rebuild_tensor/_rebuild_tensor_v2/_rebuild_tensor_v3 and parameter wrappers (dtype, shape, stride, offset, requires_grad)",
            "Storage key mapping to archive/data/<key> or <prefix>/data/<key> entries with size/SHA-256 and archive version/byteorder metadata",
        ],
        notes: &[
            "Pickle reducers are never executed; arbitrary Python objects are reconstructed symbolically and only tensors/storage persistent IDs are interpreted.",
            "Non-ZIP/legacy torch streams, malformed archives and out-of-band pickle buffers fall back to binary diff.",
            "Tensor payload values are hashed, not decoded into numeric statistics.",
        ],
    },
    FormatInfo {
        name: "tflite",
        category: "AI and model files",
        aliases: &["tflite", "tensorflow-lite", "tfl3"],
        summary: "TensorFlow Lite FlatBuffers models.",
        features: &[
            "Bounded checked FlatBuffers reader with vtable/table/vector/string validation",
            "Model version, description, operator codes and subgraph inputs/outputs/operators/tensors",
            "Tensor names, shapes, types, buffer indices, is_variable and quantization parameters",
            "Buffer byte lengths and SHA-256 digests hashed in place without copying payloads",
            "Metadata and signature definition summaries",
        ],
        notes: &[
            "Detected by the TFL3 file identifier at offset 4 (and .tflite extension fallback); models are binary FlatBuffers, not ZIP archives.",
            "Malformed offsets/vectors/strings fall back to binary diff.",
        ],
    },
    FormatInfo {
        name: "glb",
        category: "3D models",
        aliases: &["glb", "gltf-binary"],
        summary: "glTF Binary 2.0 (.glb) 3D scene and asset containers.",
        features: &[
            "Bounded GLB v2 header/chunk validation (JSON first, optional second BIN chunk, 4-byte alignment, space/NUL padding, spec-compliant unknown-chunk recording)",
            "Semantic glTF JSON diff preserving scenes, nodes, meshes, materials, accessors, bufferViews, buffers, textures, images, samplers, animations, skins, cameras, extensions and extras",
            "Derived scene/node hierarchy and transforms, mesh primitive attributes/materials/modes/value counts and animation channel/sampler counts",
            "Accessor and bufferView validation (componentType, type, count, byteOffset/byteStride alignment and bounds)",
            "BIN chunk, bufferView slice and embedded data URI SHA-256 digests with explicit truncation markers",
            "Unknown chunks after JSON/BIN are ignored for glTF parsing but recorded with type code, size and bounded SHA-256 digest",
        ],
        notes: &[
            "Hashing is bounded per resource (16 MiB) and in total (64 MiB), marking truncated digests; external URIs are recorded but not fetched.",
            "Unknown chunk types are ignored per glTF 2.0 and still diffed through recorded payload digests; unknown chunks before JSON and BIN chunks outside the second slot are rejected.",
            "Text `.gltf` JSON files remain JSON structured comparisons; malformed GLB containers fall back to binary diff.",
        ],
    },
    FormatInfo {
        name: "flatbuffers",
        category: "Serialized data",
        aliases: &["flatbuffers", "fbs", "fb", "flatbuffer"],
        summary: "FlatBuffers schema (.fbs) and generic binary (.fb/.flatbuffer) files.",
        features: &[
            "Bounded schema text parser for namespace, include, attribute, enum, union, struct and table declarations",
            "Field types, vectors, fixed arrays, defaults, attributes, root_type, file_identifier and file_extension in deterministic structured output",
            "Generic binary structural validation: root offset, vtable/table size bounds, optional printable file_identifier, bounded table probe depth and whole-buffer SHA-256",
        ],
        notes: &[
            "Arbitrary FlatBuffers binaries have no magic number; detection uses .fb/.flatbuffer extensions while TFL3 stays TFLite.",
            "Generic binary validation is structural only (schema_decoded: false) and does not claim schema-aware field decoding.",
            "Malformed schemas/binaries fall back to binary diff.",
        ],
    },
    FormatInfo {
        name: "dicom",
        category: "Scientific and imaging data",
        aliases: &["dicom", "dcm"],
        summary: "DICOM Part 10 and raw medical image datasets.",
        features: &[
            "Part 10 preamble/DICM detection plus structurally validated raw dataset fallback",
            "Explicit VR little/big endian and implicit VR little endian transfer syntaxes",
            "Bounded sequence/item traversal for defined and undefined lengths with delimiters",
            "Key patient/study/series/image metadata extraction with bounded tag digest",
            "Pixel data length/SHA-256 plus bounded 8/16-bit uncompressed statistics and histogram",
        ],
        notes: &[
            "Deflated explicit VR and compressed pixel payload decoding are not performed.",
            "Malformed lengths, truncated data and excessive nesting fall back to binary diff.",
        ],
    },
    FormatInfo {
        name: "fits",
        category: "Scientific and imaging data",
        aliases: &["fits", "fit", "fts"],
        summary: "FITS astronomy image and table files.",
        features: &[
            "2880-byte header blocks with 80-character keyword cards, strings, logicals, numbers, complex and CONTINUE",
            "Sequential multi-HDU traversal with primary, image, binary table and ASCII table classification",
            "Checked BITPIX/NAXIS/NAXISn/PCOUNT/GCOUNT data sizing and EXTEND/EXTNAME/EXTVER metadata",
            "Direct data slice SHA-256 and bounded primitive image statistics with sampled marker",
        ],
        notes: &[
            "Table rows and compressed FITS tiles are not decoded; data bytes are hashed.",
            "Truncated headers/data and malformed cards fall back to binary diff.",
        ],
    },
    FormatInfo {
        name: "matlab",
        category: "Scientific and imaging data",
        aliases: &["matlab", "mat"],
        summary: "MATLAB .mat files (Level 4, Level 5 and v7.3 HDF5).",
        features: &[
            "Level 5 header/endianness and miMATRIX/miCOMPRESSED elements with bounded zlib decompression",
            "Numeric, logical, char, struct, cell and sparse class parsing with bounded recursion and inline values",
            "Data SHA-256 and numeric statistics for large arrays with values-omitted/sampled markers",
            "Level 4 basic matrix parsing and Level 7.3 MATLAB user block plus HDF5 metadata reuse",
        ],
        notes: &[
            "Compressed streams are capped and deep/oversized containers are rejected safely.",
            "Malformed or unsupported MAT files fall back to binary diff.",
        ],
    },
    FormatInfo {
        name: "java-class",
        category: "Other formats",
        aliases: &["class", "java-class", "jvm"],
        summary: "Java class files.",
        features: &[
            "Fields, methods and bytecode semantic comparison",
            "Constant pool and strict modified UTF-8 validation",
            "Runtime visible/invisible annotations, parameter/type annotations and annotation defaults",
            "Module, ModulePackages, ModuleMainClass and MethodParameters attributes",
            "Bounded annotation/type-path/module caps with deterministic digests",
        ],
        notes: &[
            "Annotation digests and summaries cover standard JVMS target-info forms; exotic custom attribute payloads remain hashed.",
        ],
    },
    FormatInfo {
        name: "wasm",
        category: "Other formats",
        aliases: &["wasm", "webassembly"],
        summary: "WebAssembly modules.",
        features: &["Types, imports, exports and code-section comparison"],
        notes: &[],
    },
    FormatInfo {
        name: "pyc",
        category: "Other formats",
        aliases: &["pyc", "pyo", "python-bytecode"],
        summary: "Python .pyc bytecode files (2.7 through 3.14).",
        features: &[
            "Magic/version detection, timestamp and PEP 552 hash-based headers",
            "Bounded marshal decoding with reference/flag handling and constants digests",
            "Code filename/name/qualname, argument flags, locals, line/exception table summaries and nested code objects",
        ],
        notes: &["Malformed or unsupported bytecode falls back to binary comparison."],
    },
    FormatInfo {
        name: "lua-bytecode",
        category: "Other formats",
        aliases: &["luac", "lua-bytecode", "lua-bytecode-file"],
        summary: "Lua 5.1–5.4 precompiled bytecode (.luac).",
        features: &[
            "Header version/format/endianness/int/float/size validation",
            "Bounded prototypes with code digests, decoded instruction summaries and constants",
            "Upvalues, nested prototypes and capped debug line/locals/upvalues metadata",
        ],
        notes: &["Malformed or truncated chunks fall back to binary comparison."],
    },
    FormatInfo {
        name: "dotnet-metadata",
        category: "Other formats",
        aliases: &[
            "dotnet",
            "dotnet-metadata",
            "cil",
            "net-assembly",
            "netmodule",
            "winmd",
        ],
        summary: ".NET PE/COFF CLI metadata assemblies.",
        features: &[
            "PE/CLI header, BSJB metadata root and stream heap validation",
            "Module, TypeRef/TypeDef, Field, MethodDef, Param, MemberRef and Assembly/AssemblyRef tables",
            "Decoded field/method signatures, public key tokens, custom-attribute summaries and per-table digests",
        ],
        notes: &[
            "Native PE files without a CLI header remain generic executables.",
            "Malformed metadata falls back to binary comparison.",
        ],
    },
    FormatInfo {
        name: "pdb",
        category: "Other formats",
        aliases: &["pdb", "msf", "program-database"],
        summary: "Microsoft Program Database (.pdb) MSF containers.",
        features: &[
            "Bounded MSF 7.00 superblock, free page map, block map pages and stream directory with checked block reads",
            "Per-stream names, sizes, block counts and SHA-256 digests plus PDB info header, GUID, age and named stream map",
            "DBI header, substream sizes, optional debug header, module/object names, source files and section contributions",
            "TPI/IPI headers with type index ranges, record counts/kind histograms and record digests; bounded CodeView type record decoding (modifier/pointer/procedure/class/union/enum/array/fieldlist/methodlist/ID records)",
            "MSF 2.00 container/stream directory summary with bounded payload summaries",
        ],
        notes: &[
            "Unsupported CodeView record kinds remain counted/hashed; module symbol records are not semantically decoded.",
            "MSF 2.00 legacy streams are summarized by size/digest and bounded payload summary, not fully decoded.",
            "Malformed or truncated PDB/MSF files fall back to binary diff.",
        ],
    },
    FormatInfo {
        name: "dex",
        category: "Other formats",
        aliases: &["dex", "dalvik"],
        summary: "Dalvik executable files.",
        features: &[
            "Method-level opcode diff with normalized registers, branches and pool refs",
            "Stable synthetic/lambda matching by invokedynamic structure and ordinal",
            "Anonymous-class keys from enclosing method plus new-instance ordinal",
            "Structural class-rename matching by members and method signatures",
            "Optional `--mapping mapping.txt` restores ProGuard/R8 names",
            "Optional Java source decompilation in full mode",
        ],
        notes: &[
            "Unmapped obfuscated names are kept and marked `[obfuscated]`.",
            "Generated R$*/synthetic classes are folded by default; use `--include-dex-generated` or `--ignore-dex-generated`.",
        ],
    },
    FormatInfo {
        name: "git-index",
        category: "Other formats",
        aliases: &["git-index", "git-index-file"],
        summary: "Git index (DIRC) files.",
        features: &["Path, mode, stage, SHA and stat comparison"],
        notes: &[],
    },
    FormatInfo {
        name: "certificate",
        category: "Other formats",
        aliases: &["certificate", "x509", "pem", "crt", "cer", "der"],
        summary: "X.509 certificates in PEM or DER form.",
        features: &[
            "Serial, signature algorithm, issuer/subject DN, validity and public key metadata",
            "Extension OIDs, critical flags and value digests; full certificate SHA-256",
        ],
        notes: &["PEM chains compare as an ordered certificate array; malformed input falls back."],
    },
    FormatInfo {
        name: "regf",
        category: "Other formats",
        aliases: &["regf", "hive", "registry-hive"],
        summary: "Windows Registry hive files (REGF).",
        features: &[
            "Base-block sequence/version/timestamp/file-name/checksum validation",
            "hive-bin and cell bounds checks with iterative key-tree traversal",
            "NK/VK/SK records, full key paths, typed values (string/multi-sz/dword/qword/binary SHA-256)",
            "Big-data (`db`) cell reassembly with segment/checksum/size validation",
            "Transaction-log and backup-hive metadata roles with bounded metadata-only fallback",
            "Depth, key, value and byte caps with cycle detection",
        ],
        notes: &[
            "Text `.reg` exports remain plain text; `.hiv` files with non-REGF content fall back safely.",
            "Big-data segment decoding is capped; transaction logs with missing/truncated bins are metadata-only.",
        ],
    },
    FormatInfo {
        name: "lnk",
        category: "Other formats",
        aliases: &["lnk", "shell-link", "shortcut"],
        summary: "Windows Shell Link (.lnk) shortcut files.",
        features: &[
            "ShellLinkHeader flags, attributes, FILETIME timestamps, icon, show command and hotkey",
            "LinkTargetIDList item classification and extended file/volume/network item bodies",
            "LinkInfo volume/network/local/UNC paths",
            "StringData (Unicode/ANSI) and bounded ExtraData block summaries (Tracker/Console/Environment/Shim/KnownFolder/PropertyStore/etc.)",
            "Bounded serialized PropertyStore decoding with typed VT_* values, vectors, arrays and raw fallbacks",
        ],
        notes: &[
            "Requires the `.lnk` extension with a valid header size/CLSID; malformed input falls back to binary.",
            "Exotic shell/property types fall back to bounded previews/hashes; property-store decode errors are reported inline.",
        ],
    },
    FormatInfo {
        name: "evtx",
        category: "Other formats",
        aliases: &["evtx", "event-log", "winevt"],
        summary: "Windows XML Event Log (EVTX) files.",
        features: &[
            "File header, chunk headers, record counts and CRC-32 checks",
            "Bounded BinXML template/substitution decoding for event fields",
            "Recursive nested BinXML substitutions with depth/token/node caps",
            "Provider, EventID, Level, Task, Opcode, Keywords, TimeCreated, Computer, Channel, EventData and UserData extraction",
            "XML namespace declarations/prefix mappings and structured array substitutions",
            "Per-event record id, FILETIME and BinXML SHA-256 digest with chunk/record caps",
        ],
        notes: &[
            "Rendered nested XML and structured arrays are bounded and marked truncated when capped; message/provider metadata rendering is not performed.",
            "Malformed or truncated structural input falls back to binary comparison.",
        ],
    },
    FormatInfo {
        name: "ssh-key",
        category: "Other formats",
        aliases: &["pub", "openssh", "ssh-key"],
        summary: "OpenSSH public keys and certificates.",
        features: &[
            "Key type, comment and field comparison",
            "RSA/DSA/ECDSA/Ed25519/sk-* keys with strict canonical wire validation",
            "Certificate fields, option validation, ECDSA/SK signature parts and security-key/WebAuthn attributes",
            "Option-prefixed authorized_keys detection with full key-blob validation",
        ],
        notes: &["Encrypted private key files and opaque unknown key types are not decoded."],
    },
    FormatInfo {
        name: "executable",
        category: "Other formats",
        aliases: &[
            "exe",
            "dll",
            "so",
            "dylib",
            "elf",
            "mach-o",
            "coff",
            "executable",
        ],
        summary: "Native executables and shared libraries.",
        features: &[
            "Architecture, entry point, section digest, symbols and imports",
            "Symbols include their architecture (RISC-V/PowerPC/PowerPC64 included)",
            "Fat Mach-O slices",
            "Full mode normalized disassembly via embedded pure-Rust decoders for x86/x64, ARM/AArch64 (little/big endian), RISC-V and PowerPC/PowerPC64",
            "ARM/Thumb mapping-symbol mode inference and bounded section instruction caps",
            "Expanded RISC-V/PowerPC floating-point, vector and 64-bit rotate coverage",
            "Bounded panic-safe decoders with endian-aware raw `.hword`/`.word` fallback",
            "Packed-application detection and legal confirmation",
        ],
        notes: &[
            "Optional `--objdump` override; `-y` accepts decompilation prompts.",
            "Embedded RISC-V/PowerPC decoders cover common integer/control-flow and added FP/vector subsets; unsupported encodings fall back to raw words.",
        ],
    },
    FormatInfo {
        name: "binary",
        category: "Other formats",
        aliases: &["bin", "dat", "binary", "unknown"],
        summary: "Any unrecognized byte stream.",
        features: &[
            "Hex rows, differing-byte count and first difference offset",
            "Streaming summary for large files",
        ],
        notes: &["Unknown formats never fail; they fall back to this comparator."],
    },
    FormatInfo {
        name: "directory",
        category: "Other formats",
        aliases: &["dir", "folder", "directory"],
        summary: "Local directory trees.",
        features: &[
            "Recursive file table and per-file dispatch",
            "Exclude globs, entry limits and parallel comparison",
        ],
        notes: &["Symbolic links are not followed."],
    },
    FormatInfo {
        name: "git-history",
        category: "Inputs",
        aliases: &["git", "repo", "repository", "git-history"],
        summary: "Git repository histories.",
        features: &[
            "Refs, HEAD, commit count and commit metadata comparison",
            "Bare-mirror clone with partial-clone fallback",
        ],
        notes: &["Use `--git-history`; two .git URLs enable it automatically."],
    },
    FormatInfo {
        name: "linked-input",
        category: "Inputs",
        aliases: &["link", "url", "http", "https", "linked"],
        summary: "HTTP(S) file links downloaded before comparison.",
        features: &[
            "aria2-backed download with built-in HTTP fallback",
            "100 MiB confirmation guard and `-y`",
            "Automatic Kaspersky scan of linked inputs",
        ],
        notes: &["Limits: `--download-timeout`, `--no-security-scan`."],
    },
    FormatInfo {
        name: "remote-input",
        category: "Inputs",
        aliases: &["webdav", "webdavs", "sftp", "smb", "remote"],
        summary: "WebDAV, SFTP and SMB remote inputs.",
        features: &[
            "File and recursive directory download",
            "URL/CLI credentials and SFTP known_hosts verification",
        ],
        notes: &["`--sync` is not supported for remote inputs."],
    },
];

pub fn print(format: Option<&str>) -> Result<()> {
    println!("DiffEverything {TOOL_VERSION}");
    let query = format.map(str::trim).filter(|value| !value.is_empty());
    match query {
        None | Some("all") | Some("list") => print_all(),
        Some("categories") | Some("category") => print_categories(),
        Some(name) if name.starts_with("search:") || name.starts_with("find:") => {
            let term = name
                .split_once(':')
                .map(|(_, term)| term.trim())
                .unwrap_or("");
            if term.is_empty() {
                anyhow::bail!("usage: --support search:<term>");
            }
            if !print_search(term) {
                anyhow::bail!(
                    "no formats matched `{term}`; run `diff-everything --support` to list supported formats"
                );
            }
        }
        Some(name) if name.starts_with("category:") => {
            let term = name
                .split_once(':')
                .map(|(_, term)| term.trim())
                .unwrap_or("");
            let Some(category) = find_category(term) else {
                anyhow::bail!(
                    "unknown category `{term}`; run `diff-everything --support categories`"
                );
            };
            print_category(category);
        }
        Some(name) => {
            if let Some(info) = find_exact(name) {
                print_one(info);
            } else if let Some(category) = find_category(name) {
                print_category(category);
            } else {
                anyhow::bail!(
                    "unknown format `{name}`; run `diff-everything --support` to list supported formats"
                );
            }
        }
    }
    Ok(())
}

fn normalized(text: &str) -> String {
    text.trim()
        .trim_start_matches('.')
        .to_ascii_lowercase()
        .replace(['-', '_'], " ")
}

fn clip_text(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut clipped: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    clipped.push('\u{2026}');
    clipped
}

fn find_exact(name: &str) -> Option<&'static FormatInfo> {
    let query = name.trim().trim_start_matches('.').to_ascii_lowercase();
    FORMATS
        .iter()
        .find(|info| info.name == query || info.aliases.contains(&query.as_str()))
}

fn categories() -> Vec<&'static str> {
    let mut categories = Vec::new();
    for info in FORMATS {
        if !categories.contains(&info.category) {
            categories.push(info.category);
        }
    }
    categories
}

fn find_category(query: &str) -> Option<&'static str> {
    let query = normalized(query);
    if query.is_empty() {
        return None;
    }
    categories().into_iter().find(|category| {
        let category = normalized(category);
        category == query || category.starts_with(&query) || category.contains(&query)
    })
}

fn print_wrapped(prefix: &str, continuation: &str, text: &str, width: usize) {
    let width = width.max(prefix.len() + 16);
    let mut line = String::new();
    let mut current_prefix = prefix;
    for word in text.split_whitespace() {
        let extra = usize::from(!line.is_empty());
        if !line.is_empty() && current_prefix.len() + line.len() + extra + word.len() > width {
            println!("{current_prefix}{line}");
            line.clear();
            current_prefix = continuation;
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    if !line.is_empty() {
        println!("{current_prefix}{line}");
    }
}

fn print_all() {
    let categories = categories();
    let alias_count = FORMATS.iter().map(|info| info.aliases.len()).sum::<usize>();
    println!("\nSupported formats\n");
    println!(
        "{} format families, {} aliases, {} categories",
        FORMATS.len(),
        alias_count,
        categories.len()
    );
    println!("  Inspect one format:  diff-everything --support <format|alias>");
    println!("  Search all fields:   diff-everything --support search:<term>");
    println!("  Browse a category:   diff-everything --support categories\n");
    for category in categories {
        let formats: Vec<&FormatInfo> = FORMATS
            .iter()
            .filter(|info| info.category == category)
            .collect();
        println!("{category} ({} format(s))", formats.len());
        println!("{}", "-".repeat((category.len() + 13).min(72)));
        for info in formats {
            println!("  {:<22} {}", info.name, info.summary);
            print_wrapped(
                "      aliases: ",
                "               ",
                &info.aliases.join(", "),
                98,
            );
        }
        println!();
    }
    println!(
        "Run `diff-everything --support <format|alias>` for capabilities, limits, related options and examples."
    );
}

fn print_categories() {
    println!("\nSupported categories\n");
    for category in categories() {
        let count = FORMATS
            .iter()
            .filter(|info| info.category == category)
            .count();
        println!("  {category} ({count})");
    }
    println!(
        "\nUse `diff-everything --support category:<name>` or `--support <category>` to list a category."
    );
}

fn print_category(category: &str) {
    let formats: Vec<&FormatInfo> = FORMATS
        .iter()
        .filter(|info| info.category == category)
        .collect();
    println!("\n{category} ({} format(s))\n", formats.len());
    for info in formats {
        println!("  {:<22} {}", info.name, info.summary);
        print_wrapped(
            "      aliases: ",
            "               ",
            &info.aliases.join(", "),
            92,
        );
    }
    println!("\nRun `diff-everything --support <format|alias>` for detailed capabilities.");
}

fn search_match(info: &FormatInfo, query: &str) -> Vec<String> {
    let needle = query.to_ascii_lowercase();
    let mut matches = Vec::new();
    if info.name.to_ascii_lowercase().contains(&needle) {
        matches.push("name".to_string());
    }
    if info
        .aliases
        .iter()
        .any(|alias| alias.to_ascii_lowercase().contains(&needle))
    {
        let aliases: Vec<&str> = info
            .aliases
            .iter()
            .copied()
            .filter(|alias| alias.to_ascii_lowercase().contains(&needle))
            .collect();
        matches.push(format!("alias: {}", aliases.join(", ")));
    }
    if info.category.to_ascii_lowercase().contains(&needle) {
        matches.push(format!("category: {}", info.category));
    }
    if info.summary.to_ascii_lowercase().contains(&needle) {
        matches.push(format!("summary: {}", info.summary));
    }
    for feature in info.features {
        if feature.to_ascii_lowercase().contains(&needle) {
            matches.push(format!("capability: {feature}"));
            if matches.len() >= 5 {
                break;
            }
        }
    }
    if matches.len() < 5 {
        for note in info.notes {
            if note.to_ascii_lowercase().contains(&needle) {
                matches.push(format!("note: {note}"));
                if matches.len() >= 5 {
                    break;
                }
            }
        }
    }
    matches
}

fn print_search(term: &str) -> bool {
    let hits: Vec<(&FormatInfo, Vec<String>)> = FORMATS
        .iter()
        .filter_map(|info| {
            let matches = search_match(info, term);
            (!matches.is_empty()).then_some((info, matches))
        })
        .collect();
    if hits.is_empty() {
        return false;
    }
    println!("\nSearch results for `{term}` ({} match(es))\n", hits.len());
    for (info, matches) in hits {
        println!("{} [{}]", info.name.to_uppercase(), info.category);
        print_wrapped("  ", "  ", info.summary, 92);
        let matched = matches
            .iter()
            .take(3)
            .map(|detail| clip_text(detail, 140))
            .collect::<Vec<_>>()
            .join("; ");
        print_wrapped("  matched: ", "           ", &matched, 92);
        print_wrapped("  aliases: ", "           ", &info.aliases.join(", "), 92);
    }
    println!("\nRun `diff-everything --support <format|alias>` for detailed capabilities.");
    true
}

fn category_options(category: &str) -> &'static [&'static str] {
    match category {
        "Text and code" => &[
            "--mode",
            "--ignore-comments",
            "--ignore-whitespace",
            "--ignore-case",
            "--detail",
            "--format",
        ],
        "Structured data" => &["--detail", "--format", "--max-rows", "--no-limits"],
        "Tables and spreadsheets" => &[
            "--detail",
            "--format",
            "--key",
            "--ignore-columns",
            "--numeric-tolerance",
            "--compare-formulas",
            "--max-table-rows",
            "--max-workbook-cells",
            "--no-limits",
        ],
        "Documents and mail" => &[
            "--detail",
            "--format",
            "--max-entries",
            "--no-entry-limit",
            "--pdf-visual",
            "--pdf-output-dir",
            "--ocr",
            "--no-limits",
        ],
        "Images and media" => &[
            "--detail",
            "--format",
            "--image-threshold",
            "--image-heatmap",
            "--image-side-by-side",
            "--ocr",
            "--pdf-visual",
        ],
        "Archives and packages" => &[
            "--detail",
            "--format",
            "--max-entries",
            "--no-entry-limit",
            "--max-depth",
            "--max-expanded-bytes",
            "--no-limits",
        ],
        "Disk images" => &[
            "--detail",
            "--format",
            "--max-entries",
            "--max-depth",
            "--max-expanded-bytes",
            "--no-limits",
        ],
        "AI and model files" | "3D models" | "Scientific and imaging data" => &[
            "--detail",
            "--format",
            "--max-rows",
            "--max-expanded-bytes",
            "--no-limits",
        ],
        "Inputs" => &[
            "--download-timeout",
            "--aria2",
            "--no-security-scan",
            "--git-history",
        ],
        _ => &["--detail", "--format", "--max-entries", "--no-limits"],
    }
}

fn related_options(info: &FormatInfo) -> Vec<String> {
    let mut options: Vec<String> = category_options(info.category)
        .iter()
        .map(|option| (*option).to_string())
        .collect();
    let mut add_from = |text: &str| {
        let mut rest = text;
        while let Some(start) = rest.find('`') {
            let after = &rest[start + 1..];
            let Some(end) = after.find('`') else {
                break;
            };
            let token = &after[..end];
            let option = token.split_whitespace().next().unwrap_or("");
            if option.starts_with("--") || option == "-y" {
                let owns = options.iter().any(|existing| existing == option);
                if !owns {
                    options.push(option.to_string());
                }
            }
            rest = &after[end + 1..];
        }
    };
    add_from(info.summary);
    for feature in info.features {
        add_from(feature);
    }
    for note in info.notes {
        add_from(note);
    }
    options
}

fn example_extension(info: &FormatInfo) -> &'static str {
    match info.name {
        "text" => "txt",
        "code" => "rs",
        "structured" => "json",
        "notebook" => "ipynb",
        "workbook" => "xlsx",
        "office" => "docx",
        "image" => "png",
        "audio" => "wav",
        "video" => "mp4",
        "font" => "ttf",
        "archive" => "zip",
        "binary" => "bin",
        "executable" => "exe",
        "directory" => "dir",
        "git-history" => "git",
        "linked-input" => "zip",
        "remote-input" => "zip",
        "package-image" => "deb",
        "markdown" => "md",
        "subtitle" => "srt",
        "certificate" => "pem",
        "ssh-key" => "pub",
        "java-class" => "class",
        "dotnet-metadata" => "dll",
        "redis-rdb" => "rdb",
        "berkeley-db" => "db",
        "rocksdb-sstable" => "sst",
        "matlab" => "mat",
        "dicom" => "dcm",
        "arrow-ipc" => "arrow",
        "messagepack" => "msgpack",
        "flatbuffers" => "bin",
        "pytorch" => "pt",
        "numpy" => "npy",
        "protobuf" => "pb",
        "lua-bytecode" => "luac",
        "git-index" => "index",
        "regf" => "reg",
        _ if info.name.len() <= 8 && info.name.bytes().all(|byte| byte.is_ascii_alphanumeric()) => {
            info.name
        }
        _ => info
            .aliases
            .iter()
            .find(|alias| {
                **alias != info.name
                    && alias.len() <= 8
                    && alias.bytes().all(|byte| byte.is_ascii_alphanumeric())
            })
            .or_else(|| {
                info.aliases
                    .iter()
                    .find(|alias| alias.bytes().all(|byte| byte.is_ascii_alphanumeric()))
            })
            .copied()
            .unwrap_or(info.name),
    }
}

fn example_command(info: &FormatInfo) -> String {
    match info.name {
        "directory" => "diff-everything left/ right/ --detail full".to_string(),
        "git-history" => "diff-everything repo-a repo-b --git-history --detail full".to_string(),
        "linked-input" => "diff-everything https://host/old.zip https://host/new.zip".to_string(),
        "remote-input" => "diff-everything webdav://host/left webdav://host/right".to_string(),
        _ => {
            let extension = example_extension(info);
            format!("diff-everything old.{extension} new.{extension} --detail full")
        }
    }
}

fn print_one(info: &FormatInfo) {
    println!("\n{} [{}]", info.name.to_uppercase(), info.category);
    println!(
        "{}",
        "=".repeat((info.name.len() + info.category.len() + 3).max(24))
    );
    println!("\nSummary");
    print_wrapped("  ", "  ", info.summary, 92);
    println!("\nNames / aliases");
    print_wrapped("  ", "  ", &info.aliases.join(", "), 92);
    println!("\nDiff capabilities ({})", info.features.len());
    for (index, feature) in info.features.iter().enumerate() {
        let prefix = format!("  {:>2}. ", index + 1);
        let continuation = " ".repeat(prefix.len());
        print_wrapped(&prefix, &continuation, feature, 92);
    }
    if !info.notes.is_empty() {
        println!("\nLimits and notes ({})", info.notes.len());
        for note in info.notes {
            print_wrapped("  - ", "    ", note, 92);
        }
    }
    let options = related_options(info);
    if !options.is_empty() {
        println!("\nRelated options");
        let line = options.join(", ");
        print_wrapped("  ", "  ", &line, 92);
    }
    println!("\nExample");
    println!("  {}", example_command(info));
    let related: Vec<&str> = FORMATS
        .iter()
        .filter(|other| other.category == info.category && other.name != info.name)
        .map(|other| other.name)
        .collect();
    if !related.is_empty() {
        println!("\nRelated formats ({})", info.category);
        print_wrapped("  ", "  ", &related.join(", "), 92);
    }
    println!("\nDetail: concise caps units; full keeps the complete comparison.");
}

#[cfg(test)]
#[path = "../tests/unit/support.rs"]
mod tests;
