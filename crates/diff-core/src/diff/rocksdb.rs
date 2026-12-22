//! Bounded parser for RocksDB block-based SSTable files (`.sst` / `.ldb`,
//! including legacy 48-byte footers shared with LevelDB `.ldb` files).
//!
//! Scope: table magic/footer validation (legacy 48-byte and 53-byte v1-v8
//! footers), metaindex/properties/range-deletion/index/data block traversal,
//! prefix-compressed block entries, block trailers with CRC32C verification
//! when available, optional index value delta encoding, two-level indexes,
//! compression codecs (none, Snappy, zlib/deflate, bzip2, LZ4/LZ4HC, zstd),
//! properties block key/value summaries and bounded logical key/value
//! summaries. Unsupported formats, compression types or corrupt structures
//! return an error so the engine can fall back to binary comparison.

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::io::Read;

const BLOCK_BASED_MAGIC: u64 = 0x88e2_41b7_85f4_cff7;
const LEGACY_BLOCK_BASED_MAGIC: u64 = 0xdb47_7524_8b80_fb57;
const EXTENDED_MAGIC: [u8; 4] = [0x3e, 0x00, 0x7a, 0x00];
const BLOCK_TRAILER_SIZE: u64 = 5;
const LEGACY_FOOTER_SIZE: usize = 48;
const NEW_FOOTER_SIZE: usize = 53;
const MAX_FORMAT_VERSION: u32 = 8;

const MAX_BLOCKS: usize = 100_000;
const MAX_META_ENTRIES: usize = 4_096;
const MAX_PROPERTIES: usize = 4_096;
const MAX_ENTRIES: usize = 100_000;
const MAX_INDEX_ENTRIES: usize = 100_000;
const MAX_INDEX_BLOCKS: usize = 4_096;
const MAX_RANGE_DELETIONS: usize = 10_000;
const MAX_RESTARTS_PER_BLOCK: usize = 1_000_000;
const MAX_KEY_BYTES: usize = 1024 * 1024;
const MAX_VALUE_BYTES: usize = 8 * 1024 * 1024;
const MAX_TOTAL_VALUE_BYTES: usize = 64 * 1024 * 1024;
const MAX_PROPERTY_KEY_BYTES: usize = 1024;
const MAX_PROPERTY_VALUE_BYTES: usize = 1024 * 1024;
const MAX_BLOCK_UNCOMPRESSED: usize = 64 * 1024 * 1024;
const MAX_TOTAL_DECOMPRESSED: usize = 128 * 1024 * 1024;
const MAX_PHYSICAL_BLOCKS: usize = 4_096;
const MAX_PREVIEW_CHARS: usize = 96;

const NUMERIC_PROPERTY_KEYS: &[&str] = &[
    "rocksdb.original.file.number",
    "rocksdb.data.size",
    "rocksdb.index.size",
    "rocksdb.index.partitions",
    "rocksdb.top-level.index.size",
    "rocksdb.index.key.is.user.key",
    "rocksdb.index.value.is.delta.encoded",
    "rocksdb.filter.size",
    "rocksdb.raw.key.size",
    "rocksdb.raw.value.size",
    "rocksdb.num.data.blocks",
    "rocksdb.num.entries",
    "rocksdb.num.filter_entries",
    "rocksdb.deleted.keys",
    "rocksdb.merge.operands",
    "rocksdb.num.range-deletions",
    "rocksdb.format.version",
    "rocksdb.fixed.key.length",
    "rocksdb.column.family.id",
    "rocksdb.creation.time",
    "rocksdb.oldest.key.time",
    "rocksdb.file.creation.time",
    "rocksdb.sample_for_compression.slow.data.size",
    "rocksdb.sample_for_compression.fast.data.size",
    "rocksdb.tail.start.offset",
    "rocksdb.user.defined.timestamps.persisted",
    "rocksdb.block.based.table.whole.key.filtering",
    "rocksdb.block.based.table.prefix.filtering",
];

const CRC32C_TABLE: [u32; 256] = make_crc32c_table();

const fn make_crc32c_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut index = 0usize;
    while index < 256 {
        let mut crc = index as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0x82f6_3b78
            } else {
                crc >> 1
            };
            bit += 1;
        }
        table[index] = crc;
        index += 1;
    }
    table
}

fn crc32c_extend(init: u32, data: &[u8]) -> u32 {
    let mut crc = !init;
    for &byte in data {
        let index = ((crc ^ u32::from(byte)) & 0xff) as usize;
        let table_value = CRC32C_TABLE.get(index).copied().unwrap_or(0);
        crc = (crc >> 8) ^ table_value;
    }
    !crc
}

fn mask_crc32c(crc: u32) -> u32 {
    crc.rotate_right(15).wrapping_add(0xa282_ead8)
}

fn masked_crc32c(data: &[u8]) -> u32 {
    mask_crc32c(crc32c_extend(0, data))
}

fn masked_crc32c_with_last_byte(data: &[u8], last_byte: u8) -> u32 {
    let crc = crc32c_extend(0, data);
    let crc = crc32c_extend(crc, &[last_byte]);
    mask_crc32c(crc)
}

fn checksum_modifier(base_context_checksum: u32, offset: u64) -> u32 {
    if base_context_checksum == 0 {
        return 0;
    }
    let lower = offset as u32;
    let upper = (offset >> 32) as u32;
    base_context_checksum ^ lower.wrapping_add(upper)
}

/// Detection helper: the last 8 bytes hold a block-based SSTable magic.
pub(crate) fn is_sstable_tail(bytes: &[u8]) -> bool {
    let len = bytes.len();
    if len < 8 {
        return false;
    }
    let Some(tail) = bytes.get(len - 8..) else {
        return false;
    };
    let Ok(magic_bytes) = <[u8; 8]>::try_from(tail) else {
        return false;
    };
    let magic = u64::from_le_bytes(magic_bytes);
    magic == BLOCK_BASED_MAGIC || magic == LEGACY_BLOCK_BASED_MAGIC
}

fn fixed_array<const N: usize>(data: &[u8], start: usize) -> Result<[u8; N], String> {
    let end = start
        .checked_add(N)
        .ok_or_else(|| "RocksDB SSTable: offset overflow".to_string())?;
    let slice = data
        .get(start..end)
        .ok_or_else(|| "RocksDB SSTable: truncated field".to_string())?;
    <[u8; N]>::try_from(slice).map_err(|_| "RocksDB SSTable: truncated field".to_string())
}

fn bytes_at(data: &[u8], start: usize, len: usize) -> Result<&[u8], String> {
    let end = start
        .checked_add(len)
        .ok_or_else(|| "RocksDB SSTable: offset overflow".to_string())?;
    data.get(start..end)
        .ok_or_else(|| "RocksDB SSTable: truncated field".to_string())
}

fn read_u16_le(data: &[u8], start: usize) -> Result<u16, String> {
    Ok(u16::from_le_bytes(fixed_array::<2>(data, start)?))
}

fn read_u32_le(data: &[u8], start: usize) -> Result<u32, String> {
    Ok(u32::from_le_bytes(fixed_array::<4>(data, start)?))
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len().saturating_mul(2));
    for byte in bytes {
        let _ = write!(output, "{byte:02x}");
    }
    output
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex_lower(&Sha256::digest(bytes))
}

fn is_readable_text(bytes: &[u8]) -> Option<&str> {
    let text = std::str::from_utf8(bytes).ok()?;
    if text
        .chars()
        .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
    {
        return None;
    }
    Some(text)
}

fn bytes_summary_with(bytes: &[u8], full_len: u64, digest_truncated: bool) -> Value {
    let digest = sha256_hex(bytes);
    let (preview, encoding, truncated) = match is_readable_text(bytes) {
        Some(text) => {
            let mut preview = String::new();
            let mut truncated = false;
            for (index, ch) in text.chars().enumerate() {
                if index >= MAX_PREVIEW_CHARS {
                    truncated = true;
                    break;
                }
                preview.push(ch);
            }
            (preview, "utf8", truncated)
        }
        None => {
            let limit = MAX_PREVIEW_CHARS / 2;
            let truncated = bytes.len() > limit;
            let slice = bytes.get(..bytes.len().min(limit)).unwrap_or(bytes);
            (hex_lower(slice), "hex", truncated)
        }
    };
    let mut object = Map::new();
    object.insert("bytes".to_string(), Value::from(full_len));
    object.insert("sha256".to_string(), Value::String(digest));
    object.insert("preview".to_string(), Value::String(preview));
    object.insert(
        "preview_encoding".to_string(),
        Value::String(encoding.to_string()),
    );
    object.insert("truncated".to_string(), Value::Bool(truncated));
    if digest_truncated {
        object.insert("digest_truncated".to_string(), Value::Bool(true));
    }
    Value::Object(object)
}

fn bytes_summary(bytes: &[u8]) -> Value {
    bytes_summary_with(bytes, bytes.len() as u64, false)
}

fn bytes_summary_capped(bytes: &[u8], max_bytes: usize) -> (Value, bool) {
    let full_len = bytes.len() as u64;
    if bytes.len() > max_bytes {
        let slice = bytes.get(..max_bytes).unwrap_or(bytes);
        (bytes_summary_with(slice, full_len, true), true)
    } else {
        (bytes_summary_with(bytes, full_len, false), false)
    }
}

fn preview_text(bytes: &[u8]) -> String {
    match is_readable_text(bytes) {
        Some(text) => {
            let mut output = String::new();
            for (index, ch) in text.chars().enumerate() {
                if index >= MAX_PREVIEW_CHARS {
                    break;
                }
                output.push(ch);
            }
            output
        }
        None => {
            let limit = MAX_PREVIEW_CHARS / 2;
            hex_lower(bytes.get(..bytes.len().min(limit)).unwrap_or(bytes))
        }
    }
}

fn take_varint64(data: &[u8], pos: &mut usize) -> Result<u64, String> {
    let mut result = 0u64;
    let mut shift = 0u32;
    for index in 0..10 {
        let byte = match data.get(*pos) {
            Some(byte) => *byte,
            None => return Err("RocksDB SSTable: truncated varint".to_string()),
        };
        *pos += 1;
        if shift == 63 && byte > 1 {
            return Err("RocksDB SSTable: varint64 overflow".to_string());
        }
        result |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Ok(result);
        }
        if index == 9 {
            return Err("RocksDB SSTable: varint64 too long".to_string());
        }
        shift += 7;
    }
    Err("RocksDB SSTable: varint64 too long".to_string())
}

fn take_varint32(data: &[u8], pos: &mut usize) -> Result<u32, String> {
    let mut result = 0u32;
    let mut shift = 0u32;
    for index in 0..5 {
        let byte = match data.get(*pos) {
            Some(byte) => *byte,
            None => return Err("RocksDB SSTable: truncated varint".to_string()),
        };
        *pos += 1;
        if shift == 28 && byte > 0x0f {
            return Err("RocksDB SSTable: varint32 overflow".to_string());
        }
        result |= u32::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Ok(result);
        }
        if index == 4 {
            return Err("RocksDB SSTable: varint32 too long".to_string());
        }
        shift += 7;
    }
    Err("RocksDB SSTable: varint32 too long".to_string())
}

fn zigzag_decode(value: u64) -> i64 {
    ((value >> 1) as i64) ^ -((value & 1) as i64)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BlockHandle {
    offset: u64,
    size: u64,
}

impl BlockHandle {
    fn decode_from(data: &[u8], pos: &mut usize) -> Result<Self, String> {
        let offset = take_varint64(data, pos)?;
        let size = take_varint64(data, pos)?;
        Ok(Self { offset, size })
    }

    fn to_json(self) -> Value {
        json!({
            "offset": self.offset,
            "size": self.size,
        })
    }
}

fn validate_block_handle(handle: BlockHandle, footer_offset: u64) -> Result<(), String> {
    if handle.size == 0 {
        return Err("RocksDB SSTable: empty block handle".to_string());
    }
    let end = handle
        .offset
        .checked_add(handle.size)
        .and_then(|value| value.checked_add(BLOCK_TRAILER_SIZE))
        .ok_or_else(|| "RocksDB SSTable: block handle overflow".to_string())?;
    if end > footer_offset {
        return Err(format!(
            "RocksDB SSTable: block handle at {}..{} extends past the footer",
            handle.offset,
            handle.offset.saturating_add(handle.size)
        ));
    }
    Ok(())
}

fn checksum_type_name(id: u8) -> Option<&'static str> {
    match id {
        0 => Some("none"),
        1 => Some("crc32c"),
        2 => Some("xxhash"),
        3 => Some("xxhash64"),
        4 => Some("xxh3"),
        _ => None,
    }
}

fn index_type_name(id: u32) -> Option<&'static str> {
    match id {
        0 => Some("binary-search"),
        1 => Some("hash-search"),
        2 => Some("two-level-index-search"),
        3 => Some("binary-search-with-first-key"),
        _ => None,
    }
}

fn compression_label(id: u8) -> &'static str {
    match id {
        0 => "none",
        1 => "snappy",
        2 => "zlib",
        3 => "bzip2",
        4 => "lz4",
        5 => "lz4hc",
        6 => "xpress",
        7 => "zstd",
        0x40 => "zstd_not_final",
        _ => "unknown",
    }
}

struct FooterInfo {
    magic: u64,
    magic_kind: &'static str,
    footer_size: usize,
    footer_offset: u64,
    format_version: u32,
    checksum_type: u8,
    checksum_type_name: &'static str,
    checksum_type_stored: bool,
    metaindex_handle: BlockHandle,
    index_handle: Option<BlockHandle>,
    footer_checksum: Option<u32>,
    base_context_checksum: u32,
    incompatible_features: u64,
    footer_checksum_verified: Option<bool>,
}

fn parse_footer(bytes: &[u8]) -> Result<FooterInfo, String> {
    let len = bytes.len();
    if len < 8 {
        return Err("RocksDB SSTable: file is too short for a table magic".to_string());
    }
    let magic = u64::from_le_bytes(fixed_array::<8>(bytes, len - 8)?);
    if magic == LEGACY_BLOCK_BASED_MAGIC {
        if len < LEGACY_FOOTER_SIZE {
            return Err("RocksDB SSTable: truncated legacy footer".to_string());
        }
        let footer_offset = len - LEGACY_FOOTER_SIZE;
        let footer = bytes_at(bytes, footer_offset, LEGACY_FOOTER_SIZE)?;
        let mut pos = 0usize;
        let metaindex_handle = BlockHandle::decode_from(footer, &mut pos)?;
        let index_handle = BlockHandle::decode_from(footer, &mut pos)?;
        return Ok(FooterInfo {
            magic,
            magic_kind: "legacy-block-based",
            footer_size: LEGACY_FOOTER_SIZE,
            footer_offset: footer_offset as u64,
            format_version: 0,
            checksum_type: 1,
            checksum_type_name: "crc32c",
            checksum_type_stored: false,
            metaindex_handle,
            index_handle: Some(index_handle),
            footer_checksum: None,
            base_context_checksum: 0,
            incompatible_features: 0,
            footer_checksum_verified: None,
        });
    }
    if magic != BLOCK_BASED_MAGIC {
        return Err(format!(
            "RocksDB SSTable: unsupported table magic 0x{magic:016x}"
        ));
    }
    if len < NEW_FOOTER_SIZE {
        return Err("RocksDB SSTable: truncated footer".to_string());
    }
    let footer_offset = len - NEW_FOOTER_SIZE;
    let footer = bytes_at(bytes, footer_offset, NEW_FOOTER_SIZE)?;
    let format_version = read_u32_le(footer, 41)?;
    if !(1..=MAX_FORMAT_VERSION).contains(&format_version) {
        return Err(format!(
            "RocksDB SSTable: unsupported format version {format_version}"
        ));
    }
    let checksum_type = *footer
        .first()
        .ok_or_else(|| "RocksDB SSTable: missing checksum type".to_string())?;
    let checksum_type_name = checksum_type_name(checksum_type)
        .ok_or_else(|| format!("RocksDB SSTable: unsupported checksum type {checksum_type}"))?;

    let mut footer_checksum = None;
    let mut base_context_checksum = 0u32;
    let mut incompatible_features = 0u64;
    let mut footer_checksum_verified = None;
    let metaindex_handle;
    let mut index_handle = None;

    if format_version <= 5 {
        let mut pos = 1usize;
        metaindex_handle = BlockHandle::decode_from(footer, &mut pos)?;
        index_handle = Some(BlockHandle::decode_from(footer, &mut pos)?);
    } else {
        if bytes_at(footer, 1, 4)? != EXTENDED_MAGIC.as_slice() {
            return Err("RocksDB SSTable: bad extended footer magic".to_string());
        }
        let stored_footer_checksum = read_u32_le(footer, 5)?;
        footer_checksum = Some(stored_footer_checksum);
        base_context_checksum = read_u32_le(footer, 9)?;
        if base_context_checksum == 0 {
            return Err("RocksDB SSTable: invalid base context checksum".to_string());
        }
        let metaindex_field = read_u32_le(footer, 13)?;
        let (metaindex_size, metaindex_gap) = if format_version >= 8 {
            (
                u64::from(metaindex_field & 0xffff),
                u64::from(metaindex_field >> 16),
            )
        } else {
            (u64::from(metaindex_field), 0)
        };
        let reserved_features = u64::from_le_bytes(fixed_array::<8>(footer, 33)?);
        let allowed_features = if format_version >= 8 { 1u64 } else { 0u64 };
        if reserved_features & !allowed_features != 0 {
            return Err(format!(
                "RocksDB SSTable: unsupported incompatible footer features 0x{reserved_features:016x}"
            ));
        }
        incompatible_features = reserved_features;
        metaindex_handle = if metaindex_size == 0 {
            BlockHandle { offset: 0, size: 0 }
        } else {
            let offset = footer_offset as u64;
            let start = offset
                .checked_sub(BLOCK_TRAILER_SIZE)
                .and_then(|value| value.checked_sub(metaindex_gap))
                .and_then(|value| value.checked_sub(metaindex_size))
                .ok_or_else(|| {
                    "RocksDB SSTable: metaindex handle extends before file start".to_string()
                })?;
            BlockHandle {
                offset: start,
                size: metaindex_size,
            }
        };
        if checksum_type == 1 {
            let mut copy = fixed_array::<NEW_FOOTER_SIZE>(footer, 0)?;
            if let Some(slot) = copy.get_mut(5..9) {
                slot.fill(0);
            } else {
                return Err("RocksDB SSTable: invalid footer layout".to_string());
            }
            let computed = masked_crc32c(&copy).wrapping_add(checksum_modifier(
                base_context_checksum,
                footer_offset as u64,
            ));
            if computed != stored_footer_checksum {
                return Err("RocksDB SSTable: footer checksum mismatch".to_string());
            }
            footer_checksum_verified = Some(true);
        } else if checksum_type != 0 {
            footer_checksum_verified = Some(false);
        }
    }

    Ok(FooterInfo {
        magic,
        magic_kind: "block-based",
        footer_size: NEW_FOOTER_SIZE,
        footer_offset: footer_offset as u64,
        format_version,
        checksum_type,
        checksum_type_name,
        checksum_type_stored: true,
        metaindex_handle,
        index_handle,
        footer_checksum,
        base_context_checksum,
        incompatible_features,
        footer_checksum_verified,
    })
}

struct RawBlock {
    data: Vec<u8>,
    compression_id: u8,
    compression_name: &'static str,
    stored_checksum: u32,
    checksum_verified: Option<bool>,
}

#[derive(Clone)]
struct BlockLayout {
    restarts_start: usize,
    num_restarts: u32,
    block_index_type: &'static str,
    hash_buckets: Option<u16>,
}

struct RawEntry<'a> {
    key: Vec<u8>,
    value: &'a [u8],
}

struct ParsedBlock<'a> {
    layout: BlockLayout,
    entries: Vec<RawEntry<'a>>,
    truncated: bool,
}

struct IndexRawEntry {
    _key: Vec<u8>,
    handle: BlockHandle,
}

#[derive(Default)]
struct TruncationState {
    entries: bool,
    values: bool,
    properties: bool,
    blocks: bool,
    range_deletions: bool,
    reasons: BTreeSet<String>,
}

impl TruncationState {
    fn mark_entries(&mut self, reason: &str) {
        self.entries = true;
        self.reasons.insert(reason.to_string());
    }

    fn mark_blocks(&mut self, reason: &str) {
        self.blocks = true;
        self.reasons.insert(reason.to_string());
    }

    fn mark_values(&mut self, reason: &str) {
        self.values = true;
        self.reasons.insert(reason.to_string());
    }

    fn mark_properties(&mut self, reason: &str) {
        self.properties = true;
        self.reasons.insert(reason.to_string());
    }

    fn any(&self) -> bool {
        self.entries || self.values || self.properties || self.blocks || self.range_deletions
    }

    fn to_json(&self) -> Value {
        json!({
            "entries": self.entries,
            "values": self.values,
            "properties": self.properties,
            "blocks": self.blocks,
            "range_deletions": self.range_deletions,
            "reasons": self.reasons.iter().cloned().collect::<Vec<_>>(),
        })
    }
}

struct Parser<'a> {
    bytes: &'a [u8],
    footer: FooterInfo,
    format_version: u32,
    compression_histogram: BTreeMap<&'static str, usize>,
    physical_blocks: Vec<Value>,
    physical_blocks_truncated: bool,
    blocks_read: usize,
    total_decompressed: usize,
    truncation: TruncationState,
}

impl<'a> Parser<'a> {
    fn new(bytes: &'a [u8], footer: FooterInfo) -> Self {
        let format_version = footer.format_version;
        Self {
            bytes,
            footer,
            format_version,
            compression_histogram: BTreeMap::new(),
            physical_blocks: Vec::new(),
            physical_blocks_truncated: false,
            blocks_read: 0,
            total_decompressed: 0,
            truncation: TruncationState::default(),
        }
    }

    fn read_block(&mut self, handle: BlockHandle, role: &'static str) -> Result<RawBlock, String> {
        let footer_offset = self.footer.footer_offset;
        validate_block_handle(handle, footer_offset)?;
        if self.blocks_read >= MAX_BLOCKS {
            return Err("RocksDB SSTable: block count exceeds limit".to_string());
        }
        let offset = usize::try_from(handle.offset)
            .map_err(|_| "RocksDB SSTable: block offset exceeds address space".to_string())?;
        let size = usize::try_from(handle.size)
            .map_err(|_| "RocksDB SSTable: block size exceeds address space".to_string())?;
        let payload = bytes_at(self.bytes, offset, size)?;
        let data_end = offset
            .checked_add(size)
            .ok_or_else(|| "RocksDB SSTable: block offset overflow".to_string())?;
        let trailer = bytes_at(self.bytes, data_end, BLOCK_TRAILER_SIZE as usize)?;
        let compression_id = *trailer
            .first()
            .ok_or_else(|| "RocksDB SSTable: missing block compression byte".to_string())?;
        let stored_checksum = read_u32_le(trailer, 1)?;

        let checksum_verified = if self.footer.checksum_type == 1 {
            let expected = masked_crc32c_with_last_byte(payload, compression_id).wrapping_add(
                checksum_modifier(self.footer.base_context_checksum, handle.offset),
            );
            if expected != stored_checksum {
                return Err(format!(
                    "RocksDB SSTable: block checksum mismatch at offset {} ({role})",
                    handle.offset
                ));
            }
            Some(true)
        } else if self.footer.checksum_type == 0 {
            Some(stored_checksum == 0)
        } else {
            Some(false)
        };

        let compression_name = compression_label(compression_id);
        *self
            .compression_histogram
            .entry(compression_name)
            .or_insert(0) += 1;

        let remaining_budget = MAX_TOTAL_DECOMPRESSED.saturating_sub(self.total_decompressed);
        if remaining_budget == 0 {
            return Err("RocksDB SSTable: decompressed-byte budget exceeded".to_string());
        }
        let limit = MAX_BLOCK_UNCOMPRESSED.min(remaining_budget);
        let data = decompress_block(compression_id, payload, self.format_version, limit)?;
        self.total_decompressed = self
            .total_decompressed
            .checked_add(data.len())
            .ok_or_else(|| "RocksDB SSTable: decompressed-byte counter overflow".to_string())?;
        if self.total_decompressed > MAX_TOTAL_DECOMPRESSED {
            return Err("RocksDB SSTable: decompressed-byte budget exceeded".to_string());
        }
        self.blocks_read += 1;

        Ok(RawBlock {
            data,
            compression_id,
            compression_name,
            stored_checksum,
            checksum_verified,
        })
    }

    fn record_physical_block(
        &mut self,
        role: &'static str,
        handle: BlockHandle,
        raw: &RawBlock,
        layout: &BlockLayout,
        entry_count: usize,
    ) {
        if self.physical_blocks.len() >= MAX_PHYSICAL_BLOCKS {
            self.physical_blocks_truncated = true;
            return;
        }
        let verified = match raw.checksum_verified {
            Some(value) => Value::Bool(value),
            None => Value::Null,
        };
        let hash_buckets = match layout.hash_buckets {
            Some(value) => Value::from(value),
            None => Value::Null,
        };
        self.physical_blocks.push(json!({
            "role": role,
            "offset": handle.offset,
            "size": handle.size,
            "compression": raw.compression_name,
            "compression_id": raw.compression_id,
            "stored_checksum": raw.stored_checksum,
            "checksum_verified": verified,
            "num_restarts": layout.num_restarts,
            "block_index_type": layout.block_index_type,
            "hash_buckets": hash_buckets,
            "entries": entry_count as u64,
        }));
    }

    fn parse_block<'b>(
        &self,
        data: &'b [u8],
        max_entries: usize,
    ) -> Result<ParsedBlock<'b>, String> {
        parse_block_generic(data, max_entries, self.format_version)
    }

    fn parse_index_entries(
        &self,
        data: &[u8],
        delta_encoded: Option<bool>,
        have_first_key: bool,
        max_entries: usize,
    ) -> Result<(Vec<IndexRawEntry>, BlockLayout, bool, bool), String> {
        let footer_offset = self.footer.footer_offset;
        match delta_encoded {
            Some(delta) => {
                let (entries, layout, truncated) = parse_index_block(
                    data,
                    delta,
                    have_first_key,
                    self.format_version,
                    max_entries,
                    footer_offset,
                )?;
                Ok((entries, layout, truncated, delta))
            }
            None => {
                let generic = parse_index_block(
                    data,
                    false,
                    have_first_key,
                    self.format_version,
                    max_entries,
                    footer_offset,
                );
                match generic {
                    Ok((entries, layout, truncated)) => Ok((entries, layout, truncated, false)),
                    Err(generic_error) => {
                        match parse_index_block(
                            data,
                            true,
                            have_first_key,
                            self.format_version,
                            max_entries,
                            footer_offset,
                        ) {
                            Ok((entries, layout, truncated)) => {
                                Ok((entries, layout, truncated, true))
                            }
                            Err(_) => Err(generic_error),
                        }
                    }
                }
            }
        }
    }
}

fn analyze_block_layout(data: &[u8], format_version: u32) -> Result<BlockLayout, String> {
    let len = data.len();
    if len < 8 {
        return Err("RocksDB SSTable: truncated block".to_string());
    }
    let footer_pos = len - 4;
    let footer_raw = read_u32_le(data, footer_pos)?;
    let has_hash_index = footer_raw & 0x8000_0000 != 0;
    let num_restarts = footer_raw & 0x7fff_ffff;
    if num_restarts == 0 || num_restarts as usize > MAX_RESTARTS_PER_BLOCK {
        return Err(format!(
            "RocksDB SSTable: invalid restart count {num_restarts}"
        ));
    }
    let restarts_len = (num_restarts as usize)
        .checked_mul(4)
        .ok_or_else(|| "RocksDB SSTable: restart array overflow".to_string())?;
    let (restarts_start, restarts_end, hash_buckets) = if has_hash_index {
        if footer_pos < 2 {
            return Err("RocksDB SSTable: truncated hash index".to_string());
        }
        let num_buckets = read_u16_le(data, footer_pos - 2)?;
        if num_buckets == 0 {
            return Err("RocksDB SSTable: empty data-block hash index".to_string());
        }
        let hash_size = usize::from(num_buckets)
            .checked_add(2)
            .ok_or_else(|| "RocksDB SSTable: hash index size overflow".to_string())?;
        let hash_start = footer_pos
            .checked_sub(hash_size)
            .ok_or_else(|| "RocksDB SSTable: truncated hash index".to_string())?;
        let restarts_start = hash_start
            .checked_sub(restarts_len)
            .ok_or_else(|| "RocksDB SSTable: truncated restart array".to_string())?;
        (restarts_start, hash_start, Some(num_buckets))
    } else {
        let restarts_start = footer_pos
            .checked_sub(restarts_len)
            .ok_or_else(|| "RocksDB SSTable: truncated restart array".to_string())?;
        (restarts_start, footer_pos, None)
    };
    if restarts_start > restarts_end {
        return Err("RocksDB SSTable: invalid block layout".to_string());
    }
    let mut previous: Option<u32> = None;
    let mut first_restart = 0u32;
    for index in 0..num_restarts as usize {
        let offset_bump = index
            .checked_mul(4)
            .ok_or_else(|| "RocksDB SSTable: restart offset overflow".to_string())?;
        let offset_pos = restarts_start
            .checked_add(offset_bump)
            .ok_or_else(|| "RocksDB SSTable: restart offset overflow".to_string())?;
        let offset = read_u32_le(data, offset_pos)?;
        if offset as usize > restarts_start {
            return Err("RocksDB SSTable: restart offset outside entry region".to_string());
        }
        if let Some(previous) = previous {
            if offset <= previous {
                return Err("RocksDB SSTable: restart offsets are not increasing".to_string());
            }
        } else {
            first_restart = offset;
        }
        previous = Some(offset);
    }
    if format_version >= 8 && first_restart != 0 {
        return Err(
            "RocksDB SSTable: unsupported common-prefix block encoding (format_version 8)"
                .to_string(),
        );
    }
    Ok(BlockLayout {
        restarts_start,
        num_restarts,
        block_index_type: if has_hash_index {
            "binary-search-and-hash"
        } else {
            "binary-search"
        },
        hash_buckets,
    })
}

fn parse_block_generic<'a>(
    data: &'a [u8],
    max_entries: usize,
    format_version: u32,
) -> Result<ParsedBlock<'a>, String> {
    let layout = analyze_block_layout(data, format_version)?;
    let entries_end = layout.restarts_start;
    let mut pos = 0usize;
    let mut previous_key: Vec<u8> = Vec::new();
    let mut entries = Vec::new();
    let mut truncated = false;
    while pos < entries_end {
        if entries.len() >= max_entries {
            truncated = true;
            break;
        }
        let shared = take_varint32(data, &mut pos)?;
        let non_shared = take_varint32(data, &mut pos)?;
        let value_len = take_varint32(data, &mut pos)?;
        let shared_usize = shared as usize;
        if shared_usize > previous_key.len() {
            return Err("RocksDB SSTable: shared key length exceeds previous key".to_string());
        }
        let non_shared_usize = usize::try_from(non_shared)
            .map_err(|_| "RocksDB SSTable: key length overflow".to_string())?;
        let value_len_usize = usize::try_from(value_len)
            .map_err(|_| "RocksDB SSTable: value length overflow".to_string())?;
        let key_len = shared_usize
            .checked_add(non_shared_usize)
            .ok_or_else(|| "RocksDB SSTable: key length overflow".to_string())?;
        if key_len > MAX_KEY_BYTES {
            return Err("RocksDB SSTable: key exceeds size limit".to_string());
        }
        let key_end = pos
            .checked_add(non_shared_usize)
            .ok_or_else(|| "RocksDB SSTable: entry offset overflow".to_string())?;
        if key_end > entries_end {
            return Err("RocksDB SSTable: truncated block key".to_string());
        }
        let value_end = key_end
            .checked_add(value_len_usize)
            .ok_or_else(|| "RocksDB SSTable: entry offset overflow".to_string())?;
        if value_end > entries_end {
            return Err("RocksDB SSTable: truncated block value".to_string());
        }
        let delta = data
            .get(pos..key_end)
            .ok_or_else(|| "RocksDB SSTable: truncated block key".to_string())?;
        let value = data
            .get(key_end..value_end)
            .ok_or_else(|| "RocksDB SSTable: truncated block value".to_string())?;
        pos = value_end;
        let prefix = previous_key
            .get(..shared_usize)
            .ok_or_else(|| "RocksDB SSTable: invalid shared key prefix".to_string())?;
        let mut key = Vec::with_capacity(key_len);
        key.extend_from_slice(prefix);
        key.extend_from_slice(delta);
        previous_key = key.clone();
        entries.push(RawEntry { key, value });
    }
    if !truncated && pos != entries_end {
        return Err("RocksDB SSTable: trailing bytes in block entry region".to_string());
    }
    Ok(ParsedBlock {
        layout,
        entries,
        truncated,
    })
}

fn build_delta_handle(previous: &BlockHandle, delta: i64) -> Result<BlockHandle, String> {
    let offset = previous
        .offset
        .checked_add(previous.size)
        .and_then(|value| value.checked_add(BLOCK_TRAILER_SIZE))
        .ok_or_else(|| "RocksDB SSTable: delta block handle offset overflow".to_string())?;
    let size = i128::from(previous.size) + i128::from(delta);
    if size < 0 || size > i128::from(u64::MAX) {
        return Err("RocksDB SSTable: delta block handle size overflow".to_string());
    }
    Ok(BlockHandle {
        offset,
        size: size as u64,
    })
}

#[allow(clippy::too_many_arguments)]
fn decode_index_value(
    data: &[u8],
    start: usize,
    end: usize,
    is_shared: bool,
    previous: Option<&BlockHandle>,
    have_first_key: bool,
    format_version: u32,
    footer_offset: u64,
) -> Result<(BlockHandle, usize), String> {
    let bounded = data
        .get(..end)
        .ok_or_else(|| "RocksDB SSTable: truncated index block".to_string())?;
    let mut pos = start;
    let handle = if is_shared {
        let previous = previous.ok_or_else(|| {
            "RocksDB SSTable: delta index value without previous handle".to_string()
        })?;
        if format_version >= 8 {
            let encoded = take_varint64(bounded, &mut pos)?;
            if encoded == 0 {
                BlockHandle::decode_from(bounded, &mut pos)?
            } else {
                let delta = zigzag_decode(encoded - 1);
                build_delta_handle(previous, delta)?
            }
        } else {
            let encoded = take_varint64(bounded, &mut pos)?;
            let delta = zigzag_decode(encoded);
            build_delta_handle(previous, delta)?
        }
    } else {
        BlockHandle::decode_from(bounded, &mut pos)?
    };
    if have_first_key {
        let key_len = take_varint32(bounded, &mut pos)?;
        let key_len_usize = usize::try_from(key_len)
            .map_err(|_| "RocksDB SSTable: first key length overflow".to_string())?;
        let next = pos
            .checked_add(key_len_usize)
            .ok_or_else(|| "RocksDB SSTable: first key offset overflow".to_string())?;
        if next > end {
            return Err("RocksDB SSTable: truncated first key in index value".to_string());
        }
        pos = next;
    }
    validate_block_handle(handle, footer_offset)?;
    Ok((handle, pos))
}

fn parse_index_block(
    data: &[u8],
    delta_encoded: bool,
    have_first_key: bool,
    format_version: u32,
    max_entries: usize,
    footer_offset: u64,
) -> Result<(Vec<IndexRawEntry>, BlockLayout, bool), String> {
    let layout = analyze_block_layout(data, format_version)?;
    let entries_end = layout.restarts_start;
    let mut pos = 0usize;
    let mut previous_key: Vec<u8> = Vec::new();
    let mut previous_handle: Option<BlockHandle> = None;
    let mut entries = Vec::new();
    let mut truncated = false;
    while pos < entries_end {
        if entries.len() >= max_entries {
            truncated = true;
            break;
        }
        let shared = take_varint32(data, &mut pos)?;
        let non_shared = take_varint32(data, &mut pos)?;
        let value_len = if delta_encoded {
            None
        } else {
            Some(take_varint32(data, &mut pos)?)
        };
        let shared_usize = shared as usize;
        if shared_usize > previous_key.len() {
            return Err("RocksDB SSTable: shared index key exceeds previous key".to_string());
        }
        let non_shared_usize = usize::try_from(non_shared)
            .map_err(|_| "RocksDB SSTable: index key length overflow".to_string())?;
        let key_len = shared_usize
            .checked_add(non_shared_usize)
            .ok_or_else(|| "RocksDB SSTable: index key length overflow".to_string())?;
        if key_len > MAX_KEY_BYTES {
            return Err("RocksDB SSTable: index key exceeds size limit".to_string());
        }
        let key_end = pos
            .checked_add(non_shared_usize)
            .ok_or_else(|| "RocksDB SSTable: index entry offset overflow".to_string())?;
        if key_end > entries_end {
            return Err("RocksDB SSTable: truncated index key".to_string());
        }
        let delta = data
            .get(pos..key_end)
            .ok_or_else(|| "RocksDB SSTable: truncated index key".to_string())?;
        let prefix = previous_key
            .get(..shared_usize)
            .ok_or_else(|| "RocksDB SSTable: invalid index key prefix".to_string())?;
        let mut key = Vec::with_capacity(key_len);
        key.extend_from_slice(prefix);
        key.extend_from_slice(delta);
        previous_key = key.clone();

        let handle;
        if delta_encoded {
            let is_shared = shared != 0;
            let (decoded, next_pos) = decode_index_value(
                data,
                key_end,
                entries_end,
                is_shared,
                previous_handle.as_ref(),
                have_first_key,
                format_version,
                footer_offset,
            )?;
            handle = decoded;
            pos = next_pos;
        } else {
            let value_len_usize = usize::try_from(value_len.unwrap_or(0))
                .map_err(|_| "RocksDB SSTable: index value length overflow".to_string())?;
            let value_end = key_end
                .checked_add(value_len_usize)
                .ok_or_else(|| "RocksDB SSTable: index value offset overflow".to_string())?;
            if value_end > entries_end {
                return Err("RocksDB SSTable: truncated index value".to_string());
            }
            let value = data
                .get(key_end..value_end)
                .ok_or_else(|| "RocksDB SSTable: truncated index value".to_string())?;
            let mut value_pos = 0usize;
            let decoded = BlockHandle::decode_from(value, &mut value_pos)?;
            validate_block_handle(decoded, footer_offset)?;
            handle = decoded;
            pos = value_end;
        }
        previous_handle = Some(handle);
        entries.push(IndexRawEntry { _key: key, handle });
    }
    if !truncated && pos != entries_end {
        return Err("RocksDB SSTable: trailing bytes in index entry region".to_string());
    }
    Ok((entries, layout, truncated))
}

fn read_bounded<R: Read>(reader: R, limit: usize) -> Result<Vec<u8>, String> {
    let mut output = Vec::new();
    let max_read = u64::try_from(limit).unwrap_or(u64::MAX).saturating_add(1);
    let mut limited = reader.take(max_read);
    limited
        .read_to_end(&mut output)
        .map_err(|error| format!("RocksDB SSTable: decompression failed: {error}"))?;
    if output.len() > limit {
        return Err("RocksDB SSTable: decompressed block exceeds limit".to_string());
    }
    Ok(output)
}

fn take_declared_size(payload: &[u8], limit: usize) -> Result<(usize, &[u8]), String> {
    let mut pos = 0usize;
    let declared = take_varint32(payload, &mut pos)?;
    let declared = usize::try_from(declared)
        .map_err(|_| "RocksDB SSTable: declared size overflow".to_string())?;
    if declared > limit {
        return Err("RocksDB SSTable: declared decompressed size exceeds limit".to_string());
    }
    let rest = payload
        .get(pos..)
        .ok_or_else(|| "RocksDB SSTable: truncated compressed block".to_string())?;
    Ok((declared, rest))
}

fn decompress_block(
    compression_id: u8,
    payload: &[u8],
    format_version: u32,
    limit: usize,
) -> Result<Vec<u8>, String> {
    match compression_id {
        0 => {
            if payload.len() > limit {
                return Err("RocksDB SSTable: block exceeds size limit".to_string());
            }
            Ok(payload.to_vec())
        }
        1 => {
            let expected = snap::raw::decompress_len(payload)
                .map_err(|error| format!("RocksDB SSTable: invalid snappy block: {error}"))?;
            if expected > limit {
                return Err("RocksDB SSTable: snappy block exceeds size limit".to_string());
            }
            let mut output = vec![0u8; expected];
            let written = snap::raw::Decoder::new()
                .decompress(payload, &mut output)
                .map_err(|error| format!("RocksDB SSTable: invalid snappy block: {error}"))?;
            if written != expected {
                return Err("RocksDB SSTable: snappy block size mismatch".to_string());
            }
            Ok(output)
        }
        2 => {
            let compress_format = if format_version >= 2 { 2 } else { 1 };
            let (expected, rest) = if compress_format == 2 {
                let (size, rest) = take_declared_size(payload, limit)?;
                (Some(size), rest)
            } else {
                (None, payload)
            };
            let cap = expected.unwrap_or(limit).min(limit);
            let mut last_error = None;
            type ZlibAttempt = fn(&[u8], usize) -> Result<Vec<u8>, String>;
            let attempts: [ZlibAttempt; 3] =
                [decompress_raw_deflate, decompress_zlib, decompress_gzip];
            for attempt in attempts {
                match attempt(rest, cap) {
                    Ok(output) => {
                        if let Some(expected) = expected
                            && output.len() != expected
                        {
                            last_error =
                                Some("RocksDB SSTable: zlib block size mismatch".to_string());
                            continue;
                        }
                        return Ok(output);
                    }
                    Err(error) => last_error = Some(error),
                }
            }
            Err(last_error.unwrap_or_else(|| "RocksDB SSTable: invalid zlib block".to_string()))
        }
        3 => {
            let compress_format = if format_version >= 2 { 2 } else { 1 };
            let (expected, rest) = if compress_format == 2 {
                let (size, rest) = take_declared_size(payload, limit)?;
                (Some(size), rest)
            } else {
                (None, payload)
            };
            let cap = expected.unwrap_or(limit).min(limit);
            let decoder = bzip2::read::BzDecoder::new(rest);
            let output = read_bounded(decoder, cap)?;
            if let Some(expected) = expected
                && output.len() != expected
            {
                return Err("RocksDB SSTable: bzip2 block size mismatch".to_string());
            }
            Ok(output)
        }
        4 | 5 => {
            let compress_format = if format_version >= 2 { 2 } else { 1 };
            let (expected, rest) = if compress_format == 2 {
                let (size, rest) = take_declared_size(payload, limit)?;
                (size, rest)
            } else {
                if payload.len() < 8 {
                    return Err("RocksDB SSTable: truncated legacy lz4 block".to_string());
                }
                let header = fixed_array::<8>(payload, 0)?;
                let size = u64::from_le_bytes(header);
                let expected = usize::try_from(size)
                    .map_err(|_| "RocksDB SSTable: lz4 size overflow".to_string())?;
                if expected > limit {
                    return Err("RocksDB SSTable: lz4 block exceeds size limit".to_string());
                }
                let rest = bytes_at(payload, 8, payload.len() - 8)?;
                (expected, rest)
            };
            if expected > limit {
                return Err("RocksDB SSTable: lz4 block exceeds size limit".to_string());
            }
            let mut output = vec![0u8; expected];
            let written = lz4_flex::block::decompress_into(rest, &mut output)
                .map_err(|error| format!("RocksDB SSTable: invalid lz4 block: {error}"))?;
            if written != expected {
                return Err("RocksDB SSTable: lz4 block size mismatch".to_string());
            }
            Ok(output)
        }
        7 | 0x40 => {
            let (declared, rest) = take_declared_size(payload, limit)?;
            let decoder = zstd::stream::read::Decoder::new(rest)
                .map_err(|error| format!("RocksDB SSTable: invalid zstd block: {error}"))?;
            let output = read_bounded(decoder, declared.min(limit))?;
            if output.len() != declared {
                return Err("RocksDB SSTable: zstd block size mismatch".to_string());
            }
            Ok(output)
        }
        other => Err(format!(
            "RocksDB SSTable: unsupported compression type {other}"
        )),
    }
}

fn decompress_raw_deflate(payload: &[u8], limit: usize) -> Result<Vec<u8>, String> {
    let decoder = flate2::read::DeflateDecoder::new(payload);
    read_bounded(decoder, limit)
}

fn decompress_zlib(payload: &[u8], limit: usize) -> Result<Vec<u8>, String> {
    let decoder = flate2::read::ZlibDecoder::new(payload);
    read_bounded(decoder, limit)
}

fn decompress_gzip(payload: &[u8], limit: usize) -> Result<Vec<u8>, String> {
    let decoder = flate2::read::GzDecoder::new(payload);
    read_bounded(decoder, limit)
}

fn value_type_name(type_id: u8) -> Option<&'static str> {
    match type_id {
        0x00 => Some("deletion"),
        0x01 => Some("value"),
        0x02 => Some("merge"),
        0x03 => Some("log_data"),
        0x04 => Some("column_family_deletion"),
        0x05 => Some("column_family_value"),
        0x06 => Some("column_family_merge"),
        0x07 => Some("single_deletion"),
        0x08 => Some("column_family_single_deletion"),
        0x09 => Some("begin_prepare_xid"),
        0x0a => Some("end_prepare_xid"),
        0x0b => Some("commit_xid"),
        0x0c => Some("rollback_xid"),
        0x0d => Some("noop"),
        0x0e => Some("column_family_range_deletion"),
        0x0f => Some("range_deletion"),
        0x10 => Some("column_family_blob_index"),
        0x11 => Some("blob_index"),
        0x12 => Some("begin_persisted_prepare_xid"),
        0x13 => Some("begin_unprepare_xid"),
        0x14 => Some("deletion_with_timestamp"),
        0x15 => Some("commit_xid_and_timestamp"),
        0x16 => Some("wide_column_entity"),
        0x17 => Some("max_valid"),
        _ => None,
    }
}

fn parse_internal_key(raw: &[u8]) -> Option<(&[u8], u64, u8, &'static str)> {
    if raw.len() < 8 {
        return None;
    }
    let type_byte = *raw.get(raw.len() - 8)?;
    let type_name = value_type_name(type_byte)?;
    let tag_bytes = fixed_array::<8>(raw, raw.len() - 8).ok()?;
    let tag = u64::from_le_bytes(tag_bytes);
    let type_id = (tag & 0xff) as u8;
    let sequence = tag >> 8;
    let user_key = raw.get(..raw.len() - 8)?;
    Some((user_key, sequence, type_id, type_name))
}

fn summarize_data_entry(raw_key: &[u8], value: Value) -> Value {
    if let Some((user_key, sequence, type_id, type_name)) = parse_internal_key(raw_key) {
        json!({
            "key": bytes_summary(user_key),
            "key_is_internal": true,
            "internal_key": bytes_summary(raw_key),
            "sequence": sequence,
            "value_type": type_name,
            "value_type_id": type_id,
            "value": value,
        })
    } else {
        json!({
            "key": bytes_summary(raw_key),
            "key_is_internal": false,
            "value": value,
        })
    }
}

#[derive(Default)]
struct PropertiesSummary {
    found: bool,
    entries: Vec<Value>,
    index_type_id: Option<u32>,
    index_type_name: Option<&'static str>,
    delta_encoded: Option<bool>,
    compression: Option<String>,
    comparator: Option<String>,
    numeric_properties: BTreeMap<String, u64>,
    truncated: bool,
}

impl PropertiesSummary {
    fn into_json(self) -> Value {
        let entry_count = self.entries.len();
        let mut numeric = Map::new();
        for (key, value) in &self.numeric_properties {
            numeric.insert(key.clone(), Value::from(*value));
        }
        let index_type = match self.index_type_name {
            Some(name) => Value::String(name.to_string()),
            None => Value::Null,
        };
        let index_type_id = match self.index_type_id {
            Some(id) => Value::from(id),
            None => Value::Null,
        };
        let delta_encoded = match self.delta_encoded {
            Some(value) => Value::Bool(value),
            None => Value::Null,
        };
        let compression = match self.compression {
            Some(value) => Value::String(value),
            None => Value::Null,
        };
        let comparator = match self.comparator {
            Some(value) => Value::String(value),
            None => Value::Null,
        };
        json!({
            "found": self.found,
            "entry_count": entry_count as u64,
            "entries": self.entries,
            "truncated": self.truncated,
            "summary": {
                "index_type": index_type,
                "index_type_id": index_type_id,
                "index_value_delta_encoded": delta_encoded,
                "compression": compression,
                "comparator": comparator,
                "numeric_properties": Value::Object(numeric),
            },
        })
    }
}

fn property_key_text(key: &[u8]) -> String {
    if key.len() > MAX_PROPERTY_KEY_BYTES {
        preview_text(key.get(..MAX_PROPERTY_KEY_BYTES).unwrap_or(key))
    } else {
        preview_text(key)
    }
}

fn summarize_properties(
    parsed: &ParsedBlock<'_>,
    block_truncated: bool,
) -> Result<PropertiesSummary, String> {
    let mut summary = PropertiesSummary {
        found: true,
        truncated: block_truncated,
        ..PropertiesSummary::default()
    };
    let mut property_entries: Vec<(Vec<u8>, Value)> = Vec::new();
    for (index, entry) in parsed.entries.iter().enumerate() {
        if index >= MAX_PROPERTIES {
            summary.truncated = true;
            break;
        }
        let (value_summary, value_truncated) =
            bytes_summary_capped(entry.value, MAX_PROPERTY_VALUE_BYTES);
        if value_truncated {
            summary.truncated = true;
        }
        let mut object = Map::new();
        object.insert(
            "key".to_string(),
            Value::String(property_key_text(&entry.key)),
        );
        object.insert("key_bytes".to_string(), Value::from(entry.key.len() as u64));
        object.insert("value".to_string(), value_summary);

        if entry.key.as_slice() == b"rocksdb.block.based.table.index.type" {
            if entry.value.len() != 4 {
                return Err("RocksDB SSTable: invalid index type property".to_string());
            }
            let bytes = fixed_array::<4>(entry.value, 0)?;
            let id = u32::from_le_bytes(bytes);
            summary.index_type_id = Some(id);
            summary.index_type_name = index_type_name(id);
            object.insert("value_u32".to_string(), Value::from(id));
            if let Some(name) = index_type_name(id) {
                object.insert("decoded".to_string(), Value::String(name.to_string()));
            }
        } else if let Ok(key_text) = std::str::from_utf8(&entry.key) {
            if NUMERIC_PROPERTY_KEYS.contains(&key_text) {
                let mut pos = 0usize;
                if let Ok(value) = take_varint64(entry.value, &mut pos)
                    && pos == entry.value.len()
                {
                    summary
                        .numeric_properties
                        .insert(key_text.to_string(), value);
                    object.insert("value_u64".to_string(), Value::from(value));
                    if key_text == "rocksdb.index.value.is.delta.encoded" {
                        summary.delta_encoded = Some(value != 0);
                    }
                }
            }
            if key_text == "rocksdb.compression" {
                summary.compression = Some(preview_text(entry.value));
            } else if key_text == "rocksdb.comparator" {
                summary.comparator = Some(preview_text(entry.value));
            }
        }
        property_entries.push((entry.key.clone(), Value::Object(object)));
    }
    property_entries.sort_by(|left, right| left.0.cmp(&right.0));
    summary.entries = property_entries
        .into_iter()
        .map(|(_, value)| value)
        .collect();
    Ok(summary)
}

fn properties_histogram_json(histogram: &BTreeMap<&'static str, usize>) -> Value {
    let mut map = Map::new();
    for (key, value) in histogram {
        map.insert((*key).to_string(), Value::from(*value as u64));
    }
    Value::Object(map)
}

fn option_json<T: Into<Value>>(value: Option<T>) -> Value {
    match value {
        Some(value) => value.into(),
        None => Value::Null,
    }
}

fn parse_rocksdb_sstable_inner(bytes: &[u8]) -> Result<Value, String> {
    let footer = parse_footer(bytes)?;
    let mut parser = Parser::new(bytes, footer);
    let footer_offset = parser.footer.footer_offset;

    // Metaindex block.
    let mut meta_entries: BTreeMap<Vec<u8>, BlockHandle> = BTreeMap::new();
    let mut metaindex_present = false;
    let metaindex_handle = parser.footer.metaindex_handle;
    if metaindex_handle.size > 0 {
        let raw = parser
            .read_block(metaindex_handle, "metaindex")
            .map_err(|error| format!("metaindex: {error}"))?;
        let parsed = parser
            .parse_block(&raw.data, MAX_META_ENTRIES)
            .map_err(|error| format!("metaindex: {error}"))?;
        parser.record_physical_block(
            "metaindex",
            metaindex_handle,
            &raw,
            &parsed.layout,
            parsed.entries.len(),
        );
        if parsed.truncated {
            parser.truncation.mark_blocks("metaindex entry limit");
        }
        for entry in &parsed.entries {
            let mut pos = 0usize;
            let handle = BlockHandle::decode_from(entry.value, &mut pos)?;
            validate_block_handle(handle, footer_offset)?;
            if meta_entries.insert(entry.key.clone(), handle).is_some() {
                return Err("RocksDB SSTable: duplicate metaindex key".to_string());
            }
        }
        metaindex_present = true;
    }

    // Properties block.
    let mut properties = PropertiesSummary::default();
    let properties_handle = meta_entries
        .get(b"rocksdb.properties".as_slice())
        .or_else(|| meta_entries.get(b"rocksdb.stats".as_slice()))
        .copied();
    if let Some(handle) = properties_handle {
        let raw = parser
            .read_block(handle, "properties")
            .map_err(|error| format!("properties: {error}"))?;
        let parsed = parser
            .parse_block(&raw.data, MAX_PROPERTIES + 1)
            .map_err(|error| format!("properties: {error}"))?;
        parser.record_physical_block(
            "properties",
            handle,
            &raw,
            &parsed.layout,
            parsed.entries.len(),
        );
        if parsed.truncated {
            parser.truncation.mark_properties("properties entry limit");
        }
        properties = summarize_properties(&parsed, parsed.truncated)?;
        if properties.truncated {
            parser
                .truncation
                .mark_properties("properties value or entry limit");
        }
    }

    let index_type_id = properties.index_type_id.unwrap_or(0);
    let index_type_name = index_type_name(index_type_id)
        .ok_or_else(|| format!("RocksDB SSTable: unsupported index type {index_type_id}"))?;
    let delta_encoding = properties.delta_encoded;
    let have_first_key = index_type_id == 3;

    // Index block handle.
    let resolved_index_handle = match parser.footer.index_handle {
        Some(handle) if handle.size > 0 => Some(handle),
        _ => meta_entries.get(b"rocksdb.index".as_slice()).copied(),
    };
    let index_handle = resolved_index_handle
        .ok_or_else(|| "RocksDB SSTable: index block handle is missing".to_string())?;
    validate_block_handle(index_handle, footer_offset)?;
    parser.footer.index_handle = Some(index_handle);

    let index_raw = parser
        .read_block(index_handle, "index")
        .map_err(|error| format!("index block: {error}"))?;
    let (top_entries, index_layout, index_truncated, used_delta) = parser
        .parse_index_entries(
            &index_raw.data,
            delta_encoding,
            have_first_key,
            MAX_INDEX_ENTRIES,
        )
        .map_err(|error| format!("index block: {error}"))?;
    parser.record_physical_block(
        "index",
        index_handle,
        &index_raw,
        &index_layout,
        top_entries.len(),
    );
    if index_truncated {
        parser.truncation.mark_blocks("index entry limit");
    }

    let mut index_blocks_parsed = 1usize;
    let top_level_entries = top_entries.len();
    let mut partition_count = 0usize;
    let mut data_handles: Vec<BlockHandle> = Vec::new();
    let mut index_entries_truncated = index_truncated;

    if index_type_id == 2 {
        let mut visited_partitions: BTreeSet<(u64, u64)> = BTreeSet::new();
        for entry in &top_entries {
            if partition_count >= MAX_INDEX_BLOCKS {
                parser.truncation.mark_blocks("index partition limit");
                index_entries_truncated = true;
                break;
            }
            let partition_handle = entry.handle;
            if !visited_partitions.insert((partition_handle.offset, partition_handle.size)) {
                return Err("RocksDB SSTable: duplicate index partition handle".to_string());
            }
            let raw = parser.read_block(partition_handle, "index_partition")?;
            let remaining = MAX_INDEX_ENTRIES.saturating_sub(data_handles.len());
            let (part_entries, layout, truncated, _) = parser.parse_index_entries(
                &raw.data,
                delta_encoding,
                have_first_key,
                remaining.max(1),
            )?;
            parser.record_physical_block(
                "index_partition",
                partition_handle,
                &raw,
                &layout,
                part_entries.len(),
            );
            index_blocks_parsed += 1;
            partition_count += 1;
            if truncated {
                index_entries_truncated = true;
                parser.truncation.mark_blocks("partition index entry limit");
            }
            for part_entry in part_entries {
                if data_handles.len() >= MAX_INDEX_ENTRIES {
                    index_entries_truncated = true;
                    parser.truncation.mark_blocks("index entry limit");
                    break;
                }
                data_handles.push(part_entry.handle);
            }
            if index_entries_truncated && data_handles.len() >= MAX_INDEX_ENTRIES {
                break;
            }
        }
    } else {
        for entry in &top_entries {
            if data_handles.len() >= MAX_INDEX_ENTRIES {
                index_entries_truncated = true;
                parser.truncation.mark_blocks("index entry limit");
                break;
            }
            data_handles.push(entry.handle);
        }
    }
    if index_entries_truncated {
        parser
            .truncation
            .mark_blocks("index or partition entry limit");
    }

    // Data blocks -> logical entries.
    let mut entries: Vec<(Vec<u8>, String, Value)> = Vec::new();
    let mut total_value_bytes = 0usize;
    let mut data_blocks_parsed = 0usize;
    let mut visited_data_blocks: BTreeSet<(u64, u64)> = BTreeSet::new();
    let mut stop_blocks = false;
    for handle in &data_handles {
        if stop_blocks {
            break;
        }
        if entries.len() >= MAX_ENTRIES {
            parser
                .truncation
                .mark_entries("logical entry limit reached");
            break;
        }
        if data_blocks_parsed >= MAX_BLOCKS {
            parser.truncation.mark_blocks("data block limit reached");
            break;
        }
        if !visited_data_blocks.insert((handle.offset, handle.size)) {
            return Err("RocksDB SSTable: duplicate data block handle".to_string());
        }
        let raw = parser
            .read_block(*handle, "data")
            .map_err(|error| format!("data block {}: {error}", data_blocks_parsed))?;
        let remaining = MAX_ENTRIES.saturating_sub(entries.len());
        if remaining == 0 {
            parser
                .truncation
                .mark_entries("logical entry limit reached");
            break;
        }
        let parsed = parser
            .parse_block(&raw.data, remaining)
            .map_err(|error| format!("data block {}: {error}", data_blocks_parsed))?;
        parser.record_physical_block("data", *handle, &raw, &parsed.layout, parsed.entries.len());
        data_blocks_parsed += 1;
        if parsed.truncated {
            parser
                .truncation
                .mark_entries("logical entry limit reached");
            stop_blocks = true;
        }
        for entry in &parsed.entries {
            if entries.len() >= MAX_ENTRIES {
                parser
                    .truncation
                    .mark_entries("logical entry limit reached");
                stop_blocks = true;
                break;
            }
            let value_len = entry.value.len();
            let next_total = total_value_bytes.checked_add(value_len);
            if next_total.is_none_or(|total| total > MAX_TOTAL_VALUE_BYTES) {
                parser
                    .truncation
                    .mark_values("total value byte limit reached");
                parser
                    .truncation
                    .mark_entries("total value byte limit reached");
                stop_blocks = true;
                break;
            }
            total_value_bytes = next_total.unwrap_or(total_value_bytes);
            let (value_summary, value_truncated) =
                bytes_summary_capped(entry.value, MAX_VALUE_BYTES);
            if value_truncated {
                parser
                    .truncation
                    .mark_values("single value byte limit reached");
            }
            let value_digest = value_summary
                .get("sha256")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let entry_json = summarize_data_entry(&entry.key, value_summary);
            entries.push((entry.key.clone(), value_digest, entry_json));
        }
        if parsed.truncated {
            stop_blocks = true;
        }
    }
    entries.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.cmp(&right.1)));
    let logical_entries: Vec<Value> = entries.into_iter().map(|(_, _, value)| value).collect();

    // Range deletion metadata block.
    let mut range_deletions: Vec<(Vec<u8>, String, Value)> = Vec::new();
    let mut range_del_blocks = 0usize;
    if let Some(handle) = meta_entries.get(b"rocksdb.range_del".as_slice()).copied()
        && handle.size > 0
    {
        let raw = parser
            .read_block(handle, "range_deletion")
            .map_err(|error| format!("range_deletion block: {error}"))?;
        let parsed = parser
            .parse_block(&raw.data, MAX_RANGE_DELETIONS + 1)
            .map_err(|error| format!("range_deletion block: {error}"))?;
        parser.record_physical_block(
            "range_deletion",
            handle,
            &raw,
            &parsed.layout,
            parsed.entries.len(),
        );
        range_del_blocks = 1;
        if parsed.truncated {
            parser.truncation.range_deletions = true;
            parser
                .truncation
                .reasons
                .insert("range deletion entry limit reached".to_string());
        }
        for entry in parsed.entries.iter().take(MAX_RANGE_DELETIONS) {
            let end_summary = bytes_summary(entry.value);
            let value_digest = end_summary
                .get("sha256")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let object = if let Some((user_key, sequence, type_id, type_name)) =
                parse_internal_key(&entry.key)
            {
                json!({
                    "start_key": bytes_summary(user_key),
                    "start_internal_key": bytes_summary(&entry.key),
                    "sequence": sequence,
                    "value_type": type_name,
                    "value_type_id": type_id,
                    "end_key": end_summary,
                })
            } else {
                json!({
                    "start_key": bytes_summary(&entry.key),
                    "end_key": end_summary,
                })
            };
            range_deletions.push((entry.key.clone(), value_digest, object));
        }
        if parsed.entries.len() > MAX_RANGE_DELETIONS {
            parser.truncation.range_deletions = true;
            parser
                .truncation
                .reasons
                .insert("range deletion entry limit reached".to_string());
        }
    }
    range_deletions.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.cmp(&right.1)));
    let range_deletion_values: Vec<Value> = range_deletions
        .into_iter()
        .map(|(_, _, value)| value)
        .collect();

    // Metaindex details for physical metadata.
    let mut meta_entries_json = Vec::new();
    let mut filter_blocks = 0usize;
    let mut compression_dict_blocks = 0usize;
    let mut other_meta_blocks = 0usize;
    for (key, handle) in &meta_entries {
        let key_text = preview_text(key);
        let kind = if key.as_slice() == b"rocksdb.properties" || key.as_slice() == b"rocksdb.stats"
        {
            "properties"
        } else if key.as_slice() == b"rocksdb.index" {
            "index"
        } else if key.as_slice() == b"rocksdb.range_del" {
            "range_deletions"
        } else if key.as_slice() == b"rocksdb.compression_dict" {
            compression_dict_blocks += 1;
            "compression_dictionary"
        } else if key.starts_with(b"filter.") || key.starts_with(b"rocksdb.filter") {
            filter_blocks += 1;
            "filter"
        } else {
            other_meta_blocks += 1;
            "other"
        };
        meta_entries_json.push(json!({
            "key": key_text,
            "key_bytes": key.len() as u64,
            "kind": kind,
            "offset": handle.offset,
            "size": handle.size,
        }));
    }

    let mut block_counts = Map::new();
    block_counts.insert("data".to_string(), Value::from(data_blocks_parsed as u64));
    block_counts.insert(
        "data_indexed".to_string(),
        Value::from(data_handles.len() as u64),
    );
    block_counts.insert("index".to_string(), Value::from(index_blocks_parsed as u64));
    block_counts.insert(
        "metaindex".to_string(),
        Value::from(u64::from(metaindex_present)),
    );
    block_counts.insert(
        "properties".to_string(),
        Value::from(u64::from(properties.found)),
    );
    block_counts.insert(
        "range_deletions".to_string(),
        Value::from(range_del_blocks as u64),
    );
    block_counts.insert("filters".to_string(), Value::from(filter_blocks as u64));
    block_counts.insert(
        "compression_dictionary".to_string(),
        Value::from(compression_dict_blocks as u64),
    );
    block_counts.insert(
        "other_meta".to_string(),
        Value::from(other_meta_blocks as u64),
    );
    block_counts.insert(
        "blocks_read".to_string(),
        Value::from(parser.blocks_read as u64),
    );

    let footer_json = json!({
        "magic": format!("0x{:016x}", parser.footer.magic),
        "magic_kind": parser.footer.magic_kind,
        "footer_size": parser.footer.footer_size as u64,
        "footer_offset": parser.footer.footer_offset,
        "format_version": parser.footer.format_version,
        "checksum_type": parser.footer.checksum_type_name,
        "checksum_type_id": parser.footer.checksum_type,
        "checksum_type_in_footer": parser.footer.checksum_type_stored,
        "metaindex_handle": parser.footer.metaindex_handle.to_json(),
        "index_handle": match parser.footer.index_handle {
            Some(handle) => handle.to_json(),
            None => Value::Null,
        },
        "footer_checksum": option_json(parser.footer.footer_checksum),
        "base_context_checksum": parser.footer.base_context_checksum,
        "incompatible_features": parser.footer.incompatible_features,
        "footer_checksum_verified": option_json(parser.footer.footer_checksum_verified),
    });

    let index_type_value = Value::String(index_type_name.to_string());
    let properties_json = properties.into_json();
    let logical_truncated =
        parser.truncation.entries || parser.truncation.values || parser.truncation.range_deletions;
    let truncation_json = parser.truncation.to_json();
    let truncated = parser.truncation.any();

    let physical = json!({
        "footer": footer_json,
        "metaindex": {
            "present": metaindex_present,
            "entry_count": meta_entries_json.len() as u64,
            "entries": meta_entries_json,
        },
        "index": {
            "type": index_type_value.clone(),
            "type_id": index_type_id,
            "value_delta_encoded": used_delta,
            "two_level": index_type_id == 2,
            "top_level_entries": top_level_entries as u64,
            "partitions": partition_count as u64,
            "index_blocks": index_blocks_parsed as u64,
            "data_block_handles": data_handles.len() as u64,
            "truncated": index_entries_truncated,
        },
        "blocks": parser.physical_blocks,
        "blocks_truncated": parser.physical_blocks_truncated,
        "total_decoded_bytes": parser.total_decompressed as u64,
    });

    Ok(json!({
        "format": "rocksdb-sstable",
        "magic": format!("0x{:016x}", parser.footer.magic),
        "magic_kind": parser.footer.magic_kind,
        "format_version": parser.footer.format_version,
        "checksum_type": parser.footer.checksum_type_name,
        "checksum_type_id": parser.footer.checksum_type,
        "index_type": index_type_value,
        "index_type_id": index_type_id,
        "footer_size": parser.footer.footer_size as u64,
        "block_counts": Value::Object(block_counts),
        "compression_histogram": properties_histogram_json(&parser.compression_histogram),
        "logical": {
            "entry_count": logical_entries.len() as u64,
            "entries": logical_entries,
            "range_deletion_count": range_deletion_values.len() as u64,
            "range_deletions": range_deletion_values,
            "truncated": logical_truncated,
        },
        "properties": properties_json,
        "physical": physical,
        "truncated": truncated,
        "truncation": truncation_json,
    }))
}

/// Parse a RocksDB block-based SSTable (or legacy LevelDB-compatible `.ldb`)
/// into deterministic JSON metadata and bounded logical key/value summaries.
pub fn parse_rocksdb_sstable(bytes: &[u8]) -> Result<Value, String> {
    parse_rocksdb_sstable_inner(bytes)
}

#[cfg(test)]
#[path = "../../tests/unit/diff/rocksdb.rs"]
mod tests;
