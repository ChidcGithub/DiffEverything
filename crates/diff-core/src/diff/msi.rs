//! Windows Installer `.msi` database parser built on the bounded CFB reader.

use crate::diff::cfb::{Cfb, CfbEntry};
use encoding_rs::{
    BIG5, EUC_KR, GBK, SHIFT_JIS, UTF_8, WINDOWS_1250, WINDOWS_1251, WINDOWS_1252, WINDOWS_1253,
    WINDOWS_1254, WINDOWS_1255, WINDOWS_1256, WINDOWS_1257,
};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

const MAX_STRING_POOL_STREAM_BYTES: u64 = 16 * 1024 * 1024;
const MAX_STRING_DATA_STREAM_BYTES: u64 = 32 * 1024 * 1024;
const MAX_TABLE_STREAM_BYTES: u64 = 16 * 1024 * 1024;
const MAX_STRING_ENTRIES: usize = 200_000;
const MAX_ROWS_PER_TABLE: usize = 1000;
const MAX_SCHEMA_ROWS: usize = 4096;
const MAX_TABLES: usize = 256;
const MAX_COLUMNS: usize = 128;

const MSITYPE_VALID: u32 = 0x0100;
const MSITYPE_LOCALIZABLE: u32 = 0x0200;
const MSITYPE_STRING: u32 = 0x0800;
const MSITYPE_NULLABLE: u32 = 0x1000;
const MSITYPE_KEY: u32 = 0x2000;
const MSITYPE_TEMPORARY: u32 = 0x4000;
const MSITYPE_UNKNOWN: u32 = 0x8000;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ColumnKind {
    String,
    Integer,
    Binary,
}

#[derive(Clone)]
struct ColumnDef {
    name: String,
    raw_type: u32,
    kind: ColumnKind,
    width: usize,
}

struct StringPool {
    strings: Vec<Option<String>>,
    codepage: u32,
    bytes_per_strref: usize,
    truncated: bool,
}

struct DecodedTable {
    columns: Vec<ColumnDef>,
    row_count: usize,
    rows: Vec<Map<String, Value>>,
    rows_truncated: bool,
    stream_size: u64,
}

/// Decode the MSI stream-name encoding (MIME-like Unicode shifting) used by
/// installer databases. Plain names pass through unchanged.
pub(crate) fn decode_stream_name(name: &str) -> String {
    let mut decoded = String::with_capacity(name.len());
    for ch in name.chars() {
        let code = ch as u32;
        if code == 0x4840 {
            continue;
        }
        if (0x3800..0x4840).contains(&code) {
            if code >= 0x4800 {
                decoded.push(mime_char(code - 0x4800));
            } else {
                let value = code - 0x3800;
                decoded.push(mime_char(value & 0x3F));
                decoded.push(mime_char((value >> 6) & 0x3F));
            }
        } else {
            decoded.push(ch);
        }
    }
    decoded
}

fn mime_char(value: u32) -> char {
    if value < 10 {
        char::from_u32(u32::from(b'0') + value).unwrap_or('_')
    } else if value < 36 {
        char::from_u32(u32::from(b'A') + value - 10).unwrap_or('_')
    } else if value < 62 {
        char::from_u32(u32::from(b'a') + value - 36).unwrap_or('_')
    } else if value == 62 {
        '.'
    } else {
        '_'
    }
}

/// Parse an MSI database into schema metadata and bounded decoded table rows.
pub fn parse_msi(bytes: &[u8]) -> Result<Value, String> {
    let cfb = Cfb::parse(bytes).map_err(|error| format!("msi: {error}"))?;
    let streams = collect_top_level_streams(&cfb);

    let pool_entry = lookup_stream(&streams, "_StringPool")
        .ok_or_else(|| "msi: missing _StringPool stream".to_string())?;
    let data_entry = lookup_stream(&streams, "_StringData")
        .ok_or_else(|| "msi: missing _StringData stream".to_string())?;
    let pool_bytes = cfb
        .read_stream_bounded(&pool_entry.path, MAX_STRING_POOL_STREAM_BYTES)
        .map_err(|error| format!("msi: _StringPool: {error}"))?;
    let data_bytes = cfb
        .read_stream_bounded(&data_entry.path, MAX_STRING_DATA_STREAM_BYTES)
        .map_err(|error| format!("msi: _StringData: {error}"))?;
    let pool = parse_string_pool(&pool_bytes, &data_bytes)?;

    let columns_entry = lookup_stream(&streams, "_Columns")
        .ok_or_else(|| "msi: missing _Columns table stream".to_string())?;
    let columns_schema = default_schema("_Columns")
        .ok_or_else(|| "msi: missing default _Columns schema".to_string())?;
    let columns_table = decode_table(
        &cfb,
        columns_entry,
        "_Columns",
        &columns_schema,
        &pool,
        MAX_SCHEMA_ROWS,
    )?;
    let mut schema_truncated = columns_table.rows_truncated;
    let mut schemas = collect_schemas(&columns_table, &mut schema_truncated)?;

    if let Some(defaults) = default_schema("_Tables")
        && lookup_stream(&streams, "_Tables").is_some()
    {
        schemas.entry("_Tables".to_string()).or_insert(defaults);
    }
    if let Some(defaults) = default_schema("_Columns") {
        schemas.entry("_Columns".to_string()).or_insert(defaults);
    }

    let mut declared_tables = Vec::new();
    if let Some(tables_entry) = lookup_stream(&streams, "_Tables") {
        let schema = default_schema("_Tables")
            .ok_or_else(|| "msi: missing default _Tables schema".to_string())?;
        let tables_table = decode_table(
            &cfb,
            tables_entry,
            "_Tables",
            &schema,
            &pool,
            MAX_SCHEMA_ROWS,
        )?;
        if tables_table.rows_truncated {
            schema_truncated = true;
        }
        for row in &tables_table.rows {
            if let Some(name) = row.get("Name").and_then(Value::as_str) {
                declared_tables.push(name.to_string());
            }
        }
        schemas.insert("_Tables".to_string(), schema);
    }
    declared_tables.sort();
    declared_tables.dedup();

    let mut table_names: BTreeSet<String> = schemas.keys().cloned().collect();
    for name in &declared_tables {
        table_names.insert(name.clone());
    }
    if table_names.len() > MAX_TABLES {
        return Err(format!(
            "msi: table count {} exceeds limit of {MAX_TABLES}",
            table_names.len()
        ));
    }

    let mut tables = Map::new();
    let mut tables_truncated = false;
    let mut overall_truncated = schema_truncated || pool.truncated;

    for name in table_names {
        let schema = schemas.get(&name).cloned().unwrap_or_default();
        let columns = match build_columns(&schema, pool.bytes_per_strref) {
            Ok(columns) => columns,
            Err(error) => {
                return Err(format!("msi: table '{name}': {error}"));
            }
        };
        let Some(entry) = lookup_stream(&streams, &name) else {
            let columns_json: Vec<Value> = columns.iter().map(column_metadata).collect();
            let mut table = Map::new();
            table.insert("columns".to_string(), Value::Array(columns_json));
            table.insert("row_count".to_string(), Value::from(0u64));
            table.insert("rows".to_string(), Value::Array(Vec::new()));
            table.insert("rows_truncated".to_string(), Value::Bool(false));
            table.insert("stream_present".to_string(), Value::Bool(false));
            table.insert("stream_size".to_string(), Value::from(0u64));
            tables.insert(name, Value::Object(table));
            continue;
        };
        if columns.is_empty() {
            tables_truncated = true;
            continue;
        }
        let decoded = decode_table(&cfb, entry, &name, &schema, &pool, MAX_ROWS_PER_TABLE)?;
        if decoded.rows_truncated {
            overall_truncated = true;
        }
        let columns_json: Vec<Value> = decoded.columns.iter().map(column_metadata).collect();
        let rows: Vec<Value> = decoded.rows.into_iter().map(Value::Object).collect();
        let mut table = Map::new();
        table.insert("columns".to_string(), Value::Array(columns_json));
        table.insert(
            "row_count".to_string(),
            Value::from(decoded.row_count as u64),
        );
        table.insert("rows".to_string(), Value::Array(rows));
        table.insert(
            "rows_truncated".to_string(),
            Value::Bool(decoded.rows_truncated),
        );
        table.insert("stream_present".to_string(), Value::Bool(true));
        table.insert("stream_size".to_string(), Value::from(decoded.stream_size));
        tables.insert(name, Value::Object(table));
    }

    Ok(serde_json::json!({
        "format": "msi",
        "codepage": pool.codepage,
        "bytes_per_strref": pool.bytes_per_strref,
        "string_count": pool.strings.len().saturating_sub(1),
        "string_pool_truncated": pool.truncated,
        "declared_tables": declared_tables,
        "schema_truncated": schema_truncated,
        "tables_truncated": tables_truncated,
        "truncated": overall_truncated || tables_truncated,
        "tables": Value::Object(tables),
    }))
}

fn collect_top_level_streams<'a>(cfb: &'a Cfb<'_>) -> BTreeMap<String, &'a CfbEntry> {
    let mut streams = BTreeMap::new();
    for entry in cfb.streams() {
        let Some(parent) = entry.path.rsplit_once('/').map(|(parent, _)| parent) else {
            continue;
        };
        if parent != "Root Entry" {
            continue;
        }
        let decoded = decode_stream_name(&entry.name);
        streams.entry(decoded).or_insert(entry);
    }
    streams
}

fn lookup_stream<'a>(streams: &BTreeMap<String, &'a CfbEntry>, name: &str) -> Option<&'a CfbEntry> {
    if let Some(entry) = streams.get(name) {
        return Some(*entry);
    }
    streams
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, entry)| *entry)
}

fn parse_string_pool(pool_bytes: &[u8], data_bytes: &[u8]) -> Result<StringPool, String> {
    if pool_bytes.len() < 4 || !pool_bytes.len().is_multiple_of(4) {
        return Err(format!(
            "msi: invalid _StringPool size {} (must be a multiple of 4 and at least 4)",
            pool_bytes.len()
        ));
    }
    let word0 = u16::from_le_bytes([pool_bytes[0], pool_bytes[1]]);
    let word1 = u16::from_le_bytes([pool_bytes[2], pool_bytes[3]]);
    let codepage = u32::from(word0) | (u32::from(word1 & 0x7FFF) << 16);
    let bytes_per_strref = if word1 & 0x8000 != 0 { 3 } else { 2 };
    let slots = pool_bytes.len() / 4;
    let mut strings: Vec<Option<String>> = Vec::with_capacity(slots.min(MAX_STRING_ENTRIES + 1));
    strings.push(Some(String::new()));
    let mut slot = 1usize;
    let mut data_offset = 0usize;
    let mut truncated = false;
    while slot < slots {
        if strings.len() > MAX_STRING_ENTRIES {
            truncated = true;
            break;
        }
        let base = slot
            .checked_mul(4)
            .ok_or_else(|| "msi: string pool offset overflow".to_string())?;
        let length_word = u16::from_le_bytes([pool_bytes[base], pool_bytes[base + 1]]);
        let refcount = u16::from_le_bytes([pool_bytes[base + 2], pool_bytes[base + 3]]);
        if length_word == 0 && refcount == 0 {
            strings.push(None);
            slot += 1;
            continue;
        }
        let (length, slot_advance) = if length_word == 0 {
            let next_base = base
                .checked_add(4)
                .ok_or_else(|| "msi: string pool offset overflow".to_string())?;
            if next_base + 4 > pool_bytes.len() {
                return Err("msi: truncated long string pool entry".to_string());
            }
            let low = u16::from_le_bytes([pool_bytes[next_base], pool_bytes[next_base + 1]]);
            let high = u16::from_le_bytes([pool_bytes[next_base + 2], pool_bytes[next_base + 3]]);
            (usize::from(low) | (usize::from(high) << 16), 2usize)
        } else {
            (usize::from(length_word), 1usize)
        };
        let end = data_offset
            .checked_add(length)
            .ok_or_else(|| "msi: string data offset overflow".to_string())?;
        let raw = data_bytes.get(data_offset..end).ok_or_else(|| {
            "msi: string data is shorter than the string pool declares".to_string()
        })?;
        strings.push(Some(decode_codepage_string(raw, codepage)));
        data_offset = end;
        slot += slot_advance;
    }
    Ok(StringPool {
        strings,
        codepage,
        bytes_per_strref,
        truncated,
    })
}

fn decode_codepage_string(bytes: &[u8], codepage: u32) -> String {
    if codepage == 1200 {
        let units: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|chunk| u16::from_le_bytes(*chunk))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    if codepage == 1201 {
        let units: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|chunk| u16::from_be_bytes(*chunk))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    let encoding = match codepage {
        65001 => UTF_8,
        0 => WINDOWS_1252,
        932 => SHIFT_JIS,
        936 => GBK,
        949 => EUC_KR,
        950 => BIG5,
        1250 => WINDOWS_1250,
        1251 => WINDOWS_1251,
        1252 => WINDOWS_1252,
        1253 => WINDOWS_1253,
        1254 => WINDOWS_1254,
        1255 => WINDOWS_1255,
        1256 => WINDOWS_1256,
        1257 => WINDOWS_1257,
        _ => WINDOWS_1252,
    };
    encoding.decode(bytes).0.into_owned()
}

fn default_schema(table: &str) -> Option<Vec<(String, u32)>> {
    let string_key = 0x0900 | 0x0040 | MSITYPE_KEY;
    let string_plain = 0x0900 | 0x0040;
    let int2_key = MSITYPE_VALID | 0x0002 | MSITYPE_KEY;
    let int2 = MSITYPE_VALID | 0x0002;
    match table {
        "_Tables" => Some(vec![("Name".to_string(), string_key)]),
        "_Columns" => Some(vec![
            ("Table".to_string(), string_key),
            ("Number".to_string(), int2_key),
            ("Name".to_string(), string_plain),
            ("Type".to_string(), int2),
        ]),
        _ => None,
    }
}

fn collect_schemas(
    columns_table: &DecodedTable,
    truncated: &mut bool,
) -> Result<BTreeMap<String, Vec<(String, u32)>>, String> {
    let mut grouped: BTreeMap<String, Vec<(i64, String, u32)>> = BTreeMap::new();
    for row in &columns_table.rows {
        let (Some(table_name), Some(number), Some(name), Some(type_value)) = (
            row.get("Table").and_then(Value::as_str),
            row.get("Number").and_then(Value::as_i64),
            row.get("Name").and_then(Value::as_str),
            row.get("Type").and_then(Value::as_i64),
        ) else {
            continue;
        };
        if table_name.is_empty() || name.is_empty() || !(1..=MAX_COLUMNS as i64).contains(&number) {
            continue;
        }
        let raw_type = type_value.rem_euclid(0x1_0000) as u32;
        grouped.entry(table_name.to_string()).or_default().push((
            number,
            name.to_string(),
            raw_type,
        ));
    }
    let mut schemas = BTreeMap::new();
    for (table_name, mut columns) in grouped {
        columns.sort_by(|left, right| left.0.cmp(&right.0).then_with(|| left.1.cmp(&right.1)));
        let mut seen_numbers = BTreeSet::new();
        let mut unique = Vec::new();
        for (number, name, raw_type) in columns {
            if seen_numbers.insert(number) {
                unique.push((name, raw_type));
            } else {
                *truncated = true;
            }
        }
        schemas.insert(table_name, unique);
    }
    Ok(schemas)
}

fn build_columns(
    schema: &[(String, u32)],
    bytes_per_strref: usize,
) -> Result<Vec<ColumnDef>, String> {
    if schema.len() > MAX_COLUMNS {
        return Err(format!(
            "column count {} exceeds limit of {MAX_COLUMNS}",
            schema.len()
        ));
    }
    let mut columns = Vec::with_capacity(schema.len());
    for (name, raw_type) in schema {
        let is_binary = (raw_type & !MSITYPE_NULLABLE) == (MSITYPE_STRING | MSITYPE_VALID);
        let kind = if is_binary {
            ColumnKind::Binary
        } else if raw_type & MSITYPE_STRING != 0 {
            ColumnKind::String
        } else {
            ColumnKind::Integer
        };
        let width = match kind {
            ColumnKind::Binary => 2,
            ColumnKind::String => bytes_per_strref,
            ColumnKind::Integer => {
                let low = (raw_type & 0xFF) as usize;
                if low <= 2 {
                    2
                } else if low == 4 {
                    4
                } else {
                    return Err(format!(
                        "unsupported integer column width {low} for column '{name}'"
                    ));
                }
            }
        };
        if width == 0 || width > 4 {
            return Err(format!(
                "unsupported column width {width} for column '{name}'"
            ));
        }
        columns.push(ColumnDef {
            name: name.clone(),
            raw_type: *raw_type,
            kind,
            width,
        });
    }
    Ok(columns)
}

fn column_metadata(column: &ColumnDef) -> Value {
    let type_name = match column.kind {
        ColumnKind::String => "string",
        ColumnKind::Integer => "integer",
        ColumnKind::Binary => "binary",
    };
    let mut flags = Vec::new();
    if column.raw_type & MSITYPE_KEY != 0 {
        flags.push("key");
    }
    if column.raw_type & MSITYPE_NULLABLE != 0 {
        flags.push("nullable");
    }
    if column.raw_type & MSITYPE_LOCALIZABLE != 0 {
        flags.push("localizable");
    }
    if column.raw_type & MSITYPE_TEMPORARY != 0 {
        flags.push("temporary");
    }
    if column.raw_type & MSITYPE_UNKNOWN != 0 {
        flags.push("unknown");
    }
    if column.raw_type & MSITYPE_VALID != 0 {
        flags.push("valid");
    }
    serde_json::json!({
        "name": column.name,
        "type": type_name,
        "raw_type": column.raw_type,
        "width": column.width,
        "key": column.raw_type & MSITYPE_KEY != 0,
        "nullable": column.raw_type & MSITYPE_NULLABLE != 0,
        "localizable": column.raw_type & MSITYPE_LOCALIZABLE != 0,
        "valid": column.raw_type & MSITYPE_VALID != 0,
        "flags": flags,
    })
}

fn decode_table(
    cfb: &Cfb<'_>,
    entry: &CfbEntry,
    table_name: &str,
    schema: &[(String, u32)],
    pool: &StringPool,
    max_rows: usize,
) -> Result<DecodedTable, String> {
    let columns = build_columns(schema, pool.bytes_per_strref)
        .map_err(|error| format!("msi: table '{table_name}': {error}"))?;
    let stream_bytes = cfb
        .read_stream_bounded(&entry.path, MAX_TABLE_STREAM_BYTES)
        .map_err(|error| format!("msi: table '{table_name}': {error}"))?;
    let stream_size = stream_bytes.len() as u64;
    let row_size = columns.iter().try_fold(0usize, |total, column| {
        total
            .checked_add(column.width)
            .ok_or_else(|| format!("msi: table '{table_name}': row size overflow"))
    })?;
    if row_size == 0 {
        return Err(format!("msi: table '{table_name}' has no columns"));
    }
    let mut raw_size = stream_bytes.len();
    let remainder = raw_size % row_size;
    if remainder != 0 {
        if remainder < 4 {
            raw_size -= remainder;
        } else {
            return Err(format!(
                "msi: table '{table_name}' stream size {raw_size} is not a multiple of row size {row_size}"
            ));
        }
    }
    let row_count = raw_size / row_size;
    let decode_count = row_count.min(max_rows);
    let rows_truncated = row_count > decode_count;

    let mut column_offsets = Vec::with_capacity(columns.len());
    let mut offset = 0usize;
    for column in &columns {
        column_offsets.push(offset);
        offset = offset
            .checked_add(column.width)
            .ok_or_else(|| format!("msi: table '{table_name}': column offset overflow"))?;
    }

    let mut rows = Vec::with_capacity(decode_count.min(1024));
    for row_index in 0..decode_count {
        let mut row = Map::new();
        for (column, column_offset) in columns.iter().zip(column_offsets.iter()) {
            let cell_offset = column_offset
                .checked_mul(row_count)
                .and_then(|base| {
                    row_index
                        .checked_mul(column.width)
                        .and_then(|within| base.checked_add(within))
                })
                .ok_or_else(|| format!("msi: table '{table_name}': cell offset overflow"))?;
            let cell_end = cell_offset
                .checked_add(column.width)
                .ok_or_else(|| format!("msi: table '{table_name}': cell end overflow"))?;
            let cell = stream_bytes
                .get(cell_offset..cell_end)
                .ok_or_else(|| format!("msi: table '{table_name}': cell is out of bounds"))?;
            let value = match column.kind {
                ColumnKind::String => {
                    let id = read_unsigned_le(cell)?;
                    resolve_string(pool, id)
                }
                ColumnKind::Integer => {
                    let raw = read_unsigned_le(cell)?;
                    decode_integer(raw, column.width, column.raw_type & MSITYPE_NULLABLE != 0)
                }
                ColumnKind::Binary => {
                    let raw = read_unsigned_le(cell)?;
                    Value::from(raw as u64)
                }
            };
            row.insert(column.name.clone(), value);
        }
        rows.push(row);
    }

    Ok(DecodedTable {
        columns,
        row_count,
        rows,
        rows_truncated,
        stream_size,
    })
}

fn read_unsigned_le(bytes: &[u8]) -> Result<u32, String> {
    if bytes.is_empty() || bytes.len() > 4 {
        return Err(format!("msi: unsupported integer width {}", bytes.len()));
    }
    let mut value = 0u32;
    for (index, &byte) in bytes.iter().enumerate() {
        let shift =
            u32::try_from(index * 8).map_err(|_| "msi: integer shift overflow".to_string())?;
        value |= u32::from(byte) << shift;
    }
    Ok(value)
}

fn resolve_string(pool: &StringPool, id: u32) -> Value {
    if id == 0 {
        return Value::String(String::new());
    }
    let index = usize::try_from(id).unwrap_or(usize::MAX);
    match pool.strings.get(index) {
        Some(Some(text)) => Value::String(text.clone()),
        _ => Value::String(format!("<string:{id}>")),
    }
}

fn decode_integer(raw: u32, width: usize, nullable: bool) -> Value {
    if raw == 0 && nullable {
        return Value::Null;
    }
    let value = if width <= 2 {
        i64::from((raw & 0xFFFF) as u16) - 0x8000
    } else {
        i64::from((raw ^ 0x8000_0000) as i32)
    };
    Value::from(value)
}

#[cfg(test)]
#[path = "../../tests/unit/diff/msi.rs"]
mod tests;
