//! Bounded parser for the DuckDB single-file storage header.
//!
//! Scope: validates the `DUCK` magic at file offset 8, decodes the main header
//! (version, flags, git description/hash, encryption metadata) and the two
//! database header slots at offsets 4096 and 8192 (iteration, meta block, free
//! list, block count, block allocation size, vector size and storage
//! compatibility version). The catalog/checkpoint block payload is not decoded.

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
            object.insert("iteration".to_string(), Value::from(header.iteration));
            object.insert("meta_block".to_string(), Value::from(header.meta_block));
            object.insert(
                "free_list".to_string(),
                if header.free_list == INVALID_BLOCK {
                    Value::Null
                } else {
                    Value::from(header.free_list)
                },
            );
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

/// Parse a DuckDB database file's header and storage metadata.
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

    let storage_value = match &storage {
        Some(header) => json!({
            "iteration": header.iteration,
            "meta_block": header.meta_block,
            "free_list": if header.free_list == INVALID_BLOCK { Value::Null } else { Value::from(header.free_list) },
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
        "scope": {
            "catalog_parsed": false,
            "note": "bounded main-header and block-storage metadata only; catalog/checkpoint blocks and column data are not decoded",
        },
    }))
}

#[cfg(test)]
#[path = "../../tests/unit/diff/duckdb.rs"]
mod tests;
