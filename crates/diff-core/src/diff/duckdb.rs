//! Bounded parser for the DuckDB single-file storage header, free-list
//! checkpoint metadata and binary-serialized catalog entries.
//!
//! Scope: validates the `DUCK` magic at file offset 8, decodes the main header
//! (version, flags, git description/hash, encryption metadata), the two
//! database header slots at offsets 4096 and 8192 (iteration, meta block, free
//! list, block count, block allocation size, vector size and storage
//! compatibility version), metadata block checksums, the free-list checkpoint
//! summary and the catalog checkpoint stream (schema entries, table entries,
//! column names/logical types/compression types and table checkpoint pointers).
//! Row-group payloads, table data blocks and column data are not decoded.

use serde_json::{Map, Value, json};
use std::fmt::Write as _;

const MAIN_HEADER_SIZE: usize = 4096;
const BLOCK_HEADER_SIZE: usize = 8;
const DATABASE_HEADER_FIELDS: usize = 7 * 8;
const FIRST_DATABASE_HEADER: usize = MAIN_HEADER_SIZE;
const SECOND_DATABASE_HEADER: usize = MAIN_HEADER_SIZE * 2;
const BLOCK_REGION_OFFSET: usize = MAIN_HEADER_SIZE * 3;
const DEFAULT_BLOCK_ALLOC_SIZE: u64 = 262_144;
const DEFAULT_VECTOR_SIZE: u64 = 2048;
const INVALID_BLOCK: u64 = u64::MAX;
const METADATA_BLOCKS_PER_BLOCK: u64 = 64;
const META_BLOCK_INDEX_MASK: u64 = 0x00FF_FFFF_FFFF_FFFF;
const MESSAGE_TERMINATOR: u16 = 0xFFFF;
const MAX_CATALOG_ENTRIES: u64 = 512;
const MAX_COLUMNS_PER_TABLE: u64 = 256;
const MAX_STRING_BYTES: u64 = 4096;
const MAX_METADATA_BYTES: u64 = 4 * 1024 * 1024;
const MAX_METADATA_SUBBLOCKS: usize = 1024;
const MAX_FREE_LIST_ENTRIES: u64 = 1024;
const MAX_MULTI_USE_ENTRIES: u64 = 1024;
const MAX_METADATA_TABLE_ENTRIES: u64 = 1024;
const MAX_INDEX_POINTERS: u64 = 256;
const DUCKDB_CHECKSUM_SEED: u64 = 5381;
const DUCKDB_CHECKSUM_MULTIPLIER: u64 = 0xbf58_476d_1ce4_e5b9;

fn free_list_value(value: u64) -> Value {
    if value == 0 || value == INVALID_BLOCK {
        Value::Null
    } else {
        Value::from(value)
    }
}

/// Detection helper: `DUCK` magic at offset 8 in the main header.
pub(crate) fn is_duckdb_header(bytes: &[u8]) -> bool {
    bytes.len() >= 12 && bytes.get(8..12) == Some(b"DUCK")
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len().saturating_mul(2));
    for byte in bytes {
        let _ = write!(output, "{byte:02x}");
    }
    output
}

fn read_u64(bytes: &[u8], pos: usize) -> Result<u64, String> {
    let slice = bytes
        .get(
            pos..pos
                .checked_add(8)
                .ok_or_else(|| "DuckDB: offset overflow".to_string())?,
        )
        .ok_or_else(|| "DuckDB: truncated u64".to_string())?;
    Ok(u64::from_le_bytes([
        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
    ]))
}

fn fixed_string(bytes: &[u8], pos: usize, len: usize) -> Result<String, String> {
    let slice = bytes
        .get(
            pos..pos
                .checked_add(len)
                .ok_or_else(|| "DuckDB: offset overflow".to_string())?,
        )
        .ok_or_else(|| "DuckDB: truncated fixed string".to_string())?;
    let end = slice
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(slice.len());
    Ok(String::from_utf8_lossy(&slice[..end]).into_owned())
}

/// DuckDB's storage checksum over an 8-byte-aligned region: XOR of each
/// little-endian u64 multiplied by a fixed odd constant, seeded with 5381.
/// Storage blocks, database headers and main headers are always aligned to
/// 8 bytes by DuckDB's block-size constraints.
fn duckdb_checksum(bytes: &[u8]) -> Result<u64, String> {
    if !bytes.len().is_multiple_of(8) {
        return Err("DuckDB: checksum region is not 8-byte aligned".to_string());
    }
    let mut result = DUCKDB_CHECKSUM_SEED;
    for chunk in bytes.as_chunks::<8>().0 {
        let word = u64::from_le_bytes([
            chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
        ]);
        result ^= word.wrapping_mul(DUCKDB_CHECKSUM_MULTIPLIER);
    }
    Ok(result)
}

fn version_label(version: u64) -> &'static str {
    match version {
        1 => "v0.0.4-v0.2.1",
        4 => "v0.2.2",
        6 => "v0.2.3",
        11 => "v0.2.4",
        13 => "v0.2.5",
        15 => "v0.2.6",
        17 => "v0.2.7",
        18 => "v0.2.8",
        21 => "v0.2.9",
        25 => "v0.3.0",
        27 => "v0.3.1",
        31 => "v0.3.2",
        33 => "v0.3.3-v0.4.0",
        38 => "v0.5.x",
        39 => "v0.6.x",
        43 => "v0.7.x",
        51 => "v0.8.x",
        64 => "v0.9.x-v1.1.x",
        65 => "v1.2.x",
        66 => "v1.3.x",
        67 => "v1.4.x",
        68 => "v1.5.x",
        69 => "v2.0.x",
        70 => "v2.1.x",
        999 => "deprecated-sentinel",
        _ => "unknown",
    }
}

fn storage_compatibility_label(version: u64) -> &'static str {
    match version {
        1 => "serialization-v1",
        2 => "serialization-v2",
        3 => "serialization-v3",
        4 => "serialization-v4",
        5 => "serialization-v5",
        6 => "serialization-v6",
        7 => "serialization-v7",
        8 => "serialization-v8",
        9 => "serialization-v9",
        69 => "v2.0.x",
        70 => "v2.1.x",
        _ => "unknown",
    }
}

#[derive(Clone)]
struct DatabaseHeader {
    iteration: u64,
    meta_block: u64,
    free_list: u64,
    block_count: u64,
    block_alloc_size: u64,
    vector_size: u64,
    storage_compatibility: u64,
    checksum_stored: u64,
    checksum_computed: u64,
    checksum_valid: bool,
    valid: bool,
}

fn parse_database_header(bytes: &[u8], offset: usize) -> Option<DatabaseHeader> {
    let slot = bytes.get(offset..offset.checked_add(MAIN_HEADER_SIZE)?)?;
    let fields = slot.get(BLOCK_HEADER_SIZE..BLOCK_HEADER_SIZE + DATABASE_HEADER_FIELDS)?;
    let iteration = read_u64(fields, 0).ok()?;
    let meta_block = read_u64(fields, 8).ok()?;
    let free_list = read_u64(fields, 16).ok()?;
    let block_count = read_u64(fields, 24).ok()?;
    let raw_alloc = read_u64(fields, 32).ok()?;
    let raw_vector = read_u64(fields, 40).ok()?;
    let storage_compatibility = read_u64(fields, 48).ok()?;
    let checksum_stored = read_u64(slot, 0).ok()?;
    let checksum_computed = duckdb_checksum(slot.get(BLOCK_HEADER_SIZE..MAIN_HEADER_SIZE)?).ok()?;
    let block_alloc_size = if raw_alloc == 0 {
        DEFAULT_BLOCK_ALLOC_SIZE
    } else {
        raw_alloc
    };
    let vector_size = if raw_vector == 0 {
        DEFAULT_VECTOR_SIZE
    } else {
        raw_vector
    };
    let alloc_valid =
        block_alloc_size.is_power_of_two() && (16_384..=262_144).contains(&block_alloc_size);
    let vector_valid = vector_size == DEFAULT_VECTOR_SIZE;
    let iteration_valid = iteration < (1u64 << 63);
    let valid = alloc_valid && vector_valid && iteration_valid && raw_alloc != 0 && raw_vector != 0;
    Some(DatabaseHeader {
        iteration,
        meta_block,
        free_list,
        block_count,
        block_alloc_size,
        vector_size,
        storage_compatibility,
        checksum_stored,
        checksum_computed,
        checksum_valid: checksum_stored == checksum_computed,
        valid,
    })
}

fn database_header_json(slot_name: &str, offset: usize, header: &Option<DatabaseHeader>) -> Value {
    let mut object = Map::new();
    object.insert("slot".to_string(), Value::String(slot_name.to_string()));
    object.insert("offset".to_string(), Value::from(offset as u64));
    match header {
        Some(header) => {
            object.insert("present".to_string(), Value::Bool(true));
            object.insert("valid".to_string(), Value::Bool(header.valid));
            object.insert(
                "checksum_stored".to_string(),
                Value::from(header.checksum_stored),
            );
            object.insert(
                "checksum_computed".to_string(),
                Value::from(header.checksum_computed),
            );
            object.insert(
                "checksum_valid".to_string(),
                Value::Bool(header.checksum_valid),
            );
            object.insert("iteration".to_string(), Value::from(header.iteration));
            object.insert("meta_block".to_string(), Value::from(header.meta_block));
            object.insert("free_list".to_string(), free_list_value(header.free_list));
            object.insert("block_count".to_string(), Value::from(header.block_count));
            object.insert(
                "block_alloc_size".to_string(),
                Value::from(header.block_alloc_size),
            );
            object.insert("vector_size".to_string(), Value::from(header.vector_size));
            object.insert(
                "storage_compatibility".to_string(),
                Value::from(header.storage_compatibility),
            );
            object.insert(
                "storage_compatibility_label".to_string(),
                Value::String(
                    storage_compatibility_label(header.storage_compatibility).to_string(),
                ),
            );
        }
        None => {
            object.insert("present".to_string(), Value::Bool(false));
            object.insert("valid".to_string(), Value::Bool(false));
        }
    }
    Value::Object(object)
}

#[derive(Debug)]
enum ParseError {
    Fatal(String),
    Stop(String),
}

fn split_meta_pointer(raw: u64) -> (u64, u8) {
    (raw & META_BLOCK_INDEX_MASK, (raw >> 56) as u8)
}

fn metadata_block_size(block_alloc_size: u64) -> Result<usize, String> {
    let block_data_size = block_alloc_size
        .checked_sub(BLOCK_HEADER_SIZE as u64)
        .ok_or_else(|| "DuckDB: invalid block allocation size".to_string())?;
    let per_subblock = block_data_size / METADATA_BLOCKS_PER_BLOCK;
    let aligned = (per_subblock / 8)
        .checked_mul(8)
        .ok_or_else(|| "DuckDB: metadata block size overflow".to_string())?;
    let total = aligned
        .checked_mul(METADATA_BLOCKS_PER_BLOCK)
        .ok_or_else(|| "DuckDB: metadata block size overflow".to_string())?;
    if aligned < 16 || total > block_data_size {
        return Err("DuckDB: unsupported metadata block layout".to_string());
    }
    usize::try_from(aligned).map_err(|_| "DuckDB: metadata block size overflow".to_string())
}

fn read_physical_block(
    bytes: &[u8],
    block_id: u64,
    block_alloc_size: u64,
) -> Result<&[u8], String> {
    let alloc_usize = usize::try_from(block_alloc_size)
        .map_err(|_| "DuckDB: block allocation size overflow".to_string())?;
    let block_id_usize =
        usize::try_from(block_id).map_err(|_| "DuckDB: block id overflow".to_string())?;
    let relative = block_id_usize
        .checked_mul(alloc_usize)
        .ok_or_else(|| "DuckDB: block offset overflow".to_string())?;
    let start = BLOCK_REGION_OFFSET
        .checked_add(relative)
        .ok_or_else(|| "DuckDB: block offset overflow".to_string())?;
    let end = start
        .checked_add(alloc_usize)
        .ok_or_else(|| "DuckDB: block end overflow".to_string())?;
    let block = bytes
        .get(start..end)
        .ok_or_else(|| format!("DuckDB: truncated metadata block {block_id}"))?;
    if alloc_usize <= BLOCK_HEADER_SIZE {
        return Err("DuckDB: invalid block allocation size".to_string());
    }
    let stored = read_u64(block, 0)?;
    let computed = duckdb_checksum(&block[BLOCK_HEADER_SIZE..])?;
    if stored != computed {
        return Err(format!(
            "DuckDB: metadata block checksum mismatch in block {block_id}"
        ));
    }
    Ok(block)
}

struct MetaStream<'a> {
    bytes: &'a [u8],
    block_count: u64,
    block_alloc_size: u64,
    metadata_block_size: usize,
    subblock: &'a [u8],
    offset: usize,
    next_raw: u64,
    peeked: Option<u16>,
    visited: Vec<(u64, u8)>,
    bytes_read: u64,
}

impl<'a> MetaStream<'a> {
    fn new(
        bytes: &'a [u8],
        block_count: u64,
        block_alloc_size: u64,
        raw_pointer: u64,
        offset: u32,
    ) -> Result<Self, ParseError> {
        let metadata_block_size =
            metadata_block_size(block_alloc_size).map_err(ParseError::Fatal)?;
        let (block_id, block_index) = split_meta_pointer(raw_pointer);
        if u64::from(block_index) >= METADATA_BLOCKS_PER_BLOCK {
            return Err(ParseError::Fatal(
                "DuckDB: metadata block index out of range".to_string(),
            ));
        }
        if block_id >= block_count {
            return Err(ParseError::Fatal(
                "DuckDB: metadata block id out of range".to_string(),
            ));
        }
        let offset_usize = usize::try_from(offset)
            .map_err(|_| ParseError::Fatal("DuckDB: metadata offset overflow".to_string()))?;
        if offset_usize > metadata_block_size {
            return Err(ParseError::Fatal(
                "DuckDB: metadata offset out of range".to_string(),
            ));
        }
        let mut stream = MetaStream {
            bytes,
            block_count,
            block_alloc_size,
            metadata_block_size,
            subblock: &[],
            offset: 0,
            next_raw: INVALID_BLOCK,
            peeked: None,
            visited: Vec::new(),
            bytes_read: 0,
        };
        stream.load_subblock(block_id, block_index, offset_usize)?;
        Ok(stream)
    }

    fn load_subblock(
        &mut self,
        block_id: u64,
        block_index: u8,
        requested_offset: usize,
    ) -> Result<(), ParseError> {
        if self
            .visited
            .iter()
            .any(|(seen_id, seen_index)| *seen_id == block_id && *seen_index == block_index)
        {
            return Err(ParseError::Fatal(
                "DuckDB: metadata block chain cycle".to_string(),
            ));
        }
        if self.visited.len() >= MAX_METADATA_SUBBLOCKS {
            return Err(ParseError::Stop("metadata_block_chain_cap".to_string()));
        }
        if u64::from(block_index) >= METADATA_BLOCKS_PER_BLOCK {
            return Err(ParseError::Fatal(
                "DuckDB: metadata block index out of range".to_string(),
            ));
        }
        if block_id >= self.block_count {
            return Err(ParseError::Fatal(
                "DuckDB: metadata block id out of range".to_string(),
            ));
        }
        let full_block = read_physical_block(self.bytes, block_id, self.block_alloc_size)
            .map_err(ParseError::Fatal)?;
        let index_usize = usize::from(block_index);
        let data_base = BLOCK_HEADER_SIZE
            .checked_add(
                index_usize
                    .checked_mul(self.metadata_block_size)
                    .ok_or_else(|| {
                        ParseError::Fatal("DuckDB: metadata sub-block offset overflow".to_string())
                    })?,
            )
            .ok_or_else(|| {
                ParseError::Fatal("DuckDB: metadata sub-block offset overflow".to_string())
            })?;
        let data_end = data_base
            .checked_add(self.metadata_block_size)
            .ok_or_else(|| ParseError::Fatal("DuckDB: metadata sub-block overflow".to_string()))?;
        let subblock = full_block
            .get(data_base..data_end)
            .ok_or_else(|| ParseError::Fatal("DuckDB: truncated metadata sub-block".to_string()))?;
        let next_raw = u64::from_le_bytes([
            subblock[0],
            subblock[1],
            subblock[2],
            subblock[3],
            subblock[4],
            subblock[5],
            subblock[6],
            subblock[7],
        ]);
        let effective_offset = if requested_offset < BLOCK_HEADER_SIZE {
            BLOCK_HEADER_SIZE
        } else {
            requested_offset
        };
        if effective_offset > self.metadata_block_size {
            return Err(ParseError::Fatal(
                "DuckDB: metadata offset out of range".to_string(),
            ));
        }
        self.subblock = subblock;
        self.offset = effective_offset;
        self.next_raw = next_raw;
        self.visited.push((block_id, block_index));
        Ok(())
    }

    fn advance_subblock(&mut self) -> Result<(), ParseError> {
        if self.next_raw == INVALID_BLOCK {
            return Err(ParseError::Fatal(
                "DuckDB: truncated metadata stream".to_string(),
            ));
        }
        let (block_id, block_index) = split_meta_pointer(self.next_raw);
        if u64::from(block_index) >= METADATA_BLOCKS_PER_BLOCK {
            return Err(ParseError::Fatal(
                "DuckDB: metadata next pointer index out of range".to_string(),
            ));
        }
        if block_id >= self.block_count {
            return Err(ParseError::Fatal(
                "DuckDB: metadata next pointer block id out of range".to_string(),
            ));
        }
        self.load_subblock(block_id, block_index, 0)
    }

    fn read_exact(&mut self, out: &mut [u8]) -> Result<(), ParseError> {
        let mut written = 0usize;
        while written < out.len() {
            if self.offset >= self.metadata_block_size {
                self.advance_subblock()?;
                continue;
            }
            let available = self
                .metadata_block_size
                .checked_sub(self.offset)
                .ok_or_else(|| {
                    ParseError::Fatal("DuckDB: metadata offset underflow".to_string())
                })?;
            let remaining = out.len().checked_sub(written).ok_or_else(|| {
                ParseError::Fatal("DuckDB: metadata read length underflow".to_string())
            })?;
            let take = available.min(remaining);
            let end = self
                .offset
                .checked_add(take)
                .ok_or_else(|| ParseError::Fatal("DuckDB: metadata offset overflow".to_string()))?;
            let slice = self.subblock.get(self.offset..end).ok_or_else(|| {
                ParseError::Fatal("DuckDB: metadata slice out of bounds".to_string())
            })?;
            out[written..written + take].copy_from_slice(slice);
            self.offset = end;
            written = written
                .checked_add(take)
                .ok_or_else(|| ParseError::Fatal("DuckDB: metadata read overflow".to_string()))?;
            self.bytes_read = self
                .bytes_read
                .checked_add(take as u64)
                .ok_or_else(|| ParseError::Fatal("DuckDB: metadata read overflow".to_string()))?;
            if self.bytes_read > MAX_METADATA_BYTES {
                return Err(ParseError::Stop("metadata_byte_cap".to_string()));
            }
        }
        Ok(())
    }

    fn read_u8(&mut self) -> Result<u8, ParseError> {
        let mut buffer = [0u8; 1];
        self.read_exact(&mut buffer)?;
        Ok(buffer[0])
    }

    fn read_u16(&mut self) -> Result<u16, ParseError> {
        let mut buffer = [0u8; 2];
        self.read_exact(&mut buffer)?;
        Ok(u16::from_le_bytes(buffer))
    }

    fn read_u32(&mut self) -> Result<u32, ParseError> {
        let mut buffer = [0u8; 4];
        self.read_exact(&mut buffer)?;
        Ok(u32::from_le_bytes(buffer))
    }

    fn read_u64(&mut self) -> Result<u64, ParseError> {
        let mut buffer = [0u8; 8];
        self.read_exact(&mut buffer)?;
        Ok(u64::from_le_bytes(buffer))
    }

    fn read_bool(&mut self) -> Result<bool, ParseError> {
        match self.read_u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(ParseError::Fatal(
                "DuckDB: invalid boolean encoding".to_string(),
            )),
        }
    }

    fn read_varint_u64(&mut self) -> Result<u64, ParseError> {
        let mut result = 0u64;
        for index in 0..10u32 {
            let byte = self.read_u8()?;
            let payload = u64::from(byte & 0x7F);
            if index == 9 && payload > 1 {
                return Err(ParseError::Fatal("DuckDB: varint overflow".to_string()));
            }
            result |= payload << (index * 7);
            if byte & 0x80 == 0 {
                return Ok(result);
            }
        }
        Err(ParseError::Fatal("DuckDB: varint is too long".to_string()))
    }

    fn read_varint_i64(&mut self) -> Result<i64, ParseError> {
        let mut result = 0u64;
        for index in 0..10u32 {
            let byte = self.read_u8()?;
            let payload = u64::from(byte & 0x7F);
            if index == 9 {
                if payload != 0 && payload != 0x7F {
                    return Err(ParseError::Fatal(
                        "DuckDB: signed varint overflow".to_string(),
                    ));
                }
                if payload == 0x7F {
                    result |= 1u64 << 63;
                }
            } else {
                result |= payload << (index * 7);
            }
            if byte & 0x80 == 0 {
                let bits = 7u32
                    .checked_mul(index.checked_add(1).ok_or_else(|| {
                        ParseError::Fatal("DuckDB: varint shift overflow".to_string())
                    })?)
                    .ok_or_else(|| {
                        ParseError::Fatal("DuckDB: varint shift overflow".to_string())
                    })?;
                if bits < 64 && byte & 0x40 != 0 {
                    result |= !0u64 << bits;
                }
                return Ok(result as i64);
            }
            if index == 9 {
                return Err(ParseError::Fatal(
                    "DuckDB: signed varint is too long".to_string(),
                ));
            }
        }
        Err(ParseError::Fatal(
            "DuckDB: signed varint is too long".to_string(),
        ))
    }

    fn read_string(&mut self) -> Result<String, ParseError> {
        let len = self.read_varint_u64()?;
        if len > MAX_STRING_BYTES {
            return Err(ParseError::Stop(format!("string_length_cap:{len}")));
        }
        let len_usize = usize::try_from(len)
            .map_err(|_| ParseError::Fatal("DuckDB: string length overflow".to_string()))?;
        let mut bytes = vec![0u8; len_usize];
        self.read_exact(&mut bytes)?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    fn peek_field(&mut self) -> Result<u16, ParseError> {
        if let Some(field) = self.peeked {
            return Ok(field);
        }
        let field = self.read_u16()?;
        self.peeked = Some(field);
        Ok(field)
    }

    fn next_field(&mut self) -> Result<u16, ParseError> {
        if let Some(field) = self.peeked.take() {
            return Ok(field);
        }
        self.read_u16()
    }

    fn take_optional_field(&mut self, field_id: u16) -> Result<bool, ParseError> {
        if self.peek_field()? == field_id {
            self.peeked = None;
            Ok(true)
        } else {
            Ok(false)
        }
    }
}

fn expect_field(stream: &mut MetaStream<'_>, field_id: u16) -> Result<(), ParseError> {
    let actual = stream.next_field()?;
    if actual == field_id {
        Ok(())
    } else {
        Err(ParseError::Fatal(format!(
            "DuckDB: expected serializer field {field_id}, got {actual}"
        )))
    }
}

fn unsupported_optional_field(
    stream: &mut MetaStream<'_>,
    fields: &[(u16, &str)],
) -> Result<Option<String>, ParseError> {
    let peeked = stream.peek_field()?;
    for (field_id, reason) in fields {
        if peeked == *field_id {
            return Ok(Some((*reason).to_string()));
        }
    }
    Ok(None)
}

#[derive(Clone)]
struct SchemaEntry {
    name: String,
    catalog: Option<String>,
}

#[derive(Clone)]
struct ColumnEntry {
    name: String,
    logical_type_id: u64,
    column_type_id: u64,
    compression_type_id: u64,
}

#[derive(Clone)]
struct IndexPointer {
    block_id: i64,
    offset: u32,
}

#[derive(Clone)]
struct TableCheckpoint {
    table_pointer_raw: u64,
    table_pointer_block_id: u64,
    table_pointer_block_index: u8,
    table_pointer_offset: u32,
    total_rows: u64,
    index_pointers: Vec<IndexPointer>,
    index_pointer_count_declared: u64,
    index_pointers_truncated: bool,
}

#[derive(Clone)]
struct TableEntry {
    catalog: Option<String>,
    schema: String,
    name: String,
    temporary: bool,
    internal: bool,
    columns: Vec<ColumnEntry>,
    columns_declared: u64,
    columns_truncated: bool,
    checkpoint: Option<TableCheckpoint>,
}

enum CatalogEntry {
    Schema(SchemaEntry),
    Table(TableEntry),
}

enum EntryOutcome {
    Entry(CatalogEntry),
    Stop {
        entry: Option<CatalogEntry>,
        reason: String,
        unsupported_entry_type: Option<u64>,
    },
}

struct CatalogContents {
    declared_entry_count: Option<u64>,
    entries_decoded: u64,
    schemas: Vec<SchemaEntry>,
    tables: Vec<TableEntry>,
    unsupported_entry_type: Option<u64>,
}

struct CheckpointContext<'a> {
    bytes: &'a [u8],
    block_count: u64,
    block_alloc_size: u64,
    metadata_block_size: usize,
}

impl CheckpointContext<'_> {
    fn checkpoint_summary(
        &self,
        raw_pointer: u64,
        offset: u32,
        total_rows: u64,
        index_pointers: Vec<IndexPointer>,
        index_pointer_count_declared: u64,
        index_pointers_truncated: bool,
    ) -> Result<TableCheckpoint, String> {
        if raw_pointer == INVALID_BLOCK {
            return Err("DuckDB: invalid table checkpoint pointer".to_string());
        }
        let (block_id, block_index) = split_meta_pointer(raw_pointer);
        if u64::from(block_index) >= METADATA_BLOCKS_PER_BLOCK {
            return Err("DuckDB: table checkpoint block index out of range".to_string());
        }
        if block_id >= self.block_count {
            return Err("DuckDB: table checkpoint block id out of range".to_string());
        }
        let offset_usize = usize::try_from(offset)
            .map_err(|_| "DuckDB: table checkpoint offset overflow".to_string())?;
        if offset_usize > self.metadata_block_size {
            return Err("DuckDB: table checkpoint offset out of range".to_string());
        }
        let _ = read_physical_block(self.bytes, block_id, self.block_alloc_size)?;
        Ok(TableCheckpoint {
            table_pointer_raw: raw_pointer,
            table_pointer_block_id: block_id,
            table_pointer_block_index: block_index,
            table_pointer_offset: offset,
            total_rows,
            index_pointers,
            index_pointer_count_declared,
            index_pointers_truncated,
        })
    }
}

fn logical_type_label(id: u64) -> &'static str {
    match id {
        0 => "INVALID",
        1 => "SQLNULL",
        2 => "UNKNOWN",
        3 => "ANY",
        4 => "USER",
        10 => "BOOLEAN",
        11 => "TINYINT",
        12 => "SMALLINT",
        13 => "INTEGER",
        14 => "BIGINT",
        15 => "DATE",
        16 => "TIME",
        17 => "TIMESTAMP_SEC",
        18 => "TIMESTAMP_MS",
        19 => "TIMESTAMP",
        20 => "TIMESTAMP_NS",
        21 => "DECIMAL",
        22 => "FLOAT",
        23 => "DOUBLE",
        24 => "CHAR",
        25 => "VARCHAR",
        26 => "BLOB",
        27 => "INTERVAL",
        28 => "UTINYINT",
        29 => "USMALLINT",
        30 => "UINTEGER",
        31 => "UBIGINT",
        32 => "TIMESTAMP_TZ",
        34 => "TIME_TZ",
        36 => "BIT",
        37 => "STRING_LITERAL",
        38 => "INTEGER_LITERAL",
        39 => "VARINT",
        49 => "UHUGEINT",
        50 => "HUGEINT",
        51 => "POINTER",
        53 => "VALIDITY",
        54 => "UUID",
        100 => "STRUCT",
        101 => "LIST",
        102 => "MAP",
        103 => "TABLE",
        104 => "ENUM",
        105 => "AGGREGATE_STATE",
        106 => "LAMBDA",
        107 => "UNION",
        108 => "ARRAY",
        _ => "unknown",
    }
}

fn column_type_label(id: u64) -> &'static str {
    match id {
        0 => "standard",
        1 => "generated",
        _ => "unknown",
    }
}

fn compression_type_label(id: u64) -> &'static str {
    match id {
        0 => "AUTO",
        1 => "UNCOMPRESSED",
        2 => "CONSTANT",
        3 => "RLE",
        4 => "DICTIONARY",
        5 => "PFOR_DELTA",
        6 => "BITPACKING",
        7 => "FSST",
        8 => "CHIMP",
        9 => "PATAS",
        10 => "ALP",
        11 => "ALPRD",
        _ => "unknown",
    }
}

fn parse_column_definition(stream: &mut MetaStream<'_>) -> Result<ColumnEntry, ParseError> {
    let mut name = String::new();
    if stream.take_optional_field(100)? {
        name = stream.read_string()?;
    }
    expect_field(stream, 101)?;
    expect_field(stream, 100)?;
    let logical_type_id = stream.read_varint_u64()?;
    if stream.take_optional_field(101)? {
        let present = stream.read_bool()?;
        if present {
            return Err(ParseError::Stop("unsupported_extra_type_info".to_string()));
        }
    }
    let logical_type_end = stream.next_field()?;
    if logical_type_end != MESSAGE_TERMINATOR {
        return Err(ParseError::Stop(format!(
            "unsupported_logical_type_field_{logical_type_end}"
        )));
    }
    if stream.peek_field()? == 102 {
        return Err(ParseError::Stop(
            "unsupported_generated_column_expression".to_string(),
        ));
    }
    expect_field(stream, 103)?;
    let column_type_id = stream.read_varint_u64()?;
    expect_field(stream, 104)?;
    let compression_type_id = stream.read_varint_u64()?;
    if stream.peek_field()? == 105 {
        return Err(ParseError::Stop("unsupported_column_comment".to_string()));
    }
    if stream.peek_field()? == 106 {
        return Err(ParseError::Stop("unsupported_column_tags".to_string()));
    }
    let column_end = stream.next_field()?;
    if column_end != MESSAGE_TERMINATOR {
        return Err(ParseError::Stop(format!(
            "unsupported_column_field_{column_end}"
        )));
    }
    Ok(ColumnEntry {
        name,
        logical_type_id,
        column_type_id,
        compression_type_id,
    })
}

fn parse_column_list(
    stream: &mut MetaStream<'_>,
    columns: &mut Vec<ColumnEntry>,
    declared: &mut u64,
    truncated: &mut bool,
) -> Result<(), ParseError> {
    if stream.take_optional_field(100)? {
        let count = stream.read_varint_u64()?;
        *declared = count;
        if count > MAX_COLUMNS_PER_TABLE {
            *truncated = true;
            return Err(ParseError::Stop(format!("column_count_cap:{count}")));
        }
        for _ in 0..count {
            match parse_column_definition(stream) {
                Ok(column) => columns.push(column),
                Err(ParseError::Stop(reason)) => {
                    *truncated = true;
                    return Err(ParseError::Stop(reason));
                }
                Err(error) => return Err(error),
            }
        }
    }
    let end = stream.next_field()?;
    if end != MESSAGE_TERMINATOR {
        *truncated = true;
        return Err(ParseError::Stop(format!(
            "unsupported_column_list_field_{end}"
        )));
    }
    Ok(())
}

fn parse_schema_entry(
    stream: &mut MetaStream<'_>,
    catalog_type: u64,
) -> Result<EntryOutcome, ParseError> {
    expect_field(stream, 100)?;
    if !stream.read_bool()? {
        return Err(ParseError::Fatal(
            "DuckDB: null schema catalog entry".to_string(),
        ));
    }
    expect_field(stream, 100)?;
    let info_type = stream.read_varint_u64()?;
    if info_type != catalog_type {
        return Err(ParseError::Fatal(
            "DuckDB: schema catalog type mismatch".to_string(),
        ));
    }
    let mut catalog = None;
    if stream.take_optional_field(101)? {
        catalog = Some(stream.read_string()?);
    }
    let mut name = String::new();
    if stream.take_optional_field(102)? {
        name = stream.read_string()?;
    }
    if stream.take_optional_field(103)? {
        let _ = stream.read_bool()?;
    }
    if stream.take_optional_field(104)? {
        let _ = stream.read_bool()?;
    }
    expect_field(stream, 105)?;
    let _on_conflict = stream.read_varint_u64()?;
    if stream.take_optional_field(106)? {
        let _sql = stream.read_string()?;
    }
    if let Some(reason) = unsupported_optional_field(
        stream,
        &[
            (107, "unsupported_comment"),
            (108, "unsupported_tags"),
            (109, "unsupported_dependencies"),
        ],
    )? {
        let entry = CatalogEntry::Schema(SchemaEntry { name, catalog });
        return Ok(EntryOutcome::Stop {
            entry: Some(entry),
            reason,
            unsupported_entry_type: None,
        });
    }
    let schema_end = stream.next_field()?;
    if schema_end != MESSAGE_TERMINATOR {
        let entry = CatalogEntry::Schema(SchemaEntry { name, catalog });
        return Ok(EntryOutcome::Stop {
            entry: Some(entry),
            reason: format!("unsupported_schema_field_{schema_end}"),
            unsupported_entry_type: None,
        });
    }
    let entry_end = stream.next_field()?;
    if entry_end != MESSAGE_TERMINATOR {
        return Err(ParseError::Fatal(format!(
            "DuckDB: expected schema entry terminator, got {entry_end}"
        )));
    }
    Ok(EntryOutcome::Entry(CatalogEntry::Schema(SchemaEntry {
        name,
        catalog,
    })))
}

fn parse_meta_block_pointer(stream: &mut MetaStream<'_>) -> Result<(u64, u32), ParseError> {
    let mut raw_pointer = 0u64;
    let mut offset = 0u32;
    if stream.take_optional_field(100)? {
        raw_pointer = stream.read_varint_u64()?;
    }
    if stream.take_optional_field(101)? {
        let value = stream.read_varint_u64()?;
        offset = u32::try_from(value).map_err(|_| {
            ParseError::Fatal("DuckDB: meta block pointer offset overflow".to_string())
        })?;
    }
    let end = stream.next_field()?;
    if end != MESSAGE_TERMINATOR {
        return Err(ParseError::Stop(format!(
            "unsupported_meta_block_pointer_field_{end}"
        )));
    }
    Ok((raw_pointer, offset))
}

fn parse_block_pointer(stream: &mut MetaStream<'_>) -> Result<IndexPointer, ParseError> {
    expect_field(stream, 100)?;
    let block_id = stream.read_varint_i64()?;
    let mut offset = 0u32;
    if stream.take_optional_field(101)? {
        let value = stream.read_varint_u64()?;
        offset = u32::try_from(value)
            .map_err(|_| ParseError::Fatal("DuckDB: block pointer offset overflow".to_string()))?;
    }
    let end = stream.next_field()?;
    if end != MESSAGE_TERMINATOR {
        return Err(ParseError::Stop(format!(
            "unsupported_block_pointer_field_{end}"
        )));
    }
    Ok(IndexPointer { block_id, offset })
}

fn parse_table_entry(
    stream: &mut MetaStream<'_>,
    ctx: &CheckpointContext<'_>,
    catalog_type: u64,
) -> Result<EntryOutcome, ParseError> {
    expect_field(stream, 100)?;
    if !stream.read_bool()? {
        return Err(ParseError::Fatal(
            "DuckDB: null table catalog entry".to_string(),
        ));
    }
    expect_field(stream, 100)?;
    let info_type = stream.read_varint_u64()?;
    if info_type != catalog_type {
        return Err(ParseError::Fatal(
            "DuckDB: table catalog type mismatch".to_string(),
        ));
    }
    let mut catalog = None;
    if stream.take_optional_field(101)? {
        catalog = Some(stream.read_string()?);
    }
    let mut schema = String::new();
    if stream.take_optional_field(102)? {
        schema = stream.read_string()?;
    }
    let mut temporary = false;
    if stream.take_optional_field(103)? {
        temporary = stream.read_bool()?;
    }
    let mut internal = false;
    if stream.take_optional_field(104)? {
        internal = stream.read_bool()?;
    }
    expect_field(stream, 105)?;
    let _on_conflict = stream.read_varint_u64()?;
    if stream.take_optional_field(106)? {
        let _sql = stream.read_string()?;
    }
    if let Some(reason) = unsupported_optional_field(
        stream,
        &[
            (107, "unsupported_comment"),
            (108, "unsupported_tags"),
            (109, "unsupported_dependencies"),
        ],
    )? {
        return Ok(EntryOutcome::Stop {
            entry: None,
            reason,
            unsupported_entry_type: None,
        });
    }
    let mut name = String::new();
    if stream.take_optional_field(200)? {
        name = stream.read_string()?;
    }
    expect_field(stream, 201)?;
    let mut columns = Vec::new();
    let mut columns_declared = 0u64;
    let mut columns_truncated = false;
    let column_stop = match parse_column_list(
        stream,
        &mut columns,
        &mut columns_declared,
        &mut columns_truncated,
    ) {
        Ok(()) => None,
        Err(ParseError::Stop(reason)) => Some(reason),
        Err(error) => return Err(error),
    };
    let mut table = TableEntry {
        catalog,
        schema,
        name,
        temporary,
        internal,
        columns,
        columns_declared,
        columns_truncated,
        checkpoint: None,
    };
    if let Some(reason) = column_stop {
        table.columns_truncated = true;
        return Ok(EntryOutcome::Stop {
            entry: Some(CatalogEntry::Table(table)),
            reason,
            unsupported_entry_type: None,
        });
    }
    if stream.peek_field()? == 202 {
        return Ok(EntryOutcome::Stop {
            entry: Some(CatalogEntry::Table(table)),
            reason: "unsupported_constraints".to_string(),
            unsupported_entry_type: None,
        });
    }
    if stream.peek_field()? == 203 {
        return Ok(EntryOutcome::Stop {
            entry: Some(CatalogEntry::Table(table)),
            reason: "unsupported_table_query".to_string(),
            unsupported_entry_type: None,
        });
    }
    let table_info_end = stream.next_field()?;
    if table_info_end != MESSAGE_TERMINATOR {
        return Ok(EntryOutcome::Stop {
            entry: Some(CatalogEntry::Table(table)),
            reason: format!("unsupported_table_info_field_{table_info_end}"),
            unsupported_entry_type: None,
        });
    }
    expect_field(stream, 101)?;
    let (raw_pointer, pointer_offset) = match parse_meta_block_pointer(stream) {
        Ok(value) => value,
        Err(ParseError::Stop(reason)) => {
            return Ok(EntryOutcome::Stop {
                entry: Some(CatalogEntry::Table(table)),
                reason,
                unsupported_entry_type: None,
            });
        }
        Err(error) => return Err(error),
    };
    expect_field(stream, 102)?;
    let total_rows = stream.read_varint_u64()?;
    let mut index_pointers = Vec::new();
    let mut index_pointer_count_declared = 0u64;
    let index_pointers_truncated = false;
    if stream.take_optional_field(103)? {
        index_pointer_count_declared = stream.read_varint_u64()?;
        if index_pointer_count_declared > MAX_INDEX_POINTERS {
            let checkpoint = ctx
                .checkpoint_summary(
                    raw_pointer,
                    pointer_offset,
                    total_rows,
                    index_pointers,
                    index_pointer_count_declared,
                    true,
                )
                .map_err(ParseError::Fatal)?;
            table.checkpoint = Some(checkpoint);
            return Ok(EntryOutcome::Stop {
                entry: Some(CatalogEntry::Table(table)),
                reason: format!("index_pointer_count_cap:{index_pointer_count_declared}"),
                unsupported_entry_type: None,
            });
        }
        for _ in 0..index_pointer_count_declared {
            match parse_block_pointer(stream) {
                Ok(pointer) => index_pointers.push(pointer),
                Err(ParseError::Stop(reason)) => {
                    let checkpoint = ctx
                        .checkpoint_summary(
                            raw_pointer,
                            pointer_offset,
                            total_rows,
                            index_pointers,
                            index_pointer_count_declared,
                            true,
                        )
                        .map_err(ParseError::Fatal)?;
                    table.checkpoint = Some(checkpoint);
                    return Ok(EntryOutcome::Stop {
                        entry: Some(CatalogEntry::Table(table)),
                        reason,
                        unsupported_entry_type: None,
                    });
                }
                Err(error) => return Err(error),
            }
        }
    }
    if stream.peek_field()? == 104 {
        let checkpoint = ctx
            .checkpoint_summary(
                raw_pointer,
                pointer_offset,
                total_rows,
                index_pointers,
                index_pointer_count_declared,
                index_pointers_truncated,
            )
            .map_err(ParseError::Fatal)?;
        table.checkpoint = Some(checkpoint);
        return Ok(EntryOutcome::Stop {
            entry: Some(CatalogEntry::Table(table)),
            reason: "unsupported_index_storage_infos".to_string(),
            unsupported_entry_type: None,
        });
    }
    let checkpoint = ctx
        .checkpoint_summary(
            raw_pointer,
            pointer_offset,
            total_rows,
            index_pointers,
            index_pointer_count_declared,
            index_pointers_truncated,
        )
        .map_err(ParseError::Fatal)?;
    table.checkpoint = Some(checkpoint);
    let entry_end = stream.next_field()?;
    if entry_end != MESSAGE_TERMINATOR {
        return Ok(EntryOutcome::Stop {
            entry: Some(CatalogEntry::Table(table)),
            reason: format!("unsupported_table_entry_field_{entry_end}"),
            unsupported_entry_type: None,
        });
    }
    Ok(EntryOutcome::Entry(CatalogEntry::Table(table)))
}

fn parse_catalog_entry(
    stream: &mut MetaStream<'_>,
    ctx: &CheckpointContext<'_>,
) -> Result<EntryOutcome, ParseError> {
    expect_field(stream, 99)?;
    let catalog_type = stream.read_varint_u64()?;
    match catalog_type {
        1 => parse_table_entry(stream, ctx, catalog_type),
        2 => parse_schema_entry(stream, catalog_type),
        other => Ok(EntryOutcome::Stop {
            entry: None,
            reason: "unsupported_entry_type".to_string(),
            unsupported_entry_type: Some(other),
        }),
    }
}

fn push_catalog_entry(contents: &mut CatalogContents, entry: CatalogEntry) {
    match entry {
        CatalogEntry::Schema(schema) => contents.schemas.push(schema),
        CatalogEntry::Table(table) => contents.tables.push(table),
    }
    contents.entries_decoded = contents.entries_decoded.saturating_add(1);
}

fn parse_catalog_document(
    stream: &mut MetaStream<'_>,
    ctx: &CheckpointContext<'_>,
    contents: &mut CatalogContents,
) -> Result<(), ParseError> {
    expect_field(stream, 100)?;
    let declared = stream.read_varint_u64()?;
    contents.declared_entry_count = Some(declared);
    let to_read = declared.min(MAX_CATALOG_ENTRIES);
    for _ in 0..to_read {
        match parse_catalog_entry(stream, ctx)? {
            EntryOutcome::Entry(entry) => push_catalog_entry(contents, entry),
            EntryOutcome::Stop {
                entry,
                reason,
                unsupported_entry_type,
            } => {
                if let Some(entry) = entry {
                    push_catalog_entry(contents, entry);
                }
                contents.unsupported_entry_type = unsupported_entry_type;
                return Err(ParseError::Stop(reason));
            }
        }
    }
    if declared > MAX_CATALOG_ENTRIES {
        return Err(ParseError::Stop(format!(
            "catalog_entry_count_cap:{declared}"
        )));
    }
    let top_end = stream.next_field()?;
    if top_end != MESSAGE_TERMINATOR {
        return Err(ParseError::Stop(format!(
            "unsupported_top_level_field_{top_end}"
        )));
    }
    Ok(())
}

fn meta_pointer_json(raw: u64, offset: u32, block_present: bool, checksum_valid: bool) -> Value {
    let valid_raw = raw != INVALID_BLOCK;
    let (block_id, block_index) = split_meta_pointer(raw);
    json!({
        "raw": raw,
        "block_id": if valid_raw { Value::from(block_id) } else { Value::Null },
        "block_index": if valid_raw { Value::from(u64::from(block_index)) } else { Value::Null },
        "offset": offset,
        "block_present": block_present,
        "checksum_valid": checksum_valid,
    })
}

fn column_json(column: &ColumnEntry) -> Value {
    json!({
        "name": column.name,
        "logical_type_id": column.logical_type_id,
        "logical_type": logical_type_label(column.logical_type_id),
        "column_type_id": column.column_type_id,
        "column_type": column_type_label(column.column_type_id),
        "compression_type_id": column.compression_type_id,
        "compression_type": compression_type_label(column.compression_type_id),
    })
}

fn checkpoint_json(checkpoint: &TableCheckpoint) -> Value {
    json!({
        "table_pointer": {
            "raw": checkpoint.table_pointer_raw,
            "block_id": checkpoint.table_pointer_block_id,
            "block_index": u64::from(checkpoint.table_pointer_block_index),
            "offset": checkpoint.table_pointer_offset,
            "block_present": true,
            "checksum_valid": true,
        },
        "table_pointer_valid": true,
        "total_rows": checkpoint.total_rows,
        "index_pointer_count": checkpoint.index_pointers.len() as u64,
        "index_pointer_count_declared": checkpoint.index_pointer_count_declared,
        "index_pointers_truncated": checkpoint.index_pointers_truncated,
        "index_pointers": checkpoint
            .index_pointers
            .iter()
            .map(|pointer| json!({"block_id": pointer.block_id, "offset": pointer.offset}))
            .collect::<Vec<_>>(),
    })
}

fn catalog_version_supported(version_number: u64) -> bool {
    (64..=70).contains(&version_number)
}

struct CatalogReport {
    value: Value,
    parsed: bool,
    partial: bool,
}

fn parse_catalog(
    bytes: &[u8],
    version_number: u64,
    encrypted: bool,
    storage: &DatabaseHeader,
    metadata_block_size: usize,
) -> Result<CatalogReport, String> {
    let raw = storage.meta_block;
    let supported_version = catalog_version_supported(version_number);
    let value_builder = |status: &str,
                         parsed: bool,
                         truncated: bool,
                         reason: Option<String>,
                         contents: &mut CatalogContents,
                         block_present: bool,
                         checksum_valid: bool|
     -> Value {
        contents.schemas.sort_by(|left, right| {
            left.name
                .cmp(&right.name)
                .then_with(|| left.catalog.cmp(&right.catalog))
        });
        contents.tables.sort_by(|left, right| {
            left.schema
                .cmp(&right.schema)
                .then_with(|| left.name.cmp(&right.name))
                .then_with(|| left.catalog.cmp(&right.catalog))
                .then_with(|| left.columns.len().cmp(&right.columns.len()))
        });
        let schemas = contents
            .schemas
            .iter()
            .map(|schema| {
                json!({
                    "name": schema.name,
                    "catalog": schema.catalog,
                })
            })
            .collect::<Vec<_>>();
        let tables = contents
            .tables
            .iter()
            .map(|table| {
                json!({
                    "catalog": table.catalog,
                    "schema": table.schema,
                    "name": table.name,
                    "temporary": table.temporary,
                    "internal": table.internal,
                    "column_count": table.columns.len() as u64,
                    "columns_declared": table.columns_declared,
                    "columns_truncated": table.columns_truncated,
                    "columns": table.columns.iter().map(column_json).collect::<Vec<_>>(),
                    "checkpoint": table.checkpoint.as_ref().map(checkpoint_json).unwrap_or(Value::Null),
                })
            })
            .collect::<Vec<_>>();
        json!({
            "present": block_present,
            "parsed": parsed,
            "status": status,
            "supported_version": supported_version,
            "version_number": version_number,
            "meta_block": meta_pointer_json(raw, 0, block_present, checksum_valid),
            "declared_entry_count": contents.declared_entry_count,
            "entries_decoded": contents.entries_decoded,
            "truncated": truncated,
            "truncation_reason": reason,
            "unsupported_entry_type": contents.unsupported_entry_type,
            "schemas": schemas,
            "tables": tables,
        })
    };

    let mut contents = CatalogContents {
        declared_entry_count: None,
        entries_decoded: 0,
        schemas: Vec::new(),
        tables: Vec::new(),
        unsupported_entry_type: None,
    };

    if raw == INVALID_BLOCK {
        let value = value_builder("absent", false, false, None, &mut contents, false, false);
        return Ok(CatalogReport {
            value,
            parsed: false,
            partial: false,
        });
    }
    if !supported_version {
        let value = value_builder(
            "unsupported_version",
            false,
            false,
            Some(format!("unsupported_catalog_version:{version_number}")),
            &mut contents,
            false,
            false,
        );
        return Ok(CatalogReport {
            value,
            parsed: false,
            partial: false,
        });
    }
    if encrypted {
        let value = value_builder(
            "unsupported_encrypted",
            false,
            false,
            Some("encrypted_database".to_string()),
            &mut contents,
            false,
            false,
        );
        return Ok(CatalogReport {
            value,
            parsed: false,
            partial: false,
        });
    }
    let (block_id, block_index) = split_meta_pointer(raw);
    if u64::from(block_index) >= METADATA_BLOCKS_PER_BLOCK || block_id >= storage.block_count {
        let value = value_builder(
            "pointer_out_of_range",
            false,
            false,
            Some("meta_block_pointer_out_of_range".to_string()),
            &mut contents,
            false,
            false,
        );
        return Ok(CatalogReport {
            value,
            parsed: false,
            partial: false,
        });
    }
    let mut stream =
        match MetaStream::new(bytes, storage.block_count, storage.block_alloc_size, raw, 0) {
            Ok(stream) => stream,
            Err(ParseError::Fatal(message)) => return Err(message),
            Err(ParseError::Stop(reason)) => {
                let value = value_builder(
                    "pointer_out_of_range",
                    false,
                    false,
                    Some(reason),
                    &mut contents,
                    false,
                    false,
                );
                return Ok(CatalogReport {
                    value,
                    parsed: false,
                    partial: false,
                });
            }
        };
    let ctx = CheckpointContext {
        bytes,
        block_count: storage.block_count,
        block_alloc_size: storage.block_alloc_size,
        metadata_block_size,
    };
    match parse_catalog_document(&mut stream, &ctx, &mut contents) {
        Ok(()) => {
            let value = value_builder("parsed", true, false, None, &mut contents, true, true);
            Ok(CatalogReport {
                value,
                parsed: true,
                partial: false,
            })
        }
        Err(ParseError::Stop(reason)) => {
            let value = value_builder(
                "partial",
                false,
                true,
                Some(reason),
                &mut contents,
                true,
                true,
            );
            Ok(CatalogReport {
                value,
                parsed: false,
                partial: true,
            })
        }
        Err(ParseError::Fatal(message)) => Err(message),
    }
}

struct FreeListReport {
    value: Value,
    parsed: bool,
}

struct FreeListData {
    entries: Vec<u64>,
    entries_declared: u64,
    entries_truncated: bool,
    multi_use: Vec<(u64, u32)>,
    multi_use_declared: u64,
    multi_use_truncated: bool,
    metadata_blocks: Vec<(u64, u64)>,
    metadata_blocks_declared: u64,
    metadata_blocks_truncated: bool,
}

impl FreeListData {
    fn new() -> Self {
        FreeListData {
            entries: Vec::new(),
            entries_declared: 0,
            entries_truncated: false,
            multi_use: Vec::new(),
            multi_use_declared: 0,
            multi_use_truncated: false,
            metadata_blocks: Vec::new(),
            metadata_blocks_declared: 0,
            metadata_blocks_truncated: false,
        }
    }
}

fn free_list_pointer_json(raw: u64, block_present: bool, checksum_valid: bool) -> Value {
    meta_pointer_json(raw, 0, block_present, checksum_valid)
}

fn parse_free_list(
    bytes: &[u8],
    storage: &DatabaseHeader,
    encrypted: bool,
) -> Result<FreeListReport, String> {
    let raw = storage.free_list;
    let build_absent = |status: &str,
                        block_present: bool,
                        checksum_valid: bool,
                        data: &FreeListData| {
        json!({
            "status": status,
            "parsed": status == "parsed",
            "partial": status == "partial",
            "pointer": free_list_pointer_json(raw, block_present, checksum_valid),
            "entry_count": data.entries.len() as u64,
            "entry_count_declared": data.entries_declared,
            "entries": data.entries,
            "entries_truncated": data.entries_truncated,
            "multi_use_count": data.multi_use.len() as u64,
            "multi_use_count_declared": data.multi_use_declared,
            "multi_use_blocks": data
                .multi_use
                .iter()
                .map(|(block_id, usage_count)| json!({"block_id": block_id, "usage_count": usage_count}))
                .collect::<Vec<_>>(),
            "multi_use_truncated": data.multi_use_truncated,
            "metadata_block_count": data.metadata_blocks.len() as u64,
            "metadata_block_count_declared": data.metadata_blocks_declared,
            "metadata_blocks": data
                .metadata_blocks
                .iter()
                .map(|(block_id, free_mask)| json!({"block_id": block_id, "free_mask": free_mask}))
                .collect::<Vec<_>>(),
            "metadata_blocks_truncated": data.metadata_blocks_truncated,
            "truncated": data.entries_truncated
                || data.multi_use_truncated
                || data.metadata_blocks_truncated,
        })
    };
    let mut data = FreeListData::new();
    if raw == 0 || raw == INVALID_BLOCK {
        let value = build_absent("absent", false, false, &data);
        return Ok(FreeListReport {
            value,
            parsed: false,
        });
    }
    if encrypted {
        let value = build_absent("unsupported_encrypted", false, false, &data);
        return Ok(FreeListReport {
            value,
            parsed: false,
        });
    }
    let (block_id, block_index) = split_meta_pointer(raw);
    if u64::from(block_index) >= METADATA_BLOCKS_PER_BLOCK || block_id >= storage.block_count {
        let value = build_absent("pointer_out_of_range", false, false, &data);
        return Ok(FreeListReport {
            value,
            parsed: false,
        });
    }
    let mut stream =
        match MetaStream::new(bytes, storage.block_count, storage.block_alloc_size, raw, 0) {
            Ok(stream) => stream,
            Err(ParseError::Fatal(message)) => return Err(message),
            Err(ParseError::Stop(reason)) => {
                let value = json!({
                    "status": "partial",
                    "parsed": false,
                    "partial": true,
                    "pointer": free_list_pointer_json(raw, false, false),
                    "truncation_reason": reason,
                    "entry_count": 0,
                    "entry_count_declared": 0,
                    "entries": [],
                    "entries_truncated": false,
                    "multi_use_count": 0,
                    "multi_use_count_declared": 0,
                    "multi_use_blocks": [],
                    "multi_use_truncated": false,
                    "metadata_block_count": 0,
                    "metadata_block_count_declared": 0,
                    "metadata_blocks": [],
                    "metadata_blocks_truncated": false,
                    "truncated": true,
                });
                return Ok(FreeListReport {
                    value,
                    parsed: false,
                });
            }
        };
    let result = parse_free_list_body(&mut stream, storage, &mut data);
    match result {
        Ok(()) => {
            data.entries.sort_unstable();
            data.multi_use.sort_by_key(|(block_id, _)| *block_id);
            data.metadata_blocks.sort_by_key(|(block_id, _)| *block_id);
            let value = build_absent("parsed", true, true, &data);
            Ok(FreeListReport {
                value,
                parsed: true,
            })
        }
        Err(ParseError::Stop(reason)) => {
            data.entries.sort_unstable();
            data.multi_use.sort_by_key(|(block_id, _)| *block_id);
            data.metadata_blocks.sort_by_key(|(block_id, _)| *block_id);
            let mut value = build_absent("partial", true, true, &data);
            if let Value::Object(object) = &mut value {
                object.insert("truncation_reason".to_string(), Value::String(reason));
            }
            Ok(FreeListReport {
                value,
                parsed: false,
            })
        }
        Err(ParseError::Fatal(message)) => Err(message),
    }
}

fn parse_free_list_body(
    stream: &mut MetaStream<'_>,
    storage: &DatabaseHeader,
    data: &mut FreeListData,
) -> Result<(), ParseError> {
    data.entries_declared = stream.read_u64()?;
    if data.entries_declared > MAX_FREE_LIST_ENTRIES {
        data.entries_truncated = true;
        return Err(ParseError::Stop(format!(
            "free_list_entry_count_cap:{}",
            data.entries_declared
        )));
    }
    for _ in 0..data.entries_declared {
        let block_id = stream.read_u64()? as i64;
        if block_id < 0 || (block_id as u64) >= storage.block_count {
            return Err(ParseError::Fatal(
                "DuckDB: free list block id out of range".to_string(),
            ));
        }
        data.entries.push(block_id as u64);
    }
    data.multi_use_declared = stream.read_u64()?;
    if data.multi_use_declared > MAX_MULTI_USE_ENTRIES {
        data.multi_use_truncated = true;
        return Err(ParseError::Stop(format!(
            "multi_use_entry_count_cap:{}",
            data.multi_use_declared
        )));
    }
    for _ in 0..data.multi_use_declared {
        let block_id = stream.read_u64()? as i64;
        let usage_count = stream.read_u32()?;
        if block_id < 0 || (block_id as u64) >= storage.block_count {
            return Err(ParseError::Fatal(
                "DuckDB: multi-use block id out of range".to_string(),
            ));
        }
        data.multi_use.push((block_id as u64, usage_count));
    }
    data.metadata_blocks_declared = stream.read_u64()?;
    if data.metadata_blocks_declared > MAX_METADATA_TABLE_ENTRIES {
        data.metadata_blocks_truncated = true;
        return Err(ParseError::Stop(format!(
            "metadata_block_table_cap:{}",
            data.metadata_blocks_declared
        )));
    }
    for _ in 0..data.metadata_blocks_declared {
        let block_id = stream.read_u64()? as i64;
        let free_mask = stream.read_u64()?;
        if block_id < 0 || (block_id as u64) >= storage.block_count {
            return Err(ParseError::Fatal(
                "DuckDB: metadata block id out of range".to_string(),
            ));
        }
        data.metadata_blocks.push((block_id as u64, free_mask));
    }
    Ok(())
}

/// Parse a DuckDB database file's header, storage metadata, free list and
/// bounded catalog checkpoint metadata.
pub fn parse_duckdb(bytes: &[u8]) -> Result<Value, String> {
    if bytes.len() < 12 {
        return Err("DuckDB: file is too small for the main header".to_string());
    }
    if bytes.get(8..12) != Some(b"DUCK") {
        return Err("DuckDB: missing DUCK magic at offset 8".to_string());
    }
    let needed_main = 8 + 168;
    if bytes.len() < needed_main {
        return Err(format!(
            "DuckDB: truncated main header (need {needed_main} bytes, have {})",
            bytes.len()
        ));
    }
    let version_number = read_u64(bytes, 12)?;
    if version_number == 0 {
        return Err("DuckDB: invalid storage version 0".to_string());
    }
    let mut flags = Vec::new();
    for index in 0..4usize {
        flags.push(Value::from(read_u64(bytes, 20 + index * 8)?));
    }
    let flag0 = read_u64(bytes, 20)?;
    let encrypted = flag0 & 1 != 0;
    let library_git_desc = fixed_string(bytes, 52, 32)?;
    let library_git_hash = fixed_string(bytes, 84, 32)?;
    let encryption_metadata = bytes
        .get(116..124)
        .ok_or_else(|| "DuckDB: truncated encryption metadata".to_string())?;
    let db_identifier = bytes
        .get(124..140)
        .ok_or_else(|| "DuckDB: truncated database identifier".to_string())?;
    let encrypted_canary = bytes
        .get(140..148)
        .ok_or_else(|| "DuckDB: truncated encrypted canary".to_string())?;
    let canary_iv = bytes
        .get(148..160)
        .ok_or_else(|| "DuckDB: truncated canary IV".to_string())?;
    let canary_tag = bytes
        .get(160..176)
        .ok_or_else(|| "DuckDB: truncated canary tag".to_string())?;

    if bytes.len() < FIRST_DATABASE_HEADER + BLOCK_HEADER_SIZE + DATABASE_HEADER_FIELDS {
        return Err("DuckDB: truncated database header slots".to_string());
    }
    let first = parse_database_header(bytes, FIRST_DATABASE_HEADER);
    let second = parse_database_header(bytes, SECOND_DATABASE_HEADER);
    let candidates: Vec<(usize, &DatabaseHeader)> = [first.as_ref(), second.as_ref()]
        .into_iter()
        .enumerate()
        .filter_map(|(index, header)| {
            header
                .filter(|header| header.valid)
                .map(|header| (index, header))
        })
        .collect();
    let active = candidates
        .into_iter()
        .max_by_key(|(index, header)| (header.iteration, if *index == 1 { 1 } else { 0 }))
        .map(|(index, header)| (index, header.clone()));
    let (active_name, storage) = match active {
        Some((index, header)) => (Some(if index == 0 { "h1" } else { "h2" }), Some(header)),
        None => {
            return Err(
                "DuckDB: neither database header slot is valid (block allocation/vector size)"
                    .to_string(),
            );
        }
    };
    let block_alloc_size = storage
        .as_ref()
        .map(|header| header.block_alloc_size)
        .unwrap_or(DEFAULT_BLOCK_ALLOC_SIZE);
    let file_block_bytes = bytes.len().saturating_sub(BLOCK_REGION_OFFSET);
    let file_blocks = (file_block_bytes as u64)
        .checked_div(block_alloc_size)
        .unwrap_or(0);
    let block_count_matches_file = storage
        .as_ref()
        .map(|header| header.block_count == file_blocks)
        .unwrap_or(false);
    let main_checksum_stored = read_u64(bytes, 0)?;
    let main_checksum_computed = duckdb_checksum(
        bytes
            .get(BLOCK_HEADER_SIZE..MAIN_HEADER_SIZE)
            .ok_or_else(|| "DuckDB: truncated main header checksum region".to_string())?,
    )?;
    let active_storage = storage
        .as_ref()
        .ok_or_else(|| "DuckDB: no active database header".to_string())?;
    let metadata_block_size = metadata_block_size(active_storage.block_alloc_size)?;
    let catalog_report = parse_catalog(
        bytes,
        version_number,
        encrypted,
        active_storage,
        metadata_block_size,
    )?;
    let free_list_report = parse_free_list(bytes, active_storage, encrypted)?;

    let mut header = Map::new();
    header.insert("magic".to_string(), Value::String("DUCK".to_string()));
    header.insert("magic_valid".to_string(), Value::Bool(true));
    header.insert("magic_offset".to_string(), Value::from(8u64));
    header.insert("version_number".to_string(), Value::from(version_number));
    header.insert(
        "version_label".to_string(),
        Value::String(version_label(version_number).to_string()),
    );
    header.insert("flags".to_string(), Value::Array(flags));
    header.insert("encrypted".to_string(), Value::Bool(encrypted));
    header.insert(
        "library_git_desc".to_string(),
        Value::String(library_git_desc),
    );
    header.insert(
        "library_git_hash".to_string(),
        Value::String(library_git_hash),
    );
    header.insert(
        "encryption_metadata".to_string(),
        Value::String(hex_lower(encryption_metadata)),
    );
    header.insert(
        "database_identifier".to_string(),
        Value::String(hex_lower(db_identifier)),
    );
    header.insert(
        "encrypted_canary".to_string(),
        Value::String(hex_lower(encrypted_canary)),
    );
    header.insert("canary_iv".to_string(), Value::String(hex_lower(canary_iv)));
    header.insert(
        "canary_tag".to_string(),
        Value::String(hex_lower(canary_tag)),
    );
    header.insert(
        "checksum_stored".to_string(),
        Value::from(main_checksum_stored),
    );
    header.insert(
        "checksum_computed".to_string(),
        Value::from(main_checksum_computed),
    );
    header.insert(
        "checksum_valid".to_string(),
        Value::Bool(main_checksum_stored == main_checksum_computed),
    );

    let storage_value = match &storage {
        Some(header) => json!({
            "iteration": header.iteration,
            "meta_block": header.meta_block,
            "free_list": free_list_value(header.free_list),
            "block_count": header.block_count,
            "block_alloc_size": header.block_alloc_size,
            "vector_size": header.vector_size,
            "storage_compatibility": header.storage_compatibility,
            "storage_compatibility_label": storage_compatibility_label(header.storage_compatibility),
            "file_size": bytes.len() as u64,
            "block_region_offset": BLOCK_REGION_OFFSET as u64,
            "file_blocks": file_blocks,
            "block_count_matches_file": block_count_matches_file,
            "encrypted": encrypted,
        }),
        None => json!({
            "file_size": bytes.len() as u64,
            "block_region_offset": BLOCK_REGION_OFFSET as u64,
            "file_blocks": file_blocks,
            "block_alloc_size_default": DEFAULT_BLOCK_ALLOC_SIZE,
            "encrypted": encrypted,
        }),
    };

    Ok(json!({
        "format": "duckdb",
        "header": Value::Object(header),
        "database_headers": Value::Array(vec![
            database_header_json("h1", FIRST_DATABASE_HEADER, &first),
            database_header_json("h2", SECOND_DATABASE_HEADER, &second),
        ]),
        "active_header": active_name,
        "storage": storage_value,
        "free_list": free_list_report.value,
        "catalog": catalog_report.value,
        "scope": {
            "catalog_parsed": catalog_report.parsed,
            "catalog_partial": catalog_report.partial,
            "free_list_parsed": free_list_report.parsed,
            "checkpoint_metadata_parsed": catalog_report.parsed || free_list_report.parsed,
            "note": "bounded main/dual headers, metadata checksums, free-list checkpoint and catalog entries (schemas, tables, columns, table checkpoint pointers) only; row-group payloads, table data blocks and column data are not decoded",
        },
    }))
}

#[cfg(test)]
#[path = "../../tests/unit/diff/duckdb.rs"]
mod tests;
