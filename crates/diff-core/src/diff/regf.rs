//! Bounded parser for Windows Registry hive files (REGF).
//!
//! Parses the 4096-byte base block, validates and walks `hbin` blocks and
//! allocated cells, and iteratively traverses the key tree from the root key.
//! NK (key), VK (value) and SK (security) cells are decoded with explicit
//! depth, key, value and byte caps and cycle detection; malformed or truncated
//! input returns an error so the engine can fall back to a binary comparison.
//! Big-data (`db`) cells are reassembled from their bounded segment list with
//! segment count/length validation. Transaction-log and backup hives expose
//! role metadata; transaction logs without usable hive bins return their
//! bounded base-block metadata with an explicit `metadata_only` marker.

use crate::diff::cfb::filetime_to_iso;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet, hash_map::Entry};
use std::fmt::Write as _;

const HEADER_SIZE: usize = 4096;
const HBIN_HEADER_SIZE: usize = 32;
const MAX_HBINS: usize = 65_536;
const MAX_KEYS: usize = 50_000;
const MAX_VALUES: usize = 100_000;
const MAX_DEPTH: usize = 64;
const MAX_SUBKEY_LIST_DEPTH: usize = 8;
const MAX_SUBKEY_ENTRIES: usize = 100_000;
const MAX_NAME_BYTES: usize = 4096;
const MAX_VALUE_DATA_BYTES: usize = 8 * 1024 * 1024;
const MAX_TOTAL_VALUE_BYTES: usize = 64 * 1024 * 1024;
const MAX_SECURITY_DESCRIPTOR_BYTES: usize = 1024 * 1024;
const BIG_DATA_SEGMENT_SIZE: usize = 16_344;
const MAX_BIG_DATA_SEGMENTS: usize = 4096;
const MAX_HBIN_DATA_SIZE: usize = 256 * 1024 * 1024;

/// Detection helper: REGF base block signature.
pub(crate) fn is_regf_header(bytes: &[u8]) -> bool {
    bytes.starts_with(b"regf")
}

fn read_u16(data: &[u8], pos: usize) -> Option<u16> {
    let end = pos.checked_add(2)?;
    let raw = data.get(pos..end)?;
    Some(u16::from_le_bytes([raw[0], raw[1]]))
}

fn read_u32(data: &[u8], pos: usize) -> Option<u32> {
    let end = pos.checked_add(4)?;
    let raw = data.get(pos..end)?;
    Some(u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]))
}

fn read_i32(data: &[u8], pos: usize) -> Option<i32> {
    read_u32(data, pos).map(|value| value as i32)
}

fn read_u64(data: &[u8], pos: usize) -> Option<u64> {
    let end = pos.checked_add(8)?;
    let raw = data.get(pos..end)?;
    Some(u64::from_le_bytes([
        raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
    ]))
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

fn decode_utf16le(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .collect();
    String::from_utf16_lossy(&units)
}

fn decode_utf16le_z(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .map_while(|unit| if unit == 0 { None } else { Some(unit) })
        .collect();
    String::from_utf16_lossy(&units)
}

fn decode_ansi(bytes: &[u8]) -> String {
    bytes.iter().map(|&byte| char::from(byte)).collect()
}

fn decode_multi_sz(bytes: &[u8]) -> Vec<String> {
    let mut strings = Vec::new();
    let mut current = Vec::new();
    for pair in bytes.as_chunks::<2>().0 {
        let unit = u16::from_le_bytes(*pair);
        if unit == 0 {
            if current.is_empty() {
                break;
            }
            strings.push(String::from_utf16_lossy(&current));
            current.clear();
        } else {
            current.push(unit);
        }
    }
    if !current.is_empty() {
        strings.push(String::from_utf16_lossy(&current));
    }
    strings
}

#[derive(Clone, Copy)]
struct Hbin {
    start: usize,
    size: usize,
}

fn parse_hbins(bytes: &[u8], hive_data_size: usize) -> Result<Vec<Hbin>, String> {
    let data_end = HEADER_SIZE
        .checked_add(hive_data_size)
        .ok_or_else(|| "regf: hive data size overflow".to_string())?;
    if data_end > bytes.len() {
        return Err("regf: truncated hive bins data".to_string());
    }
    if hive_data_size == 0 {
        return Err("regf: empty hive bins data".to_string());
    }
    if hive_data_size > MAX_HBIN_DATA_SIZE {
        return Err("regf: hive bins data size exceeds limit".to_string());
    }
    let mut hbins = Vec::new();
    let mut pos = 0usize;
    while pos < hive_data_size {
        if hbins.len() >= MAX_HBINS {
            return Err("regf: hive bin count exceeds limit".to_string());
        }
        let header_end = pos
            .checked_add(HBIN_HEADER_SIZE)
            .ok_or_else(|| "regf: hive bin offset overflow".to_string())?;
        if header_end > hive_data_size {
            return Err("regf: truncated hbin header".to_string());
        }
        let absolute = HEADER_SIZE + pos;
        if bytes.get(absolute..absolute + 4) != Some(b"hbin") {
            return Err(format!("regf: invalid hbin signature at offset {pos:#x}"));
        }
        let recorded_offset = read_u32(bytes, absolute + 4)
            .ok_or_else(|| "regf: truncated hbin offset field".to_string())?;
        if recorded_offset as usize != pos {
            return Err(format!(
                "regf: hbin offset {recorded_offset:#x} does not match position {pos:#x}"
            ));
        }
        let size = read_u32(bytes, absolute + 8)
            .ok_or_else(|| "regf: truncated hbin size field".to_string())?
            as usize;
        if size < 4096 || !size.is_multiple_of(4096) {
            return Err(format!("regf: invalid hbin size {size} at offset {pos:#x}"));
        }
        let bin_end = pos
            .checked_add(size)
            .ok_or_else(|| "regf: hbin size overflow".to_string())?;
        if bin_end > hive_data_size {
            return Err(format!(
                "regf: hbin at {pos:#x} extends past hive data size"
            ));
        }
        // Validate the cell chain inside the hive bin.
        let mut cell_pos = pos + HBIN_HEADER_SIZE;
        while cell_pos < bin_end {
            let cell_absolute = HEADER_SIZE + cell_pos;
            let raw_size = read_i32(bytes, cell_absolute)
                .ok_or_else(|| "regf: truncated cell size".to_string())?;
            let cell_size = raw_size.unsigned_abs() as usize;
            if cell_size < 8 || !cell_size.is_multiple_of(8) {
                return Err(format!(
                    "regf: invalid cell size {raw_size} at offset {cell_pos:#x}"
                ));
            }
            let next = cell_pos
                .checked_add(cell_size)
                .ok_or_else(|| "regf: cell size overflow".to_string())?;
            if next > bin_end {
                return Err(format!(
                    "regf: cell at {cell_pos:#x} extends past hbin boundary"
                ));
            }
            cell_pos = next;
        }
        hbins.push(Hbin { start: pos, size });
        pos = bin_end;
    }
    if hbins.is_empty() {
        return Err("regf: no hive bins".to_string());
    }
    Ok(hbins)
}

#[derive(Clone, Copy)]
struct Cell<'a> {
    data: &'a [u8],
}

fn cell_at<'a>(
    bytes: &'a [u8],
    hbins: &[Hbin],
    offset: u32,
    require_allocated: bool,
) -> Result<Cell<'a>, String> {
    let rel = offset as usize;
    let mut low = 0usize;
    let mut high = hbins.len();
    while low < high {
        let mid = low + (high - low) / 2;
        let bin = hbins[mid];
        if rel < bin.start {
            high = mid;
        } else if rel >= bin.start + bin.size {
            low = mid + 1;
        } else {
            let absolute_cell = HEADER_SIZE
                .checked_add(rel)
                .ok_or_else(|| "regf: cell offset overflow".to_string())?;
            if rel < bin.start + HBIN_HEADER_SIZE {
                return Err(format!(
                    "regf: cell offset {offset:#x} points into hbin header"
                ));
            }
            let raw_size = read_i32(bytes, absolute_cell)
                .ok_or_else(|| "regf: truncated cell size".to_string())?;
            let size = raw_size.unsigned_abs() as usize;
            if size < 8 || !size.is_multiple_of(8) {
                return Err(format!("regf: invalid cell size at offset {offset:#x}"));
            }
            let end_rel = rel
                .checked_add(size)
                .ok_or_else(|| "regf: cell size overflow".to_string())?;
            if end_rel > bin.start + bin.size {
                return Err(format!(
                    "regf: cell at offset {offset:#x} crosses its hbin boundary"
                ));
            }
            let allocated = raw_size < 0;
            if require_allocated && !allocated {
                return Err(format!("regf: referenced cell at {offset:#x} is free"));
            }
            let data_start = absolute_cell + 4;
            let data_end = absolute_cell + size;
            let data = bytes
                .get(data_start..data_end)
                .ok_or_else(|| "regf: truncated cell data".to_string())?;
            return Ok(Cell { data });
        }
    }
    Err(format!(
        "regf: cell offset {offset:#x} is outside hive bins"
    ))
}

fn key_flags(value: u16) -> Vec<&'static str> {
    let mut names = Vec::new();
    for (bit, label) in [
        (0x0001u16, "volatile"),
        (0x0002, "hive-exit"),
        (0x0004, "hive-entry"),
        (0x0008, "no-delete"),
        (0x0010, "symlink"),
        (0x0020, "compressed-name"),
        (0x0040, "predefined-handle"),
    ] {
        if value & bit != 0 {
            names.push(label);
        }
    }
    names
}

fn file_type_label(value: u32) -> &'static str {
    match value {
        0 => "primary",
        1 => "backup",
        2 => "transaction-log-old",
        3 => "transaction-log-new",
        4 => "external",
        5 => "transaction-log",
        _ => "unknown",
    }
}

fn is_transaction_log_type(value: u32) -> bool {
    matches!(value, 2 | 3 | 5)
}

fn value_type_name(value: u32) -> String {
    match value {
        0 => "REG_NONE".to_string(),
        1 => "REG_SZ".to_string(),
        2 => "REG_EXPAND_SZ".to_string(),
        3 => "REG_BINARY".to_string(),
        4 => "REG_DWORD".to_string(),
        5 => "REG_DWORD_BIG_ENDIAN".to_string(),
        6 => "REG_LINK".to_string(),
        7 => "REG_MULTI_SZ".to_string(),
        8 => "REG_RESOURCE_LIST".to_string(),
        9 => "REG_FULL_RESOURCE_DESCRIPTOR".to_string(),
        10 => "REG_RESOURCE_REQUIREMENTS_LIST".to_string(),
        11 => "REG_QWORD".to_string(),
        other => format!("REG_UNKNOWN_{other}"),
    }
}

fn binary_value(data: &[u8]) -> Value {
    let preview_len = data.len().min(32);
    json!({
        "size": data.len() as u64,
        "sha256": sha256_hex(data),
        "hex_preview": hex_lower(&data[..preview_len]),
    })
}

fn decode_value_data(type_id: u32, data: &[u8]) -> Value {
    match type_id {
        1 | 2 | 6 => Value::String(decode_utf16le_z(data)),
        7 => Value::Array(
            decode_multi_sz(data)
                .into_iter()
                .map(Value::String)
                .collect(),
        ),
        4 if data.len() >= 4 => {
            let raw = &data[..4];
            Value::from(u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]))
        }
        5 if data.len() >= 4 => {
            let raw = &data[..4];
            Value::from(u32::from_be_bytes([raw[0], raw[1], raw[2], raw[3]]))
        }
        11 if data.len() >= 8 => {
            let raw = &data[..8];
            Value::from(u64::from_le_bytes([
                raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
            ]))
        }
        _ => binary_value(data),
    }
}

fn parse_nk_name(cell: &Cell<'_>) -> Result<(String, u16, usize), String> {
    let data = cell.data;
    if data.get(0..2) != Some(b"nk") {
        return Err("regf: expected nk cell".to_string());
    }
    let flags = read_u16(data, 2).ok_or_else(|| "regf: truncated nk flags".to_string())?;
    let name_len =
        read_u16(data, 72).ok_or_else(|| "regf: truncated nk name length".to_string())? as usize;
    if name_len > MAX_NAME_BYTES {
        return Err(format!("regf: key name length {name_len} exceeds limit"));
    }
    let available = data
        .len()
        .checked_sub(76)
        .ok_or_else(|| "regf: truncated nk header".to_string())?;
    if name_len > available {
        return Err("regf: key name extends past cell".to_string());
    }
    let raw = &data[76..76 + name_len];
    let name = if flags & 0x0020 != 0 {
        decode_ansi(raw)
    } else {
        decode_utf16le(raw)
    };
    Ok((name, flags, name_len))
}

fn collect_subkey_list(
    bytes: &[u8],
    hbins: &[Hbin],
    list_offset: u32,
    depth: usize,
    visited_lists: &mut HashSet<u32>,
    out: &mut Vec<u32>,
) -> Result<(), String> {
    if depth > MAX_SUBKEY_LIST_DEPTH {
        return Err("regf: subkey list nesting exceeds limit".to_string());
    }
    if out.len() > MAX_SUBKEY_ENTRIES {
        return Err("regf: subkey entry count exceeds limit".to_string());
    }
    if !visited_lists.insert(list_offset) {
        return Err(format!(
            "regf: cycle in subkey list at offset {list_offset:#x}"
        ));
    }
    let cell = cell_at(bytes, hbins, list_offset, true)?;
    let data = cell.data;
    if data.len() < 4 {
        return Err("regf: truncated subkey list".to_string());
    }
    let signature = data.get(0..2).unwrap_or(&[]);
    let count =
        read_u16(data, 2).ok_or_else(|| "regf: truncated subkey count".to_string())? as usize;
    if count > MAX_SUBKEY_ENTRIES {
        return Err("regf: subkey count exceeds limit".to_string());
    }
    match signature {
        b"lf" | b"lh" => {
            let needed = count
                .checked_mul(8)
                .and_then(|bytes| bytes.checked_add(4))
                .ok_or_else(|| "regf: subkey list size overflow".to_string())?;
            if needed > data.len() {
                return Err("regf: truncated lf/lh subkey list".to_string());
            }
            for index in 0..count {
                if let Some(offset) = read_u32(data, 4 + index * 8) {
                    out.push(offset);
                }
            }
        }
        b"li" => {
            let needed = count
                .checked_mul(4)
                .and_then(|bytes| bytes.checked_add(4))
                .ok_or_else(|| "regf: subkey list size overflow".to_string())?;
            if needed > data.len() {
                return Err("regf: truncated li subkey list".to_string());
            }
            for index in 0..count {
                if let Some(offset) = read_u32(data, 4 + index * 4) {
                    out.push(offset);
                }
            }
        }
        b"ri" => {
            let needed = count
                .checked_mul(4)
                .and_then(|bytes| bytes.checked_add(4))
                .ok_or_else(|| "regf: subkey list size overflow".to_string())?;
            if needed > data.len() {
                return Err("regf: truncated ri subkey list".to_string());
            }
            for index in 0..count {
                if let Some(offset) = read_u32(data, 4 + index * 4) {
                    collect_subkey_list(bytes, hbins, offset, depth + 1, visited_lists, out)?;
                }
            }
        }
        _ => {
            return Err(format!(
                "regf: unknown subkey list signature {:?}",
                String::from_utf8_lossy(signature)
            ));
        }
    }
    Ok(())
}

fn parse_sk(bytes: &[u8], hbins: &[Hbin], offset: u32) -> Result<Value, String> {
    let cell = cell_at(bytes, hbins, offset, true)?;
    let data = cell.data;
    if data.len() < 20 || data.get(0..2) != Some(b"sk") {
        return Err(format!("regf: invalid security cell at offset {offset:#x}"));
    }
    let reference_count =
        read_u32(data, 12).ok_or_else(|| "regf: truncated sk reference count".to_string())?;
    let descriptor_size = read_u32(data, 16)
        .ok_or_else(|| "regf: truncated sk descriptor size".to_string())?
        as usize;
    if descriptor_size > MAX_SECURITY_DESCRIPTOR_BYTES {
        return Err("regf: security descriptor exceeds limit".to_string());
    }
    let descriptor = data
        .get(20..20usize.saturating_add(descriptor_size))
        .ok_or_else(|| "regf: security descriptor extends past cell".to_string())?;
    Ok(json!({
        "reference_count": reference_count,
        "descriptor_size": descriptor_size,
        "descriptor_sha256": sha256_hex(descriptor),
    }))
}

struct BigData {
    bytes: Vec<u8>,
    metadata: Value,
}

fn parse_big_data(
    bytes: &[u8],
    hbins: &[Hbin],
    db_data: &[u8],
    length: usize,
) -> Result<BigData, String> {
    if db_data.len() < 8 || db_data.get(0..2) != Some(b"db") {
        return Err("regf: invalid big-data cell".to_string());
    }
    let segment_count = read_u16(db_data, 2)
        .ok_or_else(|| "regf: truncated big-data segment count".to_string())?
        as usize;
    if segment_count == 0 {
        return Err("regf: big-data cell has no segments".to_string());
    }
    if segment_count > MAX_BIG_DATA_SEGMENTS {
        return Err("regf: big-data segment count exceeds limit".to_string());
    }
    let expected_segments = length.div_ceil(BIG_DATA_SEGMENT_SIZE);
    if segment_count != expected_segments {
        return Err(format!(
            "regf: big-data segment count {segment_count} does not match expected {expected_segments}"
        ));
    }
    let list_offset =
        read_u32(db_data, 4).ok_or_else(|| "regf: truncated big-data list offset".to_string())?;
    let list_cell = cell_at(bytes, hbins, list_offset, true)?;
    let list_bytes = segment_count
        .checked_mul(4)
        .ok_or_else(|| "regf: big-data segment list size overflow".to_string())?;
    if list_bytes > list_cell.data.len() {
        return Err("regf: truncated big-data segment list".to_string());
    }
    let mut output = Vec::with_capacity(length.min(MAX_VALUE_DATA_BYTES));
    let mut segment_offsets = Vec::with_capacity(segment_count);
    for index in 0..segment_count {
        let segment_offset = read_u32(list_cell.data, index * 4)
            .ok_or_else(|| "regf: truncated big-data segment offset".to_string())?;
        let segment_cell = cell_at(bytes, hbins, segment_offset, true)?;
        segment_offsets.push(Value::from(segment_offset));
        let remaining = length
            .checked_sub(output.len())
            .ok_or_else(|| "regf: big-data length underflow".to_string())?;
        if remaining == 0 {
            return Err("regf: big-data segment list exceeds value length".to_string());
        }
        let take = remaining.min(BIG_DATA_SEGMENT_SIZE);
        if segment_cell.data.len() < take {
            return Err("regf: big-data segment is shorter than expected".to_string());
        }
        output.extend_from_slice(&segment_cell.data[..take]);
    }
    if output.len() != length {
        return Err(format!(
            "regf: big-data decoded length {} does not match value length {length}",
            output.len()
        ));
    }
    let metadata = json!({
        "segment_count": segment_count as u64,
        "expected_segments": expected_segments as u64,
        "segment_size": BIG_DATA_SEGMENT_SIZE as u64,
        "list_offset": list_offset,
        "segment_offsets": segment_offsets,
        "combined_sha256": sha256_hex(&output),
    });
    Ok(BigData {
        bytes: output,
        metadata,
    })
}

fn parse_value(
    bytes: &[u8],
    hbins: &[Hbin],
    offset: u32,
    total_data_bytes: &mut usize,
) -> Result<Value, String> {
    let cell = cell_at(bytes, hbins, offset, true)?;
    let data = cell.data;
    if data.len() < 20 || data.get(0..2) != Some(b"vk") {
        return Err(format!("regf: invalid value cell at offset {offset:#x}"));
    }
    let name_len =
        read_u16(data, 2).ok_or_else(|| "regf: truncated vk name length".to_string())? as usize;
    if name_len > MAX_NAME_BYTES {
        return Err(format!("regf: value name length {name_len} exceeds limit"));
    }
    if 20usize
        .checked_add(name_len)
        .is_none_or(|end| end > data.len())
    {
        return Err("regf: value name extends past cell".to_string());
    }
    let raw_data_len =
        read_u32(data, 4).ok_or_else(|| "regf: truncated vk data length".to_string())?;
    let data_offset =
        read_u32(data, 8).ok_or_else(|| "regf: truncated vk data offset".to_string())?;
    let type_id = read_u32(data, 12).ok_or_else(|| "regf: truncated vk type".to_string())?;
    let flags = read_u16(data, 16).ok_or_else(|| "regf: truncated vk flags".to_string())?;
    let inline = raw_data_len & 0x8000_0000 != 0;
    let length = (raw_data_len & 0x7fff_ffff) as usize;
    if length > MAX_VALUE_DATA_BYTES {
        return Err(format!("regf: value data length {length} exceeds limit"));
    }
    let mut big_data_metadata = None;
    let data_bytes: Vec<u8> = if inline {
        if length > 4 {
            return Err("regf: inline value exceeds four bytes".to_string());
        }
        let raw = data
            .get(8..12)
            .ok_or_else(|| "regf: truncated inline value".to_string())?;
        raw[..length].to_vec()
    } else if length == 0 {
        Vec::new()
    } else {
        let data_cell = cell_at(bytes, hbins, data_offset, true)?;
        let is_big_data_cell = data_cell.data.get(0..2) == Some(b"db");
        if is_big_data_cell && (length > BIG_DATA_SEGMENT_SIZE || length > data_cell.data.len()) {
            let parsed = parse_big_data(bytes, hbins, data_cell.data, length)?;
            big_data_metadata = Some(parsed.metadata);
            parsed.bytes
        } else {
            let raw = data_cell
                .data
                .get(..length)
                .ok_or_else(|| "regf: value data extends past cell".to_string())?;
            raw.to_vec()
        }
    };
    *total_data_bytes = total_data_bytes
        .checked_add(data_bytes.len())
        .ok_or_else(|| "regf: total value bytes overflow".to_string())?;
    if *total_data_bytes > MAX_TOTAL_VALUE_BYTES {
        return Err("regf: total decoded value bytes exceed limit".to_string());
    }
    let name = if flags & 0x0001 != 0 {
        decode_ansi(&data[20..20 + name_len])
    } else {
        decode_utf16le(&data[20..20 + name_len])
    };
    let decoded = decode_value_data(type_id, &data_bytes);
    let mut value = Map::new();
    value.insert("name".to_string(), Value::String(name));
    value.insert("type".to_string(), Value::from(type_id));
    value.insert(
        "type_name".to_string(),
        Value::String(value_type_name(type_id)),
    );
    value.insert("size".to_string(), Value::from(length as u64));
    value.insert("inline".to_string(), Value::Bool(inline));
    value.insert("data".to_string(), decoded);
    if let Some(metadata) = big_data_metadata {
        value.insert("big_data".to_string(), metadata);
    }
    Ok(Value::Object(value))
}

fn parse_values(
    bytes: &[u8],
    hbins: &[Hbin],
    nk: &Cell<'_>,
    total_data_bytes: &mut usize,
    total_values: &mut usize,
) -> Result<Vec<Value>, String> {
    let data = nk.data;
    let count =
        read_u32(data, 36).ok_or_else(|| "regf: truncated nk value count".to_string())? as usize;
    let list_offset =
        read_u32(data, 40).ok_or_else(|| "regf: truncated nk value list offset".to_string())?;
    if count == 0 {
        return Ok(Vec::new());
    }
    if count > MAX_VALUES || *total_values + count > MAX_VALUES {
        return Err("regf: value count exceeds limit".to_string());
    }
    let list_cell = cell_at(bytes, hbins, list_offset, true)?;
    let needed = count
        .checked_mul(4)
        .ok_or_else(|| "regf: value list size overflow".to_string())?;
    if needed > list_cell.data.len() {
        return Err("regf: truncated value list".to_string());
    }
    let mut values = Vec::with_capacity(count);
    for index in 0..count {
        let offset = read_u32(list_cell.data, index * 4)
            .ok_or_else(|| "regf: truncated value offset".to_string())?;
        values.push(parse_value(bytes, hbins, offset, total_data_bytes)?);
        *total_values += 1;
    }
    values.sort_by(|left, right| {
        let left_name = left.get("name").and_then(Value::as_str).unwrap_or("");
        let right_name = right.get("name").and_then(Value::as_str).unwrap_or("");
        left_name
            .cmp(right_name)
            .then_with(|| left.to_string().cmp(&right.to_string()))
    });
    Ok(values)
}

fn key_parent_offset(data: &[u8]) -> u32 {
    read_u32(data, 16).unwrap_or(u32::MAX)
}

fn key_subkey_counts(data: &[u8]) -> (u32, u32, u32, u32) {
    (
        read_u32(data, 20).unwrap_or(0),
        read_u32(data, 24).unwrap_or(0),
        read_u32(data, 28).unwrap_or(u32::MAX),
        read_u32(data, 32).unwrap_or(u32::MAX),
    )
}

fn parse_regf(bytes: &[u8]) -> Result<Value, String> {
    if bytes.len() < HEADER_SIZE {
        return Err("regf: truncated base block".to_string());
    }
    if !is_regf_header(bytes) {
        return Err("regf: invalid base block signature".to_string());
    }
    let primary_sequence =
        read_u32(bytes, 0x04).ok_or_else(|| "regf: truncated header".to_string())?;
    let secondary_sequence =
        read_u32(bytes, 0x08).ok_or_else(|| "regf: truncated header".to_string())?;
    let last_written = read_u64(bytes, 0x0C).ok_or_else(|| "regf: truncated header".to_string())?;
    let major_version =
        read_u32(bytes, 0x14).ok_or_else(|| "regf: truncated header".to_string())?;
    let minor_version =
        read_u32(bytes, 0x18).ok_or_else(|| "regf: truncated header".to_string())?;
    if major_version != 1 {
        return Err(format!(
            "regf: unsupported hive version {major_version}.{minor_version}"
        ));
    }
    let file_type = read_u32(bytes, 0x1C).ok_or_else(|| "regf: truncated header".to_string())?;
    let file_format = read_u32(bytes, 0x20).ok_or_else(|| "regf: truncated header".to_string())?;
    let root_cell_offset =
        read_u32(bytes, 0x24).ok_or_else(|| "regf: truncated header".to_string())?;
    let hive_bins_data_size =
        read_u32(bytes, 0x28).ok_or_else(|| "regf: truncated header".to_string())? as usize;
    let clustering_factor =
        read_u32(bytes, 0x2C).ok_or_else(|| "regf: truncated header".to_string())?;
    let file_name = decode_utf16le_z(
        bytes
            .get(0x30..0x70)
            .ok_or_else(|| "regf: truncated header".to_string())?,
    );
    let flags = read_u32(bytes, 0x90).unwrap_or(0);
    let stored_checksum =
        read_u32(bytes, 0x1FC).ok_or_else(|| "regf: truncated header checksum".to_string())?;
    let mut computed_checksum = 0u32;
    for chunk in bytes[..0x1FC].as_chunks::<4>().0 {
        computed_checksum ^= u32::from_le_bytes(*chunk);
    }
    let is_transaction_log = is_transaction_log_type(file_type);
    let is_backup = file_type == 1;
    let sequence_delta = i64::from(primary_sequence) - i64::from(secondary_sequence);
    let hive_data_available = hive_bins_data_size > 0
        && HEADER_SIZE
            .checked_add(hive_bins_data_size)
            .is_some_and(|end| end <= bytes.len());
    let metadata_only = is_transaction_log && !hive_data_available;
    let hbins = if metadata_only {
        Vec::new()
    } else {
        parse_hbins(bytes, hive_bins_data_size)?
    };
    let mut security_cache: HashMap<u32, Value> = HashMap::new();
    let mut visited_keys: HashSet<u32> = HashSet::new();
    let mut key_entries: Vec<Map<String, Value>> = Vec::new();
    let mut stack: Vec<(u32, Option<usize>, Option<String>, usize)> = Vec::new();
    if !metadata_only {
        stack.push((root_cell_offset, None, None, 0usize));
    }
    let mut total_values = 0usize;
    let mut total_data_bytes = 0usize;
    let mut truncated = false;
    let mut cycles_detected = 0usize;
    let mut max_depth = 0usize;
    let mut total_subkey_entries = 0usize;

    while let Some((offset, parent_index, parent_path, depth)) = stack.pop() {
        if !visited_keys.insert(offset) {
            cycles_detected += 1;
            continue;
        }
        if key_entries.len() >= MAX_KEYS {
            truncated = true;
            break;
        }
        if depth > MAX_DEPTH {
            truncated = true;
            continue;
        }
        max_depth = max_depth.max(depth);
        let cell = cell_at(bytes, &hbins, offset, true)?;
        let data = cell.data;
        if data.len() < 76 || data.get(0..2) != Some(b"nk") {
            return Err(format!("regf: invalid key cell at offset {offset:#x}"));
        }
        let (name, flags, _name_len) = parse_nk_name(&cell)?;
        let timestamp =
            read_u64(data, 4).ok_or_else(|| "regf: truncated nk timestamp".to_string())?;
        let access_bits =
            read_u32(data, 12).ok_or_else(|| "regf: truncated nk access bits".to_string())?;
        let parent_offset = key_parent_offset(data);
        let (subkey_count, volatile_subkey_count, subkey_list_offset, volatile_list_offset) =
            key_subkey_counts(data);
        let value_count =
            read_u32(data, 36).ok_or_else(|| "regf: truncated nk value count".to_string())?;
        let security_offset =
            read_u32(data, 44).ok_or_else(|| "regf: truncated nk security offset".to_string())?;
        let class_offset =
            read_u32(data, 48).ok_or_else(|| "regf: truncated nk class offset".to_string())?;
        let class_name_len =
            read_u16(data, 74).ok_or_else(|| "regf: truncated nk class name length".to_string())?;
        let path = match &parent_path {
            Some(parent) if !parent.is_empty() => format!("{parent}\\{name}"),
            Some(_) => name.clone(),
            None => {
                if name.is_empty() {
                    "(root)".to_string()
                } else {
                    name.clone()
                }
            }
        };
        if path.len() > 32_768 {
            return Err("regf: key path exceeds limit".to_string());
        }
        let values = parse_values(
            bytes,
            &hbins,
            &cell,
            &mut total_data_bytes,
            &mut total_values,
        )?;
        let security = if security_offset == u32::MAX {
            None
        } else {
            if let Entry::Vacant(entry) = security_cache.entry(security_offset) {
                let parsed_sk = parse_sk(bytes, &hbins, security_offset)?;
                entry.insert(parsed_sk);
            }
            security_cache.get(&security_offset).cloned()
        };
        let key_index = key_entries.len();
        if let Some(parent) = parent_index
            && let Some(parent_entry) = key_entries.get_mut(parent)
            && let Some(subkeys) = parent_entry
                .get_mut("subkeys")
                .and_then(Value::as_array_mut)
        {
            subkeys.push(Value::String(name.clone()));
        }
        let mut children = Vec::new();
        if subkey_count > 0 || volatile_subkey_count > 0 {
            let mut list_offsets = Vec::new();
            if subkey_count > 0 {
                if subkey_list_offset == u32::MAX {
                    return Err("regf: missing subkey list offset".to_string());
                }
                let mut visited_lists = HashSet::new();
                collect_subkey_list(
                    bytes,
                    &hbins,
                    subkey_list_offset,
                    0,
                    &mut visited_lists,
                    &mut list_offsets,
                )?;
            }
            if volatile_subkey_count > 0 && volatile_list_offset != u32::MAX {
                let mut visited_lists = HashSet::new();
                collect_subkey_list(
                    bytes,
                    &hbins,
                    volatile_list_offset,
                    0,
                    &mut visited_lists,
                    &mut list_offsets,
                )?;
            }
            list_offsets.sort_unstable();
            list_offsets.dedup();
            total_subkey_entries += list_offsets.len();
            children = list_offsets;
        }
        let mut entry = Map::new();
        entry.insert("path".to_string(), Value::String(path.clone()));
        entry.insert("name".to_string(), Value::String(name));
        entry.insert("flags".to_string(), Value::from(u32::from(flags)));
        entry.insert(
            "flag_names".to_string(),
            Value::Array(
                key_flags(flags)
                    .into_iter()
                    .map(|name| Value::String(name.to_string()))
                    .collect(),
            ),
        );
        entry.insert(
            "last_written".to_string(),
            filetime_to_iso(timestamp)
                .map(Value::String)
                .unwrap_or(Value::Null),
        );
        entry.insert("access_bits".to_string(), Value::from(access_bits));
        entry.insert("parent_offset".to_string(), Value::from(parent_offset));
        entry.insert("subkey_count".to_string(), Value::from(subkey_count));
        entry.insert(
            "volatile_subkey_count".to_string(),
            Value::from(volatile_subkey_count),
        );
        entry.insert("value_count".to_string(), Value::from(value_count));
        entry.insert("values".to_string(), Value::Array(values));
        entry.insert("subkeys".to_string(), Value::Array(Vec::new()));
        entry.insert(
            "class_name".to_string(),
            if class_name_len > 0 {
                json!({ "offset": class_offset, "length": class_name_len })
            } else {
                Value::Null
            },
        );
        entry.insert("security".to_string(), security.unwrap_or(Value::Null));
        let stored_value_count = entry
            .get("values")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        entry.insert(
            "values_truncated".to_string(),
            Value::Bool(stored_value_count < value_count as usize),
        );
        key_entries.push(entry);
        // Push children in reverse so the stack visits them in sorted order.
        if depth < MAX_DEPTH {
            for child_offset in children.into_iter().rev() {
                stack.push((child_offset, Some(key_index), Some(path.clone()), depth + 1));
            }
        } else if !children.is_empty() {
            truncated = true;
        }
    }

    let mut keys: Vec<Value> = key_entries.into_iter().map(Value::Object).collect();
    keys.sort_by(|left, right| {
        let left_path = left.get("path").and_then(Value::as_str).unwrap_or("");
        let right_path = right.get("path").and_then(Value::as_str).unwrap_or("");
        left_path.cmp(right_path)
    });
    let hive_bin_count = hbins.len();
    let transaction_log_metadata = if is_transaction_log {
        json!({
            "log_kind": file_type_label(file_type),
            "primary_sequence": primary_sequence,
            "secondary_sequence": secondary_sequence,
            "sequence_delta": sequence_delta,
            "checksum_valid": stored_checksum == computed_checksum,
            "dirty": flags & 0x1 != 0,
            "metadata_only": metadata_only,
        })
    } else {
        Value::Null
    };
    let header = json!({
        "signature": "regf",
        "primary_sequence": primary_sequence,
        "secondary_sequence": secondary_sequence,
        "sequence_consistent": primary_sequence == secondary_sequence,
        "sequence_delta": sequence_delta,
        "last_written": filetime_to_iso(last_written),
        "last_written_raw": last_written,
        "major_version": major_version,
        "minor_version": minor_version,
        "version": format!("{major_version}.{minor_version}"),
        "file_type": file_type,
        "file_type_label": file_type_label(file_type),
        "hive_role": file_type_label(file_type),
        "is_backup": is_backup,
        "is_transaction_log": is_transaction_log,
        "metadata_only": metadata_only,
        "transaction_log_metadata": transaction_log_metadata,
        "file_format": file_format,
        "file_format_label": if file_format == 1 { "direct-memory-load" } else { "unknown" },
        "root_cell_offset": root_cell_offset,
        "hive_bins_data_size": hive_bins_data_size as u64,
        "clustering_factor": clustering_factor,
        "file_name": file_name,
        "flags": flags,
        "dirty": flags & 0x1 != 0,
        "checksum_stored": stored_checksum,
        "checksum_computed": computed_checksum,
        "checksum_valid": stored_checksum == computed_checksum,
    });
    Ok(json!({
        "format": "regf",
        "metadata_only": metadata_only,
        "header": header,
        "hive_bins": {
            "count": hive_bin_count,
            "total_size": hive_bins_data_size as u64,
        },
        "keys": keys,
        "summary": {
            "key_count": keys.len(),
            "value_count": total_values,
            "hive_bin_count": hive_bin_count,
            "max_depth": max_depth,
            "cycles_detected": cycles_detected,
            "subkey_entries_visited": total_subkey_entries,
            "value_data_bytes": total_data_bytes,
            "metadata_only": metadata_only,
            "truncated": truncated,
        },
        "limitations": {
            "big_data_cells": "db big-data cells are decoded with bounded segment count/length validation",
            "transaction_logs": "log hives are parsed when hive bins are present; otherwise bounded base-block metadata is reported with metadata_only",
            "volatile_subkeys_parsed": true,
        },
    }))
}

/// Parse a Windows Registry hive (REGF) into a deterministic JSON model.
pub fn parse_regf_hive(bytes: &[u8]) -> Result<Value, String> {
    parse_regf(bytes)
}

#[cfg(test)]
#[path = "../../tests/unit/diff/regf.rs"]
mod tests;
