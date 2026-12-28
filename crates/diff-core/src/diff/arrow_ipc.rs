//! Bounded parser for Apache Arrow IPC file and stream metadata and columns.
//!
//! The parser reads the FlatBuffers `Footer`/`Schema`/`RecordBatch`/
//! `DictionaryBatch` metadata and decodes bounded prefix samples of flat
//! record-batch column values (primitive, binary/string, bool, decimal,
//! temporal and interval types). Record batch and dictionary body payloads
//! remain covered by SHA-256 digests, compressed bodies are decompressed with
//! bounded per-buffer caps, nested/dictionary-encoded columns are decoded
//! where layouts are supported, and all work is bounded and deterministic.

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::Read as _;

const MAX_FOOTER_BYTES: usize = 64 * 1024 * 1024;
const MAX_MESSAGE_METADATA_BYTES: usize = 64 * 1024 * 1024;
const MAX_FIELDS: usize = 16_384;
const MAX_NESTING: usize = 32;
const MAX_VECTOR_LEN: usize = 1_000_000;
const MAX_BLOCKS: usize = 100_000;
const MAX_MESSAGES: usize = 100_000;
const MAX_STRING_BYTES: usize = 1024 * 1024;
const MAX_NODES_PER_BATCH: usize = 16_384;
const MAX_BUFFERS_PER_BATCH: usize = 16_384;
const MAX_METADATA_PAIRS: usize = 4096;
const MAX_DECODED_ROWS_PER_BATCH: usize = 1024;
const MAX_DECODED_VALUES_PER_BATCH: usize = 16_384;
const MAX_DECODED_COLUMNS: usize = 256;
const MAX_DECODED_VALUE_BYTES: usize = 256;
const MAX_DECODED_DICTIONARY_VALUES: usize = 4096;
const MAX_DECOMPRESSED_BUFFER_BYTES: usize = 64 * 1024 * 1024;
const MAX_DECOMPRESSED_BATCH_BYTES: usize = 128 * 1024 * 1024;
const MAX_COMPRESSED_BATCH_INPUT_BYTES: usize = 128 * 1024 * 1024;

/// Detection helper for the Arrow IPC file magic (`ARROW1` followed by the
/// two alignment padding bytes).
pub(crate) fn is_arrow_file_header(bytes: &[u8]) -> bool {
    bytes.len() >= 8 && bytes.starts_with(b"ARROW1") && bytes[6] == 0 && bytes[7] == 0
}

/// Detection helper for an Arrow IPC stream header. Requires the continuation
/// marker, a plausible metadata length, and a valid FlatBuffers `Message`
/// whose header is a `Schema` message.
pub(crate) fn is_arrow_stream_header(bytes: &[u8]) -> bool {
    if bytes.len() < 12 || bytes[..4] != [0xFF, 0xFF, 0xFF, 0xFF] {
        return false;
    }
    let meta_len = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]) as usize;
    if !(8..=MAX_MESSAGE_METADATA_BYTES).contains(&meta_len) {
        return false;
    }
    let end = match 8usize.checked_add(meta_len) {
        Some(end) if end <= bytes.len() => end,
        _ => return false,
    };
    let fb = Fb {
        data: &bytes[8..end],
    };
    let Ok(root) = fb.root() else {
        return false;
    };
    matches!(
        fb.scalar_u8(root, 1, 0),
        Ok(1) if fb.field(root, 2).ok().flatten().is_some()
    )
}

struct Fb<'a> {
    data: &'a [u8],
}

impl<'a> Fb<'a> {
    fn range(&self, pos: usize, len: usize) -> Result<&'a [u8], String> {
        let end = pos
            .checked_add(len)
            .ok_or_else(|| "Arrow IPC: metadata offset overflow".to_string())?;
        self.data
            .get(pos..end)
            .ok_or_else(|| "Arrow IPC: metadata out of bounds".to_string())
    }

    fn u8(&self, pos: usize) -> Result<u8, String> {
        Ok(self.range(pos, 1)?[0])
    }

    fn i16(&self, pos: usize) -> Result<i16, String> {
        let bytes = self.range(pos, 2)?;
        Ok(i16::from_le_bytes([bytes[0], bytes[1]]))
    }

    fn u16(&self, pos: usize) -> Result<u16, String> {
        let bytes = self.range(pos, 2)?;
        Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    fn i32(&self, pos: usize) -> Result<i32, String> {
        let bytes = self.range(pos, 4)?;
        Ok(i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn u32(&self, pos: usize) -> Result<u32, String> {
        let bytes = self.range(pos, 4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn i64(&self, pos: usize) -> Result<i64, String> {
        let bytes = self.range(pos, 8)?;
        Ok(i64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]))
    }

    fn root(&self) -> Result<usize, String> {
        let offset = self.u32(0)? as usize;
        if offset == 0 || offset >= self.data.len() {
            return Err("Arrow IPC: invalid FlatBuffers root offset".to_string());
        }
        self.check_table(offset)?;
        Ok(offset)
    }

    fn check_table(&self, table: usize) -> Result<usize, String> {
        let offset = self.i32(table)?;
        if offset == 0 {
            return Err("Arrow IPC: invalid FlatBuffers vtable offset".to_string());
        }
        // FlatBuffers stores a signed soffset: a positive value points back to a
        // vtable written before the table, while a negative value points forward
        // to a deduplicated vtable shared with a later table (common for
        // multi-column and nested schemas emitted by pyarrow).
        let vtable = if offset > 0 {
            table.checked_sub(offset as usize)
        } else {
            table.checked_add(offset.unsigned_abs() as usize)
        }
        .ok_or_else(|| "Arrow IPC: invalid FlatBuffers vtable".to_string())?;
        let vtable_len = self.u16(vtable)? as usize;
        if vtable_len < 4 {
            return Err("Arrow IPC: malformed FlatBuffers vtable length".to_string());
        }
        let _ = self.range(vtable, vtable_len)?;
        Ok(vtable)
    }

    fn vtable(&self, table: usize) -> Result<usize, String> {
        self.check_table(table)
    }

    fn field(&self, table: usize, index: usize) -> Result<Option<usize>, String> {
        let vtable = self.vtable(table)?;
        let vtable_len = self.u16(vtable)? as usize;
        let slot = index
            .checked_mul(2)
            .and_then(|value| value.checked_add(4))
            .ok_or_else(|| "Arrow IPC: field index overflow".to_string())?;
        if slot + 2 > vtable_len {
            return Ok(None);
        }
        let offset = self.u16(vtable + slot)? as usize;
        if offset == 0 {
            return Ok(None);
        }
        let pos = table
            .checked_add(offset)
            .ok_or_else(|| "Arrow IPC: field offset overflow".to_string())?;
        if pos >= self.data.len() {
            return Err("Arrow IPC: field offset out of bounds".to_string());
        }
        Ok(Some(pos))
    }

    fn indirect(&self, pos: usize) -> Result<usize, String> {
        let offset = self.u32(pos)? as usize;
        if offset == 0 {
            return Err("Arrow IPC: null FlatBuffers offset".to_string());
        }
        let target = pos
            .checked_add(offset)
            .ok_or_else(|| "Arrow IPC: FlatBuffers offset overflow".to_string())?;
        if target >= self.data.len() {
            return Err("Arrow IPC: FlatBuffers offset out of bounds".to_string());
        }
        Ok(target)
    }

    fn string_at(&self, pos: usize) -> Result<String, String> {
        let len = self.u32(pos)? as usize;
        if len > MAX_STRING_BYTES {
            return Err(format!(
                "Arrow IPC: metadata string length {len} exceeds limit {MAX_STRING_BYTES}"
            ));
        }
        let bytes = self.range(pos + 4, len)?;
        std::str::from_utf8(bytes)
            .map(str::to_string)
            .map_err(|error| format!("Arrow IPC: invalid UTF-8 string in metadata: {error}"))
    }

    fn string_field(&self, table: usize, index: usize) -> Result<Option<String>, String> {
        let Some(pos) = self.field(table, index)? else {
            return Ok(None);
        };
        let target = self.indirect(pos)?;
        self.string_at(target).map(Some)
    }

    fn table_field(&self, table: usize, index: usize) -> Result<Option<usize>, String> {
        let Some(pos) = self.field(table, index)? else {
            return Ok(None);
        };
        let target = self.indirect(pos)?;
        self.check_table(target)?;
        Ok(Some(target))
    }

    fn vector_field(
        &self,
        table: usize,
        index: usize,
        elem_size: usize,
    ) -> Result<Option<(usize, usize)>, String> {
        let Some(pos) = self.field(table, index)? else {
            return Ok(None);
        };
        let vector = self.indirect(pos)?;
        let len = self.u32(vector)? as usize;
        if len > MAX_VECTOR_LEN {
            return Err(format!(
                "Arrow IPC: metadata vector length {len} exceeds limit {MAX_VECTOR_LEN}"
            ));
        }
        let start = vector
            .checked_add(4)
            .ok_or_else(|| "Arrow IPC: vector offset overflow".to_string())?;
        let total = len
            .checked_mul(elem_size)
            .ok_or_else(|| "Arrow IPC: vector byte length overflow".to_string())?;
        let end = start
            .checked_add(total)
            .ok_or_else(|| "Arrow IPC: vector end overflow".to_string())?;
        if end > self.data.len() {
            return Err("Arrow IPC: vector extends past metadata".to_string());
        }
        Ok(Some((start, len)))
    }

    fn scalar_i16(&self, table: usize, index: usize, default: i16) -> Result<i16, String> {
        match self.field(table, index)? {
            Some(pos) => self.i16(pos),
            None => Ok(default),
        }
    }

    fn scalar_i32(&self, table: usize, index: usize, default: i32) -> Result<i32, String> {
        match self.field(table, index)? {
            Some(pos) => self.i32(pos),
            None => Ok(default),
        }
    }

    fn scalar_i64(&self, table: usize, index: usize, default: i64) -> Result<i64, String> {
        match self.field(table, index)? {
            Some(pos) => self.i64(pos),
            None => Ok(default),
        }
    }

    fn scalar_u8(&self, table: usize, index: usize, default: u8) -> Result<u8, String> {
        match self.field(table, index)? {
            Some(pos) => self.u8(pos),
            None => Ok(default),
        }
    }

    fn scalar_bool(&self, table: usize, index: usize, default: bool) -> Result<bool, String> {
        match self.field(table, index)? {
            Some(pos) => Ok(self.u8(pos)? != 0),
            None => Ok(default),
        }
    }
}

fn metadata_version_name(version: i16) -> &'static str {
    match version {
        0 => "V1",
        1 => "V2",
        2 => "V3",
        3 => "V4",
        4 => "V5",
        _ => "unknown",
    }
}

fn type_name(id: u8) -> &'static str {
    match id {
        0 => "none",
        1 => "null",
        2 => "int",
        3 => "floating_point",
        4 => "binary",
        5 => "utf8",
        6 => "bool",
        7 => "decimal",
        8 => "date",
        9 => "time",
        10 => "timestamp",
        11 => "interval",
        12 => "list",
        13 => "struct",
        14 => "union",
        15 => "fixed_size_binary",
        16 => "fixed_size_list",
        17 => "map",
        18 => "duration",
        19 => "large_binary",
        20 => "large_utf8",
        21 => "large_list",
        22 => "run_end_encoded",
        23 => "binary_view",
        24 => "utf8_view",
        25 => "list_view",
        26 => "large_list_view",
        _ => "unknown",
    }
}

fn header_kind_name(id: u8) -> &'static str {
    match id {
        0 => "none",
        1 => "schema",
        2 => "dictionary_batch",
        3 => "record_batch",
        4 => "tensor",
        5 => "sparse_tensor",
        _ => "unknown",
    }
}

#[derive(Default)]
struct ParseState {
    field_count: usize,
    truncated: bool,
}

fn cap_message(err: String) -> String {
    err
}

fn parse_key_values(
    fb: &Fb<'_>,
    table: usize,
    field_index: usize,
    state: &mut ParseState,
) -> Result<Option<Value>, String> {
    let Some((start, len)) = fb.vector_field(table, field_index, 4)? else {
        return Ok(None);
    };
    let mut map = Map::new();
    let limit = len.min(MAX_METADATA_PAIRS);
    if len > limit {
        state.truncated = true;
    }
    for index in 0..limit {
        let elem = start
            .checked_add(
                index
                    .checked_mul(4)
                    .ok_or_else(|| cap_message("Arrow IPC: vector index overflow".to_string()))?,
            )
            .ok_or_else(|| cap_message("Arrow IPC: vector index overflow".to_string()))?;
        let target = fb.indirect(elem).map_err(cap_message)?;
        fb.check_table(target).map_err(cap_message)?;
        let key = fb
            .string_field(target, 0)
            .map_err(cap_message)?
            .unwrap_or_default();
        let value = fb
            .string_field(target, 1)
            .map_err(cap_message)?
            .unwrap_or_default();
        map.insert(key, Value::String(value));
    }
    Ok(Some(Value::Object(map)))
}

fn parse_int_type(fb: &Fb<'_>, pos: usize) -> Result<Value, String> {
    let bit_width = fb.scalar_i32(pos, 0, 0)?;
    let signed = fb.scalar_bool(pos, 1, false)?;
    Ok(json!({
        "bit_width": bit_width,
        "signed": signed,
    }))
}

fn parse_type(fb: &Fb<'_>, type_id: u8, type_pos: Option<usize>) -> Result<Value, String> {
    let mut object = Map::new();
    object.insert(
        "type".to_string(),
        Value::String(type_name(type_id).to_string()),
    );
    object.insert("type_id".to_string(), Value::from(type_id));
    let Some(pos) = type_pos else {
        return Ok(Value::Object(object));
    };
    match type_id {
        2 => {
            let details = parse_int_type(fb, pos)?;
            if let Value::Object(details) = details {
                for (key, value) in details {
                    object.insert(key, value);
                }
            }
        }
        3 => {
            let precision = fb.scalar_i16(pos, 0, 0)?;
            let name = match precision {
                0 => "half",
                1 => "single",
                2 => "double",
                _ => "unknown",
            };
            object.insert("precision".to_string(), Value::String(name.to_string()));
        }
        7 => {
            object.insert(
                "precision".to_string(),
                Value::from(fb.scalar_i32(pos, 0, 0)?),
            );
            object.insert("scale".to_string(), Value::from(fb.scalar_i32(pos, 1, 0)?));
            object.insert(
                "bit_width".to_string(),
                Value::from(fb.scalar_i32(pos, 2, 128)?),
            );
        }
        8 => {
            let unit = fb.scalar_i16(pos, 0, 1)?;
            object.insert(
                "unit".to_string(),
                Value::String(
                    match unit {
                        0 => "day",
                        1 => "millisecond",
                        _ => "unknown",
                    }
                    .to_string(),
                ),
            );
        }
        9 => {
            let unit = fb.scalar_i16(pos, 0, 1)?;
            object.insert(
                "unit".to_string(),
                Value::String(time_unit_name(unit).to_string()),
            );
            object.insert(
                "bit_width".to_string(),
                Value::from(fb.scalar_i32(pos, 1, 32)?),
            );
        }
        10 => {
            let unit = fb.scalar_i16(pos, 0, 0)?;
            object.insert(
                "unit".to_string(),
                Value::String(time_unit_name(unit).to_string()),
            );
            if let Some(timezone) = fb.string_field(pos, 1)? {
                object.insert("timezone".to_string(), Value::String(timezone));
            }
        }
        11 => {
            let unit = fb.scalar_i16(pos, 0, 0)?;
            object.insert(
                "unit".to_string(),
                Value::String(
                    match unit {
                        0 => "year_month",
                        1 => "day_time",
                        2 => "month_day_nano",
                        _ => "unknown",
                    }
                    .to_string(),
                ),
            );
        }
        14 => {
            let mode = fb.scalar_i16(pos, 0, 0)?;
            object.insert(
                "mode".to_string(),
                Value::String(
                    match mode {
                        0 => "sparse",
                        1 => "dense",
                        _ => "unknown",
                    }
                    .to_string(),
                ),
            );
            if let Some((start, len)) = fb.vector_field(pos, 1, 4)? {
                let mut ids = Vec::new();
                for index in 0..len.min(MAX_VECTOR_LEN) {
                    let elem = start
                        .checked_add(index.saturating_mul(4))
                        .ok_or_else(|| "Arrow IPC: union type id overflow".to_string())?;
                    ids.push(Value::from(fb.i32(elem)?));
                }
                object.insert("type_ids".to_string(), Value::Array(ids));
            }
        }
        15 => {
            object.insert(
                "byte_width".to_string(),
                Value::from(fb.scalar_i32(pos, 0, 0)?),
            );
        }
        16 => {
            object.insert(
                "list_size".to_string(),
                Value::from(fb.scalar_i32(pos, 0, 0)?),
            );
        }
        17 => {
            object.insert(
                "keys_sorted".to_string(),
                Value::Bool(fb.scalar_bool(pos, 0, false)?),
            );
        }
        18 => {
            let unit = fb.scalar_i16(pos, 0, 1)?;
            object.insert(
                "unit".to_string(),
                Value::String(time_unit_name(unit).to_string()),
            );
        }
        _ => {}
    }
    Ok(Value::Object(object))
}

fn time_unit_name(unit: i16) -> &'static str {
    match unit {
        0 => "second",
        1 => "millisecond",
        2 => "microsecond",
        3 => "nanosecond",
        _ => "unknown",
    }
}

fn parse_dictionary_encoding(fb: &Fb<'_>, pos: usize) -> Result<Value, String> {
    let id = fb.scalar_i64(pos, 0, 0)?;
    let index_type = fb
        .table_field(pos, 1)?
        .map(|target| parse_int_type(fb, target))
        .transpose()?;
    let ordered = fb.scalar_bool(pos, 2, false)?;
    let kind = fb.scalar_i16(pos, 3, 0)?;
    let mut object = Map::new();
    object.insert("id".to_string(), Value::from(id));
    if let Some(index_type) = index_type {
        object.insert("index_type".to_string(), index_type);
    }
    object.insert("is_ordered".to_string(), Value::Bool(ordered));
    object.insert(
        "kind".to_string(),
        Value::String(if kind == 0 { "dense_array" } else { "unknown" }.to_string()),
    );
    Ok(Value::Object(object))
}

fn parse_field(
    fb: &Fb<'_>,
    pos: usize,
    depth: usize,
    state: &mut ParseState,
) -> Result<Value, String> {
    if depth > MAX_NESTING {
        return Err(format!(
            "Arrow IPC: schema nesting exceeds limit {MAX_NESTING}"
        ));
    }
    if state.field_count >= MAX_FIELDS {
        state.truncated = true;
        return Err(format!(
            "Arrow IPC: schema field count exceeds limit {MAX_FIELDS}"
        ));
    }
    state.field_count += 1;
    let name = fb.string_field(pos, 0)?.unwrap_or_default();
    let nullable = fb.scalar_bool(pos, 1, false)?;
    let type_id = fb.scalar_u8(pos, 2, 0)?;
    let type_pos = fb.table_field(pos, 3)?;
    let field_type = parse_type(fb, type_id, type_pos)?;
    let dictionary = fb
        .table_field(pos, 4)?
        .map(|target| parse_dictionary_encoding(fb, target))
        .transpose()?;
    let mut children = Vec::new();
    if let Some((start, len)) = fb.vector_field(pos, 5, 4)? {
        for index in 0..len {
            let elem = start
                .checked_add(
                    index
                        .checked_mul(4)
                        .ok_or_else(|| "Arrow IPC: field vector overflow".to_string())?,
                )
                .ok_or_else(|| "Arrow IPC: field vector overflow".to_string())?;
            let target = fb.indirect(elem)?;
            fb.check_table(target)?;
            children.push(parse_field(fb, target, depth + 1, state)?);
        }
    }
    let custom_metadata = parse_key_values(fb, pos, 6, state)?;
    let mut object = Map::new();
    object.insert("name".to_string(), Value::String(name));
    object.insert("nullable".to_string(), Value::Bool(nullable));
    object.insert("type".to_string(), field_type);
    if let Some(dictionary) = dictionary {
        object.insert("dictionary".to_string(), dictionary);
    }
    if !children.is_empty() {
        object.insert("children".to_string(), Value::Array(children));
    }
    if let Some(custom_metadata) = custom_metadata {
        object.insert("custom_metadata".to_string(), custom_metadata);
    }
    Ok(Value::Object(object))
}

fn parse_schema(fb: &Fb<'_>, pos: usize, state: &mut ParseState) -> Result<Value, String> {
    let endianness = fb.scalar_i16(pos, 0, 0)?;
    let mut fields = Vec::new();
    if let Some((start, len)) = fb.vector_field(pos, 1, 4)? {
        for index in 0..len {
            let elem = start
                .checked_add(
                    index
                        .checked_mul(4)
                        .ok_or_else(|| "Arrow IPC: schema fields overflow".to_string())?,
                )
                .ok_or_else(|| "Arrow IPC: schema fields overflow".to_string())?;
            let target = fb.indirect(elem)?;
            fb.check_table(target)?;
            fields.push(parse_field(fb, target, 0, state)?);
        }
    }
    let custom_metadata = parse_key_values(fb, pos, 2, state)?;
    let features = match fb.vector_field(pos, 3, 8)? {
        Some((start, len)) => {
            let mut values = Vec::new();
            for index in 0..len.min(MAX_FIELDS) {
                let feature = fb.i64(start + index * 8)?;
                values.push(Value::String(
                    match feature {
                        0 => "UNUSED",
                        1 => "DICTIONARY_REPLACEMENT",
                        2 => "COMPRESSED_BODY",
                        _ => "UNKNOWN",
                    }
                    .to_string(),
                ));
            }
            Some(Value::Array(values))
        }
        None => None,
    };
    let mut object = Map::new();
    object.insert(
        "endianness".to_string(),
        Value::String(if endianness == 0 { "little" } else { "big" }.to_string()),
    );
    object.insert("fields".to_string(), Value::Array(fields));
    if let Some(custom_metadata) = custom_metadata {
        object.insert("custom_metadata".to_string(), custom_metadata);
    }
    if let Some(features) = features {
        object.insert("features".to_string(), features);
    }
    Ok(Value::Object(object))
}

fn column_type_parts(field: &Value) -> (u8, String) {
    let ty = field.get("type");
    let type_id = ty
        .and_then(|value| value.get("type_id"))
        .and_then(Value::as_u64)
        .and_then(|value| u8::try_from(value).ok())
        .unwrap_or(0);
    let type_name = ty
        .and_then(|value| value.get("type"))
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_string();
    (type_id, type_name)
}

#[derive(Clone, Debug)]
struct FieldLayout {
    nodes: usize,
    buffers: usize,
    self_buffers: usize,
    children: Vec<FieldLayout>,
}

fn build_field_layout(
    field: &Value,
    variadic_counts: &[i64],
    variadic_cursor: &mut usize,
    ignore_dictionary: bool,
) -> Option<FieldLayout> {
    if !ignore_dictionary && field.get("dictionary").is_some() {
        return Some(FieldLayout {
            nodes: 1,
            buffers: 2,
            self_buffers: 2,
            children: Vec::new(),
        });
    }
    let (type_id, _) = column_type_parts(field);
    let ty = field.get("type")?;
    let children = field
        .get("children")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    match type_id {
        1 => Some(FieldLayout {
            nodes: 1,
            buffers: 0,
            self_buffers: 0,
            children: Vec::new(),
        }),
        2 | 3 | 6 | 7 | 8 | 9 | 10 | 11 | 15 | 18 => Some(FieldLayout {
            nodes: 1,
            buffers: 2,
            self_buffers: 2,
            children: Vec::new(),
        }),
        4 | 5 | 19 | 20 => Some(FieldLayout {
            nodes: 1,
            buffers: 3,
            self_buffers: 3,
            children: Vec::new(),
        }),
        23 | 24 => {
            if !children.is_empty() {
                return None;
            }
            let variadic = match variadic_counts.get(*variadic_cursor) {
                Some(&count) if count >= 0 => {
                    *variadic_cursor = (*variadic_cursor).checked_add(1)?;
                    usize::try_from(count).ok()?
                }
                Some(_) => return None,
                None => 0,
            };
            if variadic > MAX_BUFFERS_PER_BATCH {
                return None;
            }
            let self_buffers = 2usize.checked_add(variadic)?;
            Some(FieldLayout {
                nodes: 1,
                buffers: self_buffers,
                self_buffers,
                children: Vec::new(),
            })
        }
        12 | 17 | 21 | 25 | 26 => {
            if children.len() != 1 {
                return None;
            }
            let self_buffers = if matches!(type_id, 25 | 26) { 3 } else { 2 };
            let child = build_field_layout(&children[0], variadic_counts, variadic_cursor, false)?;
            Some(FieldLayout {
                nodes: child.nodes.checked_add(1)?,
                buffers: child.buffers.checked_add(self_buffers)?,
                self_buffers,
                children: vec![child],
            })
        }
        16 => {
            if children.len() != 1 {
                return None;
            }
            let child = build_field_layout(&children[0], variadic_counts, variadic_cursor, false)?;
            Some(FieldLayout {
                nodes: child.nodes.checked_add(1)?,
                buffers: child.buffers.checked_add(1)?,
                self_buffers: 1,
                children: vec![child],
            })
        }
        13 => {
            let mut nodes = 1usize;
            let mut buffers = 1usize;
            let mut child_layouts = Vec::with_capacity(children.len());
            for child in children {
                let layout = build_field_layout(child, variadic_counts, variadic_cursor, false)?;
                nodes = nodes.checked_add(layout.nodes)?;
                buffers = buffers.checked_add(layout.buffers)?;
                child_layouts.push(layout);
            }
            Some(FieldLayout {
                nodes,
                buffers,
                self_buffers: 1,
                children: child_layouts,
            })
        }
        14 => {
            let dense = ty.get("mode").and_then(Value::as_str) == Some("dense");
            let self_buffers = if dense { 2usize } else { 1usize };
            let mut nodes = 1usize;
            let mut buffers = self_buffers;
            let mut child_layouts = Vec::with_capacity(children.len());
            for child in children {
                let layout = build_field_layout(child, variadic_counts, variadic_cursor, false)?;
                nodes = nodes.checked_add(layout.nodes)?;
                buffers = buffers.checked_add(layout.buffers)?;
                child_layouts.push(layout);
            }
            Some(FieldLayout {
                nodes,
                buffers,
                self_buffers,
                children: child_layouts,
            })
        }
        22 => {
            if children.len() != 2 {
                return None;
            }
            let mut nodes = 1usize;
            let mut buffers = 0usize;
            let mut child_layouts = Vec::with_capacity(2);
            for child in children {
                let layout = build_field_layout(child, variadic_counts, variadic_cursor, false)?;
                nodes = nodes.checked_add(layout.nodes)?;
                buffers = buffers.checked_add(layout.buffers)?;
                child_layouts.push(layout);
            }
            Some(FieldLayout {
                nodes,
                buffers,
                self_buffers: 0,
                children: child_layouts,
            })
        }
        _ => None,
    }
}

fn column_summary(field: &Value, node: Option<&Value>, reason: &str) -> Value {
    let (type_id, type_name) = column_type_parts(field);
    let mut object = Map::new();
    object.insert(
        "name".to_string(),
        Value::String(
            field
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
        ),
    );
    object.insert("type".to_string(), Value::String(type_name));
    object.insert("type_id".to_string(), Value::from(type_id));
    object.insert("decoded".to_string(), Value::Bool(false));
    object.insert("reason".to_string(), Value::String(reason.to_string()));
    if let Some(node) = node {
        if let Some(length) = node.get("length") {
            object.insert("length".to_string(), length.clone());
        }
        if let Some(null_count) = node.get("null_count") {
            object.insert("null_count".to_string(), null_count.clone());
        }
    }
    if let Some(dictionary) = field.get("dictionary") {
        if let Some(id) = dictionary.get("id") {
            object.insert("dictionary_id".to_string(), id.clone());
        }
        object.insert("dictionary".to_string(), dictionary.clone());
    }
    Value::Object(object)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BodyCompressionCodec {
    Lz4Frame,
    Zstd,
}

struct PreparedBatch<'a> {
    body: Cow<'a, [u8]>,
    buffers: Cow<'a, [Value]>,
}

fn compressed_buffer_error(detail: impl std::fmt::Display) -> String {
    format!("Arrow IPC: compressed buffer decompression failed: {detail}")
}

fn parse_body_compression(record_batch: &Value) -> Result<Option<BodyCompressionCodec>, String> {
    let Some(compression) = record_batch.get("compression") else {
        return Ok(None);
    };
    let method = compression
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    if method != "buffer" {
        return Err(format!("unsupported body compression method '{method}'"));
    }
    let codec = compression
        .get("codec")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    match codec {
        "lz4_frame" => Ok(Some(BodyCompressionCodec::Lz4Frame)),
        "zstd" => Ok(Some(BodyCompressionCodec::Zstd)),
        other => Err(format!("unsupported body compression codec '{other}'")),
    }
}

fn decompress_buffer_with_reader<R: std::io::Read>(
    decoder: R,
    expected: usize,
    codec: &str,
) -> Result<Vec<u8>, String> {
    let limit = expected
        .checked_add(1)
        .ok_or_else(|| format!("{codec} uncompressed length overflow"))?;
    let mut limited = decoder.take(limit as u64);
    let mut decoded = Vec::new();
    let initial = expected.min(64 * 1024);
    decoded
        .try_reserve(initial)
        .map_err(|_| format!("{codec} decompression buffer exceeds address space"))?;
    limited
        .read_to_end(&mut decoded)
        .map_err(|error| format!("{codec} decode error: {error}"))?;
    if decoded.len() > expected {
        return Err(format!(
            "{codec} output exceeds declared uncompressed length {expected}"
        ));
    }
    if decoded.len() != expected {
        return Err(format!(
            "{codec} decompressed length {} does not match declared length {expected}",
            decoded.len()
        ));
    }
    Ok(decoded)
}

fn decompress_compressed_payload(
    codec: BodyCompressionCodec,
    payload: &[u8],
    expected: usize,
) -> Result<Vec<u8>, String> {
    match codec {
        BodyCompressionCodec::Lz4Frame => {
            let decoder = lz4_flex::frame::FrameDecoder::new(payload);
            decompress_buffer_with_reader(decoder, expected, "lz4_frame")
        }
        BodyCompressionCodec::Zstd => {
            let decoder = zstd::stream::read::Decoder::new(std::io::Cursor::new(payload))
                .map_err(|error| format!("zstd decode error: {error}"))?;
            decompress_buffer_with_reader(decoder, expected, "zstd")
        }
    }
}

fn append_prepared_buffer(destination: &mut Vec<u8>, data: &[u8]) -> Result<(i64, i64), String> {
    if data.is_empty() {
        return Ok((0, 0));
    }
    let aligned = align8(destination.len())?;
    let padding = aligned
        .checked_sub(destination.len())
        .ok_or_else(|| "prepared body alignment overflow".to_string())?;
    let additional = padding
        .checked_add(data.len())
        .ok_or_else(|| "prepared body size overflow".to_string())?;
    destination
        .try_reserve(additional)
        .map_err(|_| "prepared body exceeds address space".to_string())?;
    destination.resize(aligned, 0);
    let offset = i64::try_from(destination.len())
        .map_err(|_| "prepared buffer offset exceeds address space".to_string())?;
    destination.extend_from_slice(data);
    let length = i64::try_from(data.len())
        .map_err(|_| "prepared buffer length exceeds address space".to_string())?;
    Ok((offset, length))
}

fn prepare_single_compressed_buffer(
    codec: BodyCompressionCodec,
    body: &[u8],
    buffer: &Value,
    prepared_body: &mut Vec<u8>,
    decompressed_total: &mut usize,
    compressed_input_total: &mut usize,
) -> Result<(i64, i64), String> {
    let offset_i64 = buffer
        .get("offset")
        .and_then(Value::as_i64)
        .ok_or_else(|| "buffer metadata is missing offset".to_string())?;
    let length_i64 = buffer
        .get("length")
        .and_then(Value::as_i64)
        .ok_or_else(|| "buffer metadata is missing length".to_string())?;
    if offset_i64 < 0 || length_i64 < 0 {
        return Err("negative buffer offset or length".to_string());
    }
    let offset = usize::try_from(offset_i64)
        .map_err(|_| "buffer offset exceeds address space".to_string())?;
    let length = usize::try_from(length_i64)
        .map_err(|_| "buffer length exceeds address space".to_string())?;
    let end = offset
        .checked_add(length)
        .ok_or_else(|| "buffer range overflow".to_string())?;
    let stored = body
        .get(offset..end)
        .ok_or_else(|| "buffer extends past message body".to_string())?;
    if stored.is_empty() {
        return Ok((0, 0));
    }
    let prefix = stored
        .get(..8)
        .ok_or_else(|| "buffer is too short for uncompressed length prefix".to_string())?;
    let declared = i64::from_le_bytes([
        prefix[0], prefix[1], prefix[2], prefix[3], prefix[4], prefix[5], prefix[6], prefix[7],
    ]);
    let payload = &stored[8..];
    let remaining = MAX_DECOMPRESSED_BATCH_BYTES.saturating_sub(*decompressed_total);
    if declared == -1 {
        if payload.len() > remaining {
            return Err(format!(
                "uncompressed buffer length {} exceeds remaining batch limit {remaining}",
                payload.len()
            ));
        }
        let result = append_prepared_buffer(prepared_body, payload)?;
        *decompressed_total = decompressed_total
            .checked_add(payload.len())
            .ok_or_else(|| "decompressed batch size overflow".to_string())?;
        return Ok(result);
    }
    if declared < 0 {
        return Err(format!("invalid uncompressed length prefix {declared}"));
    }
    let expected = usize::try_from(declared)
        .map_err(|_| format!("declared uncompressed length {declared} exceeds address space"))?;
    if expected > MAX_DECOMPRESSED_BUFFER_BYTES {
        return Err(format!(
            "declared uncompressed length {expected} exceeds buffer limit {MAX_DECOMPRESSED_BUFFER_BYTES}"
        ));
    }
    if expected == 0 && payload.is_empty() {
        return Ok((0, 0));
    }
    if expected > remaining {
        return Err(format!(
            "declared uncompressed length {expected} exceeds remaining batch limit {remaining}"
        ));
    }
    let input_remaining = MAX_COMPRESSED_BATCH_INPUT_BYTES.saturating_sub(*compressed_input_total);
    if payload.len() > input_remaining {
        return Err(format!(
            "compressed input length {} exceeds batch limit {MAX_COMPRESSED_BATCH_INPUT_BYTES}",
            payload.len()
        ));
    }
    let input_total = compressed_input_total
        .checked_add(payload.len())
        .ok_or_else(|| "compressed input size overflow".to_string())?;
    *compressed_input_total = input_total;
    let decoded = decompress_compressed_payload(codec, payload, expected)?;
    if decoded.len() != expected {
        return Err(format!(
            "decompressed length {} does not match declared length {expected}",
            decoded.len()
        ));
    }
    let result = append_prepared_buffer(prepared_body, &decoded)?;
    *decompressed_total = decompressed_total
        .checked_add(decoded.len())
        .ok_or_else(|| "decompressed batch size overflow".to_string())?;
    Ok(result)
}

fn error_buffer_value(error: &str) -> Value {
    json!({
        "offset": 0,
        "length": 0,
        "decode_error": error,
    })
}

fn prepare_batch_body<'a>(
    record_batch: &Value,
    buffers: &'a [Value],
    body: &'a [u8],
) -> PreparedBatch<'a> {
    let codec = match parse_body_compression(record_batch) {
        Ok(Some(codec)) => codec,
        Ok(None) => {
            return PreparedBatch {
                body: Cow::Borrowed(body),
                buffers: Cow::Borrowed(buffers),
            };
        }
        Err(error) => {
            let error = compressed_buffer_error(error);
            return PreparedBatch {
                body: Cow::Borrowed(body),
                buffers: Cow::Owned(buffers.iter().map(|_| error_buffer_value(&error)).collect()),
            };
        }
    };
    let mut prepared_body = Vec::new();
    let mut prepared_buffers = Vec::with_capacity(buffers.len());
    let mut cache: BTreeMap<(i64, i64), Result<(i64, i64), String>> = BTreeMap::new();
    let mut decompressed_total = 0usize;
    let mut compressed_input_total = 0usize;
    for buffer in buffers {
        let key = match (
            buffer.get("offset").and_then(Value::as_i64),
            buffer.get("length").and_then(Value::as_i64),
        ) {
            (Some(offset), Some(length)) => Some((offset, length)),
            _ => None,
        };
        let result = if let Some(key) = key {
            if let Some(cached) = cache.get(&key) {
                cached.clone()
            } else {
                let prepared = prepare_single_compressed_buffer(
                    codec,
                    body,
                    buffer,
                    &mut prepared_body,
                    &mut decompressed_total,
                    &mut compressed_input_total,
                )
                .map_err(compressed_buffer_error);
                cache.insert(key, prepared.clone());
                prepared
            }
        } else {
            Err(compressed_buffer_error(
                "buffer metadata is missing offset or length",
            ))
        };
        match result {
            Ok((offset, length)) => prepared_buffers.push(json!({
                "offset": offset,
                "length": length,
            })),
            Err(error) => prepared_buffers.push(error_buffer_value(&error)),
        }
    }
    PreparedBatch {
        body: Cow::Owned(prepared_body),
        buffers: Cow::Owned(prepared_buffers),
    }
}

fn read_column_buffer<'a>(body: &'a [u8], buffer: &Value) -> Result<&'a [u8], String> {
    if let Some(error) = buffer.get("decode_error").and_then(Value::as_str) {
        return Err(error.to_string());
    }
    let offset = buffer
        .get("offset")
        .and_then(Value::as_i64)
        .ok_or_else(|| "Arrow IPC: missing column buffer offset".to_string())?;
    let length = buffer
        .get("length")
        .and_then(Value::as_i64)
        .ok_or_else(|| "Arrow IPC: missing column buffer length".to_string())?;
    if offset < 0 || length < 0 {
        return Err("Arrow IPC: negative column buffer offset or length".to_string());
    }
    let offset = usize::try_from(offset)
        .map_err(|_| "Arrow IPC: column buffer offset exceeds address space".to_string())?;
    let length = usize::try_from(length)
        .map_err(|_| "Arrow IPC: column buffer length exceeds address space".to_string())?;
    let end = offset
        .checked_add(length)
        .ok_or_else(|| "Arrow IPC: column buffer range overflow".to_string())?;
    body.get(offset..end)
        .ok_or_else(|| "Arrow IPC: column buffer extends past body".to_string())
}

fn read_column_uint(
    bytes: &[u8],
    offset: usize,
    width: usize,
    big_endian: bool,
) -> Result<u64, String> {
    let end = offset
        .checked_add(width)
        .ok_or_else(|| "Arrow IPC: column read overflow".to_string())?;
    let slice = bytes
        .get(offset..end)
        .ok_or_else(|| "Arrow IPC: column data is truncated".to_string())?;
    let mut value = 0u64;
    if big_endian {
        for byte in slice {
            value = (value << 8) | u64::from(*byte);
        }
    } else {
        for (index, byte) in slice.iter().enumerate() {
            value |= u64::from(*byte) << (index * 8);
        }
    }
    Ok(value)
}

fn read_column_signed(
    bytes: &[u8],
    offset: usize,
    width: usize,
    big_endian: bool,
) -> Result<i64, String> {
    let value = read_column_uint(bytes, offset, width, big_endian)?;
    let shift = 64usize.saturating_sub(width.saturating_mul(8));
    Ok(((value << shift) as i64) >> shift)
}

fn arrow_float_value(value: f64) -> Value {
    if value.is_nan() {
        json!({"$float": "nan"})
    } else if value.is_infinite() {
        if value.is_sign_negative() {
            json!({"$float": "-inf"})
        } else {
            json!({"$float": "inf"})
        }
    } else {
        serde_json::Number::from_f64(value)
            .map(Value::Number)
            .unwrap_or(Value::Null)
    }
}

fn half_bits_to_f64(bits: u16) -> f64 {
    let sign = if bits & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exponent = (bits >> 10) & 0x1f;
    let mantissa = bits & 0x03ff;
    match exponent {
        0 => {
            if mantissa == 0 {
                sign * 0.0
            } else {
                sign * f64::from(mantissa) * 2f64.powi(-24)
            }
        }
        0x1f => {
            if mantissa == 0 {
                sign * f64::INFINITY
            } else {
                f64::NAN
            }
        }
        _ => sign * (1.0 + f64::from(mantissa) / 1024.0) * 2f64.powi(i32::from(exponent) - 15),
    }
}

fn format_decimal(unscaled: i128, scale: i32) -> Result<String, String> {
    if !(-64..=64).contains(&scale) {
        return Err(format!("Arrow IPC: decimal scale {scale} exceeds limit"));
    }
    let negative = unscaled < 0;
    let digits = unscaled.unsigned_abs().to_string();
    let sign = if negative { "-" } else { "" };
    if scale <= 0 {
        let zeros = (-scale) as usize;
        let mut output = String::with_capacity(sign.len() + digits.len() + zeros);
        output.push_str(sign);
        output.push_str(&digits);
        for _ in 0..zeros {
            output.push('0');
        }
        return Ok(output);
    }
    let scale = scale as usize;
    let mut output = String::new();
    output.push_str(sign);
    if digits.len() <= scale {
        output.push_str("0.");
        for _ in 0..(scale - digits.len()) {
            output.push('0');
        }
        output.push_str(&digits);
    } else {
        let split = digits.len() - scale;
        output.push_str(&digits[..split]);
        output.push('.');
        output.push_str(&digits[split..]);
    }
    Ok(output)
}

fn validity_bit(bits: &[u8], row: usize, null_count: i64) -> Result<bool, String> {
    if bits.is_empty() {
        if null_count > 0 {
            return Err("Arrow IPC: null_count is non-zero without a validity bitmap".to_string());
        }
        return Ok(true);
    }
    let byte = bits
        .get(row / 8)
        .ok_or_else(|| "Arrow IPC: validity bitmap is too short".to_string())?;
    Ok((byte >> (row % 8)) & 1 != 0)
}

fn truncate_bytes_for_json(bytes: &[u8]) -> (&[u8], bool) {
    if bytes.len() > MAX_DECODED_VALUE_BYTES {
        (&bytes[..MAX_DECODED_VALUE_BYTES], true)
    } else {
        (bytes, false)
    }
}

fn validate_validity_length(validity: &[u8], rows: usize) -> Result<(), String> {
    if validity.is_empty() {
        return Ok(());
    }
    let needed = rows
        .checked_add(7)
        .map(|value| value / 8)
        .ok_or_else(|| "Arrow IPC: row count overflow".to_string())?;
    if validity.len() < needed {
        return Err(format!(
            "Arrow IPC: validity bitmap length {} is smaller than required {needed}",
            validity.len()
        ));
    }
    Ok(())
}

fn flat_type_supported(type_id: u8) -> bool {
    matches!(
        type_id,
        1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 | 9 | 10 | 11 | 15 | 18 | 19 | 20
    )
}

fn decode_flat_column(
    field: &Value,
    node: &Value,
    buffers: &[Value],
    body: &[u8],
    big_endian: bool,
    max_rows: usize,
) -> Result<Value, String> {
    let ty = field
        .get("type")
        .ok_or_else(|| "Arrow IPC: schema field is missing type".to_string())?;
    let (type_id, type_name) = column_type_parts(field);
    let total_i64 = node
        .get("length")
        .and_then(Value::as_i64)
        .ok_or_else(|| "Arrow IPC: field node is missing length".to_string())?;
    if total_i64 < 0 {
        return Err("Arrow IPC: negative field node length".to_string());
    }
    let total = usize::try_from(total_i64)
        .map_err(|_| "Arrow IPC: field node length exceeds address space".to_string())?;
    let null_count = node.get("null_count").and_then(Value::as_i64).unwrap_or(0);
    let limit = total.min(max_rows);
    let mut values: Vec<Value> = Vec::with_capacity(limit);
    let mut nulls_decoded = 0usize;
    let truncated = limit < total;
    let mut value_truncated = false;
    let mut encoding: Option<&'static str> = None;
    let mut validity_present = true;

    if type_id == 1 {
        values = vec![Value::Null; limit];
        nulls_decoded = limit;
        validity_present = false;
    } else if matches!(type_id, 4 | 5 | 19 | 20) {
        if buffers.len() < 3 {
            return Err("Arrow IPC: binary/string column requires three buffers".to_string());
        }
        let validity = read_column_buffer(body, &buffers[0])?;
        let offsets = read_column_buffer(body, &buffers[1])?;
        let data = read_column_buffer(body, &buffers[2])?;
        validate_validity_length(validity, total)?;
        let offset_width = if matches!(type_id, 19 | 20) {
            8usize
        } else {
            4usize
        };
        let offset_bytes = total
            .checked_add(1)
            .and_then(|count| count.checked_mul(offset_width))
            .ok_or_else(|| "Arrow IPC: offsets buffer size overflow".to_string())?;
        if offsets.len() < offset_bytes {
            return Err("Arrow IPC: offsets buffer is truncated".to_string());
        }
        let is_utf8 = matches!(type_id, 5 | 20);
        if !is_utf8 {
            encoding = Some("hex");
        }
        for row in 0..limit {
            if !validity_bit(validity, row, null_count)? {
                nulls_decoded += 1;
                values.push(Value::Null);
                continue;
            }
            let start_pos = row
                .checked_mul(offset_width)
                .ok_or_else(|| "Arrow IPC: offset position overflow".to_string())?;
            let end_pos = row
                .checked_add(1)
                .and_then(|next| next.checked_mul(offset_width))
                .ok_or_else(|| "Arrow IPC: offset position overflow".to_string())?;
            let start = usize::try_from(read_column_uint(
                offsets,
                start_pos,
                offset_width,
                big_endian,
            )?)
            .map_err(|_| "Arrow IPC: offset exceeds address space".to_string())?;
            let end = usize::try_from(read_column_uint(
                offsets,
                end_pos,
                offset_width,
                big_endian,
            )?)
            .map_err(|_| "Arrow IPC: offset exceeds address space".to_string())?;
            if start > end || end > data.len() {
                return Err(format!(
                    "Arrow IPC: invalid string/binary offsets [{start}, {end}) for row {row}"
                ));
            }
            let slice = &data[start..end];
            let (limited, cut) = truncate_bytes_for_json(slice);
            if cut {
                value_truncated = true;
            }
            if is_utf8 {
                let text = String::from_utf8_lossy(limited).into_owned();
                values.push(Value::String(text));
            } else {
                values.push(Value::String(hex_lower(limited)));
            }
        }
    } else {
        if buffers.len() < 2 {
            return Err("Arrow IPC: column requires validity and data buffers".to_string());
        }
        let validity = read_column_buffer(body, &buffers[0])?;
        let data = read_column_buffer(body, &buffers[1])?;
        validate_validity_length(validity, total)?;
        match type_id {
            2 => {
                let bit_width = ty.get("bit_width").and_then(Value::as_i64).unwrap_or(0);
                let width = match bit_width {
                    8 => 1usize,
                    16 => 2,
                    32 => 4,
                    64 => 8,
                    other => {
                        return Err(format!("Arrow IPC: unsupported integer bit width {other}"));
                    }
                };
                let signed = ty.get("signed").and_then(Value::as_bool).unwrap_or(false);
                let required = total
                    .checked_mul(width)
                    .ok_or_else(|| "Arrow IPC: data buffer size overflow".to_string())?;
                if data.len() < required {
                    return Err("Arrow IPC: integer data buffer is truncated".to_string());
                }
                for row in 0..limit {
                    if !validity_bit(validity, row, null_count)? {
                        nulls_decoded += 1;
                        values.push(Value::Null);
                        continue;
                    }
                    let offset = row
                        .checked_mul(width)
                        .ok_or_else(|| "Arrow IPC: data offset overflow".to_string())?;
                    if signed {
                        values.push(Value::from(read_column_signed(
                            data, offset, width, big_endian,
                        )?));
                    } else {
                        values.push(Value::from(read_column_uint(
                            data, offset, width, big_endian,
                        )?));
                    }
                }
            }
            3 => {
                let precision = ty
                    .get("precision")
                    .and_then(Value::as_str)
                    .unwrap_or("double");
                let width = match precision {
                    "half" => 2usize,
                    "single" => 4,
                    "double" => 8,
                    other => {
                        return Err(format!("Arrow IPC: unsupported floating precision {other}"));
                    }
                };
                let required = total
                    .checked_mul(width)
                    .ok_or_else(|| "Arrow IPC: data buffer size overflow".to_string())?;
                if data.len() < required {
                    return Err("Arrow IPC: floating data buffer is truncated".to_string());
                }
                for row in 0..limit {
                    if !validity_bit(validity, row, null_count)? {
                        nulls_decoded += 1;
                        values.push(Value::Null);
                        continue;
                    }
                    let offset = row
                        .checked_mul(width)
                        .ok_or_else(|| "Arrow IPC: data offset overflow".to_string())?;
                    let value = match width {
                        2 => {
                            let bits = read_column_uint(data, offset, 2, big_endian)? as u16;
                            half_bits_to_f64(bits)
                        }
                        4 => {
                            let bits = read_column_uint(data, offset, 4, big_endian)? as u32;
                            f64::from(f32::from_bits(bits))
                        }
                        _ => {
                            let bits = read_column_uint(data, offset, 8, big_endian)?;
                            f64::from_bits(bits)
                        }
                    };
                    values.push(arrow_float_value(value));
                }
            }
            6 => {
                let needed = total
                    .checked_add(7)
                    .map(|value| value / 8)
                    .ok_or_else(|| "Arrow IPC: boolean bitmap overflow".to_string())?;
                if data.len() < needed {
                    return Err("Arrow IPC: boolean data bitmap is truncated".to_string());
                }
                for row in 0..limit {
                    if !validity_bit(validity, row, null_count)? {
                        nulls_decoded += 1;
                        values.push(Value::Null);
                        continue;
                    }
                    let byte = data
                        .get(row / 8)
                        .ok_or_else(|| "Arrow IPC: boolean data bitmap is truncated".to_string())?;
                    values.push(Value::Bool((byte >> (row % 8)) & 1 != 0));
                }
            }
            15 => {
                let byte_width = ty.get("byte_width").and_then(Value::as_i64).unwrap_or(-1);
                if byte_width < 0 {
                    return Err("Arrow IPC: invalid fixed-size binary width".to_string());
                }
                let width = usize::try_from(byte_width).map_err(|_| {
                    "Arrow IPC: fixed-size binary width exceeds address space".to_string()
                })?;
                let required = total
                    .checked_mul(width)
                    .ok_or_else(|| "Arrow IPC: data buffer size overflow".to_string())?;
                if data.len() < required {
                    return Err("Arrow IPC: fixed-size binary data buffer is truncated".to_string());
                }
                encoding = Some("hex");
                for row in 0..limit {
                    if !validity_bit(validity, row, null_count)? {
                        nulls_decoded += 1;
                        values.push(Value::Null);
                        continue;
                    }
                    let offset = row
                        .checked_mul(width)
                        .ok_or_else(|| "Arrow IPC: data offset overflow".to_string())?;
                    let end = offset
                        .checked_add(width)
                        .ok_or_else(|| "Arrow IPC: data offset overflow".to_string())?;
                    let slice = data
                        .get(offset..end)
                        .ok_or_else(|| "Arrow IPC: data is truncated".to_string())?;
                    let (limited, cut) = truncate_bytes_for_json(slice);
                    if cut {
                        value_truncated = true;
                    }
                    values.push(Value::String(hex_lower(limited)));
                }
            }
            7 => {
                let bit_width = ty.get("bit_width").and_then(Value::as_i64).unwrap_or(128);
                if bit_width != 128 {
                    return Err(format!(
                        "Arrow IPC: decimal bit width {bit_width} is not decoded"
                    ));
                }
                let scale = ty
                    .get("scale")
                    .and_then(Value::as_i64)
                    .and_then(|value| i32::try_from(value).ok())
                    .unwrap_or(0);
                let required = total
                    .checked_mul(16)
                    .ok_or_else(|| "Arrow IPC: data buffer size overflow".to_string())?;
                if data.len() < required {
                    return Err("Arrow IPC: decimal data buffer is truncated".to_string());
                }
                for row in 0..limit {
                    if !validity_bit(validity, row, null_count)? {
                        nulls_decoded += 1;
                        values.push(Value::Null);
                        continue;
                    }
                    let offset = row
                        .checked_mul(16)
                        .ok_or_else(|| "Arrow IPC: data offset overflow".to_string())?;
                    let low = read_column_uint(data, offset, 8, big_endian)?;
                    let high = read_column_uint(data, offset + 8, 8, big_endian)?;
                    let bits = if big_endian {
                        ((low as u128) << 64) | u128::from(high)
                    } else {
                        (u128::from(high) << 64) | u128::from(low)
                    };
                    values.push(Value::String(format_decimal(bits as i128, scale)?));
                }
            }
            8 => {
                let width = if ty.get("unit").and_then(Value::as_str) == Some("day") {
                    4usize
                } else {
                    8usize
                };
                let required = total
                    .checked_mul(width)
                    .ok_or_else(|| "Arrow IPC: data buffer size overflow".to_string())?;
                if data.len() < required {
                    return Err("Arrow IPC: date data buffer is truncated".to_string());
                }
                for row in 0..limit {
                    if !validity_bit(validity, row, null_count)? {
                        nulls_decoded += 1;
                        values.push(Value::Null);
                        continue;
                    }
                    let offset = row
                        .checked_mul(width)
                        .ok_or_else(|| "Arrow IPC: data offset overflow".to_string())?;
                    values.push(Value::from(read_column_signed(
                        data, offset, width, big_endian,
                    )?));
                }
            }
            9 => {
                let bit_width = ty.get("bit_width").and_then(Value::as_i64).unwrap_or(32);
                let width = match bit_width {
                    32 => 4usize,
                    64 => 8,
                    other => {
                        return Err(format!("Arrow IPC: unsupported time bit width {other}"));
                    }
                };
                let required = total
                    .checked_mul(width)
                    .ok_or_else(|| "Arrow IPC: data buffer size overflow".to_string())?;
                if data.len() < required {
                    return Err("Arrow IPC: time data buffer is truncated".to_string());
                }
                for row in 0..limit {
                    if !validity_bit(validity, row, null_count)? {
                        nulls_decoded += 1;
                        values.push(Value::Null);
                        continue;
                    }
                    let offset = row
                        .checked_mul(width)
                        .ok_or_else(|| "Arrow IPC: data offset overflow".to_string())?;
                    values.push(Value::from(read_column_signed(
                        data, offset, width, big_endian,
                    )?));
                }
            }
            10 | 18 => {
                let required = total
                    .checked_mul(8)
                    .ok_or_else(|| "Arrow IPC: data buffer size overflow".to_string())?;
                if data.len() < required {
                    return Err(
                        "Arrow IPC: timestamp/duration data buffer is truncated".to_string()
                    );
                }
                for row in 0..limit {
                    if !validity_bit(validity, row, null_count)? {
                        nulls_decoded += 1;
                        values.push(Value::Null);
                        continue;
                    }
                    let offset = row
                        .checked_mul(8)
                        .ok_or_else(|| "Arrow IPC: data offset overflow".to_string())?;
                    values.push(Value::from(read_column_signed(
                        data, offset, 8, big_endian,
                    )?));
                }
            }
            11 => {
                let unit = ty.get("unit").and_then(Value::as_str).unwrap_or("unknown");
                let width = match unit {
                    "year_month" => 4usize,
                    "day_time" => 8,
                    "month_day_nano" => 16,
                    other => {
                        return Err(format!("Arrow IPC: unsupported interval unit {other}"));
                    }
                };
                let required = total
                    .checked_mul(width)
                    .ok_or_else(|| "Arrow IPC: data buffer size overflow".to_string())?;
                if data.len() < required {
                    return Err("Arrow IPC: interval data buffer is truncated".to_string());
                }
                for row in 0..limit {
                    if !validity_bit(validity, row, null_count)? {
                        nulls_decoded += 1;
                        values.push(Value::Null);
                        continue;
                    }
                    let offset = row
                        .checked_mul(width)
                        .ok_or_else(|| "Arrow IPC: data offset overflow".to_string())?;
                    match unit {
                        "year_month" => {
                            let months = read_column_signed(data, offset, 4, big_endian)?;
                            values.push(json!({"months": months}));
                        }
                        "day_time" => {
                            let days = read_column_signed(data, offset, 4, big_endian)?;
                            let milliseconds_offset = offset
                                .checked_add(4)
                                .ok_or_else(|| "Arrow IPC: data offset overflow".to_string())?;
                            let milliseconds =
                                read_column_signed(data, milliseconds_offset, 4, big_endian)?;
                            values.push(json!({
                                "days": days,
                                "milliseconds": milliseconds,
                            }));
                        }
                        _ => {
                            let months = read_column_signed(data, offset, 4, big_endian)?;
                            let days_offset = offset
                                .checked_add(4)
                                .ok_or_else(|| "Arrow IPC: data offset overflow".to_string())?;
                            let days = read_column_signed(data, days_offset, 4, big_endian)?;
                            let nanoseconds_offset = offset
                                .checked_add(8)
                                .ok_or_else(|| "Arrow IPC: data offset overflow".to_string())?;
                            let nanoseconds =
                                read_column_signed(data, nanoseconds_offset, 8, big_endian)?;
                            values.push(json!({
                                "months": months,
                                "days": days,
                                "nanoseconds": nanoseconds,
                            }));
                        }
                    }
                }
            }
            other => {
                return Err(format!(
                    "Arrow IPC: unsupported type id {other} for value decoding"
                ));
            }
        }
    }
    let decoded_count = values.len();
    let mut object = Map::new();
    object.insert(
        "name".to_string(),
        Value::String(
            field
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
        ),
    );
    object.insert("type".to_string(), Value::String(type_name));
    object.insert("type_id".to_string(), Value::from(type_id));
    object.insert("decoded".to_string(), Value::Bool(true));
    object.insert("length".to_string(), Value::from(total as u64));
    object.insert("null_count".to_string(), Value::from(null_count));
    object.insert(
        "decoded_count".to_string(),
        Value::from(decoded_count as u64),
    );
    object.insert(
        "decoded_null_count".to_string(),
        Value::from(nulls_decoded as u64),
    );
    object.insert(
        "validity_present".to_string(),
        Value::Bool(validity_present),
    );
    object.insert("values".to_string(), Value::Array(values));
    if truncated || value_truncated {
        object.insert("truncated".to_string(), Value::Bool(true));
    }
    if limit < total {
        object.insert("sampled".to_string(), Value::Bool(true));
    }
    if let Some(encoding) = encoding {
        object.insert("encoding".to_string(), Value::String(encoding.to_string()));
    }
    Ok(Value::Object(object))
}

#[derive(Clone, Default)]
struct DictionaryEntry {
    decoded: bool,
    values: Vec<Value>,
    total_length: usize,
    truncated: bool,
}

fn node_meta(node: &Value) -> Result<(usize, i64), String> {
    let total_i64 = node
        .get("length")
        .and_then(Value::as_i64)
        .ok_or_else(|| "Arrow IPC: field node is missing length".to_string())?;
    if total_i64 < 0 {
        return Err("Arrow IPC: negative field node length".to_string());
    }
    let total = usize::try_from(total_i64)
        .map_err(|_| "Arrow IPC: field node length exceeds address space".to_string())?;
    let null_count = node.get("null_count").and_then(Value::as_i64).unwrap_or(0);
    Ok((total, null_count))
}

fn column_buffer<'a>(body: &'a [u8], buffers: &[Value], index: usize) -> Result<&'a [u8], String> {
    let buffer = buffers
        .get(index)
        .ok_or_else(|| "Arrow IPC: column buffer metadata is missing".to_string())?;
    read_column_buffer(body, buffer)
}

type ChildBufferSlice<'a> = (&'a [Value], &'a [Value]);

fn child_slices<'a>(
    nodes: &'a [Value],
    buffers: &'a [Value],
    layout: &FieldLayout,
) -> Result<Vec<ChildBufferSlice<'a>>, String> {
    let mut result = Vec::with_capacity(layout.children.len());
    let mut node_cursor = 1usize;
    let mut buffer_cursor = layout.self_buffers;
    for child in &layout.children {
        let node_end = node_cursor
            .checked_add(child.nodes)
            .ok_or_else(|| "Arrow IPC: nested field node count overflow".to_string())?;
        let buffer_end = buffer_cursor
            .checked_add(child.buffers)
            .ok_or_else(|| "Arrow IPC: nested column buffer count overflow".to_string())?;
        let child_nodes = nodes
            .get(node_cursor..node_end)
            .ok_or_else(|| "Arrow IPC: missing nested field node metadata".to_string())?;
        let child_buffers = buffers
            .get(buffer_cursor..buffer_end)
            .ok_or_else(|| "Arrow IPC: missing nested column buffer metadata".to_string())?;
        result.push((child_nodes, child_buffers));
        node_cursor = node_end;
        buffer_cursor = buffer_end;
    }
    Ok(result)
}

fn column_values_array(column: &Value) -> Vec<Value> {
    column
        .get("values")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn column_total_length(column: &Value) -> Result<usize, String> {
    let length = column
        .get("length")
        .and_then(Value::as_u64)
        .ok_or_else(|| "Arrow IPC: decoded column is missing length".to_string())?;
    usize::try_from(length)
        .map_err(|_| "Arrow IPC: decoded column length exceeds address space".to_string())
}

fn column_is_truncated(column: &Value) -> bool {
    column
        .get("truncated")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || column
            .get("sampled")
            .and_then(Value::as_bool)
            .unwrap_or(false)
}

fn omitted_value_marker(reason: &str) -> Value {
    json!({ "$omitted": reason })
}

fn read_offset_value(
    bytes: &[u8],
    offset: usize,
    width: usize,
    big_endian: bool,
) -> Result<usize, String> {
    let value = read_column_signed(bytes, offset, width, big_endian)?;
    if value < 0 {
        return Err(format!("Arrow IPC: negative offset {value}"));
    }
    usize::try_from(value).map_err(|_| "Arrow IPC: offset exceeds address space".to_string())
}

fn append_child_slice(
    elements: &mut Vec<Value>,
    child_values: &[Value],
    start: usize,
    end: usize,
    budget: &mut usize,
) -> bool {
    if start > end {
        return false;
    }
    let available_end = end.min(child_values.len());
    let mut omitted = false;
    if start > available_end {
        if start < end {
            elements.push(omitted_value_marker("child value beyond decode limit"));
            omitted = true;
        }
        return omitted;
    }
    for value in &child_values[start..available_end] {
        if *budget == 0 {
            omitted = true;
            break;
        }
        *budget -= 1;
        elements.push(value.clone());
    }
    if available_end < end {
        omitted = true;
    }
    if omitted {
        elements.push(omitted_value_marker("nested value omitted by decode limit"));
    }
    omitted
}

#[allow(clippy::too_many_arguments)]
fn build_column_object(
    field: &Value,
    type_id: u8,
    type_name: String,
    total: usize,
    null_count: i64,
    values: Vec<Value>,
    nulls_decoded: usize,
    validity_present: bool,
    truncated: bool,
    sampled: bool,
    children: Vec<Value>,
    encoding: Option<&'static str>,
) -> Value {
    let decoded_count = values.len();
    let mut object = Map::new();
    object.insert(
        "name".to_string(),
        Value::String(
            field
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
        ),
    );
    object.insert("type".to_string(), Value::String(type_name));
    object.insert("type_id".to_string(), Value::from(type_id));
    object.insert("decoded".to_string(), Value::Bool(true));
    object.insert("length".to_string(), Value::from(total as u64));
    object.insert("null_count".to_string(), Value::from(null_count));
    object.insert(
        "decoded_count".to_string(),
        Value::from(decoded_count as u64),
    );
    object.insert(
        "decoded_null_count".to_string(),
        Value::from(nulls_decoded as u64),
    );
    object.insert(
        "validity_present".to_string(),
        Value::Bool(validity_present),
    );
    object.insert("values".to_string(), Value::Array(values));
    if !children.is_empty() {
        object.insert("children".to_string(), Value::Array(children));
    }
    if truncated {
        object.insert("truncated".to_string(), Value::Bool(true));
    }
    if sampled {
        object.insert("sampled".to_string(), Value::Bool(true));
    }
    if let Some(encoding) = encoding {
        object.insert("encoding".to_string(), Value::String(encoding.to_string()));
    }
    Value::Object(object)
}

#[allow(clippy::too_many_arguments)]
fn decode_child_columns(
    field: &Value,
    layout: &FieldLayout,
    nodes: &[Value],
    buffers: &[Value],
    body: &[u8],
    big_endian: bool,
    max_rows: usize,
    budget: &mut usize,
    dictionaries: &BTreeMap<i64, DictionaryEntry>,
    depth: usize,
) -> Result<(Vec<Value>, Vec<Vec<Value>>), String> {
    let empty = Vec::new();
    let child_fields = field
        .get("children")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    if child_fields.len() != layout.children.len() {
        return Err("Arrow IPC: nested field children do not match layout".to_string());
    }
    let slices = child_slices(nodes, buffers, layout)?;
    let mut child_columns = Vec::with_capacity(child_fields.len());
    let mut child_values = Vec::with_capacity(child_fields.len());
    for (index, child_field) in child_fields.iter().enumerate() {
        let (child_nodes, child_buffers) = slices[index];
        let column = decode_column_node(
            child_field,
            &layout.children[index],
            child_nodes,
            child_buffers,
            body,
            big_endian,
            max_rows,
            budget,
            dictionaries,
            depth + 1,
        )?;
        child_values.push(column_values_array(&column));
        child_columns.push(column);
    }
    Ok((child_columns, child_values))
}

fn dictionary_index_type(dictionary: &Value) -> Result<(usize, bool), String> {
    let index_type = dictionary.get("index_type");
    let raw_width = index_type
        .and_then(|value| value.get("bit_width"))
        .and_then(Value::as_i64)
        .unwrap_or(32);
    let bit_width = if raw_width == 0 { 32 } else { raw_width };
    let width = match bit_width {
        8 => 1usize,
        16 => 2,
        32 => 4,
        64 => 8,
        other => {
            return Err(format!(
                "Arrow IPC: unsupported dictionary index bit width {other}"
            ));
        }
    };
    let signed = index_type
        .and_then(|value| value.get("signed"))
        .and_then(Value::as_bool)
        .unwrap_or(true);
    Ok((width, signed))
}

#[allow(clippy::too_many_arguments)]
fn decode_dictionary_column(
    field: &Value,
    layout: &FieldLayout,
    total: usize,
    null_count: i64,
    buffers: &[Value],
    body: &[u8],
    big_endian: bool,
    max_rows: usize,
    budget: &mut usize,
    dictionaries: &BTreeMap<i64, DictionaryEntry>,
    depth: usize,
) -> Result<Value, String> {
    if depth > MAX_NESTING {
        return Err(format!(
            "Arrow IPC: column nesting exceeds limit {MAX_NESTING}"
        ));
    }
    if layout.self_buffers < 2 {
        return Err("Arrow IPC: dictionary column layout is invalid".to_string());
    }
    let dictionary = field
        .get("dictionary")
        .ok_or_else(|| "Arrow IPC: dictionary encoding metadata is missing".to_string())?;
    let id = dictionary
        .get("id")
        .and_then(Value::as_i64)
        .ok_or_else(|| "Arrow IPC: dictionary encoding is missing id".to_string())?;
    let entry = dictionaries
        .get(&id)
        .ok_or_else(|| format!("Arrow IPC: dictionary {id} is not available"))?;
    if !entry.decoded {
        return Err(format!(
            "Arrow IPC: dictionary {id} payload was not decoded"
        ));
    }
    let validity = column_buffer(body, buffers, 0)?;
    let data = column_buffer(body, buffers, 1)?;
    validate_validity_length(validity, total)?;
    let (width, signed) = dictionary_index_type(dictionary)?;
    let required = total
        .checked_mul(width)
        .ok_or_else(|| "Arrow IPC: dictionary index buffer size overflow".to_string())?;
    if data.len() < required {
        return Err("Arrow IPC: dictionary index data buffer is truncated".to_string());
    }
    let limit = total.min(max_rows).min(*budget);
    let mut values = Vec::with_capacity(limit);
    let mut nulls_decoded = 0usize;
    let mut value_truncated = entry.truncated;
    for row in 0..limit {
        if !validity_bit(validity, row, null_count)? {
            nulls_decoded += 1;
            values.push(Value::Null);
            continue;
        }
        let offset = row
            .checked_mul(width)
            .ok_or_else(|| "Arrow IPC: dictionary index offset overflow".to_string())?;
        let raw = if signed {
            let signed_value = read_column_signed(data, offset, width, big_endian)?;
            if signed_value < 0 {
                return Err(format!("Arrow IPC: negative dictionary index at row {row}"));
            }
            signed_value as u64
        } else {
            read_column_uint(data, offset, width, big_endian)?
        };
        let index = usize::try_from(raw)
            .map_err(|_| "Arrow IPC: dictionary index exceeds address space".to_string())?;
        if index >= entry.total_length {
            return Err(format!(
                "Arrow IPC: dictionary index {index} out of bounds for dictionary length {}",
                entry.total_length
            ));
        }
        if let Some(value) = entry.values.get(index) {
            values.push(value.clone());
        } else {
            value_truncated = true;
            values.push(omitted_value_marker("dictionary value beyond decode limit"));
        }
    }
    let decoded_count = values.len();
    *budget = budget.saturating_sub(decoded_count);
    let (type_id, type_name) = column_type_parts(field);
    let truncated = limit < total || value_truncated;
    let mut column = build_column_object(
        field,
        type_id,
        type_name,
        total,
        null_count,
        values,
        nulls_decoded,
        true,
        truncated,
        limit < total,
        Vec::new(),
        None,
    );
    if let Some(object) = column.as_object_mut() {
        object.insert("dictionary_id".to_string(), Value::from(id));
        object.insert("dictionary_encoded".to_string(), Value::Bool(true));
        object.insert(
            "dictionary_length".to_string(),
            Value::from(entry.total_length as u64),
        );
        object.insert(
            "dictionary_truncated".to_string(),
            Value::Bool(entry.truncated),
        );
        object.insert("dictionary".to_string(), dictionary.clone());
    }
    Ok(column)
}

#[allow(clippy::too_many_arguments)]
fn decode_list_column(
    field: &Value,
    layout: &FieldLayout,
    nodes: &[Value],
    buffers: &[Value],
    body: &[u8],
    big_endian: bool,
    total: usize,
    null_count: i64,
    type_id: u8,
    type_name: String,
    max_rows: usize,
    budget: &mut usize,
    dictionaries: &BTreeMap<i64, DictionaryEntry>,
    depth: usize,
) -> Result<Value, String> {
    if layout.self_buffers < 2 {
        return Err("Arrow IPC: list column layout is invalid".to_string());
    }
    let limit = total.min(max_rows).min(*budget);
    *budget = budget.saturating_sub(limit);
    let validity = column_buffer(body, buffers, 0)?;
    let offsets = column_buffer(body, buffers, 1)?;
    validate_validity_length(validity, total)?;
    let width = if type_id == 21 { 8usize } else { 4usize };
    let needed = total
        .checked_add(1)
        .and_then(|count| count.checked_mul(width))
        .ok_or_else(|| "Arrow IPC: list offsets buffer size overflow".to_string())?;
    if offsets.len() < needed {
        return Err("Arrow IPC: list offsets buffer is truncated".to_string());
    }
    let (child_columns, child_value_lists) = decode_child_columns(
        field,
        layout,
        nodes,
        buffers,
        body,
        big_endian,
        usize::MAX,
        budget,
        dictionaries,
        depth,
    )?;
    let child_total = column_total_length(
        child_columns
            .first()
            .ok_or_else(|| "Arrow IPC: list column is missing its child".to_string())?,
    )?;
    let child_values = child_value_lists.first().map(Vec::as_slice).unwrap_or(&[]);
    let mut values = Vec::with_capacity(limit);
    let mut nulls_decoded = 0usize;
    let mut value_truncated = false;
    let mut emitted_budget = MAX_DECODED_VALUES_PER_BATCH;
    for row in 0..limit {
        if !validity_bit(validity, row, null_count)? {
            nulls_decoded += 1;
            values.push(Value::Null);
            continue;
        }
        let start_pos = row
            .checked_mul(width)
            .ok_or_else(|| "Arrow IPC: list offset position overflow".to_string())?;
        let end_pos = row
            .checked_add(1)
            .and_then(|next| next.checked_mul(width))
            .ok_or_else(|| "Arrow IPC: list offset position overflow".to_string())?;
        let start = read_offset_value(offsets, start_pos, width, big_endian)?;
        let end = read_offset_value(offsets, end_pos, width, big_endian)?;
        if start > end || end > child_total {
            return Err(format!(
                "Arrow IPC: invalid list offsets [{start}, {end}) for row {row}"
            ));
        }
        let mut elements = Vec::new();
        if append_child_slice(&mut elements, child_values, start, end, &mut emitted_budget) {
            value_truncated = true;
        }
        values.push(Value::Array(elements));
    }
    let truncated =
        limit < total || value_truncated || child_columns.iter().any(column_is_truncated);
    Ok(build_column_object(
        field,
        type_id,
        type_name,
        total,
        null_count,
        values,
        nulls_decoded,
        true,
        truncated,
        limit < total,
        child_columns,
        None,
    ))
}

#[allow(clippy::too_many_arguments)]
fn decode_fixed_size_list_column(
    field: &Value,
    layout: &FieldLayout,
    nodes: &[Value],
    buffers: &[Value],
    body: &[u8],
    big_endian: bool,
    total: usize,
    null_count: i64,
    max_rows: usize,
    budget: &mut usize,
    dictionaries: &BTreeMap<i64, DictionaryEntry>,
    depth: usize,
) -> Result<Value, String> {
    if layout.self_buffers < 1 {
        return Err("Arrow IPC: fixed-size list layout is invalid".to_string());
    }
    let ty = field
        .get("type")
        .ok_or_else(|| "Arrow IPC: schema field is missing type".to_string())?;
    let list_size_i64 = ty.get("list_size").and_then(Value::as_i64).unwrap_or(0);
    if list_size_i64 < 0 {
        return Err("Arrow IPC: negative fixed-size list size".to_string());
    }
    let list_size = usize::try_from(list_size_i64)
        .map_err(|_| "Arrow IPC: fixed-size list size exceeds address space".to_string())?;
    let required_child_rows = total
        .checked_mul(list_size)
        .ok_or_else(|| "Arrow IPC: fixed-size list child length overflow".to_string())?;
    let limit = total.min(max_rows).min(*budget);
    *budget = budget.saturating_sub(limit);
    let validity = column_buffer(body, buffers, 0)?;
    validate_validity_length(validity, total)?;
    let (child_columns, child_value_lists) = decode_child_columns(
        field,
        layout,
        nodes,
        buffers,
        body,
        big_endian,
        usize::MAX,
        budget,
        dictionaries,
        depth,
    )?;
    let child_total = column_total_length(
        child_columns
            .first()
            .ok_or_else(|| "Arrow IPC: fixed-size list is missing its child".to_string())?,
    )?;
    if child_total < required_child_rows {
        return Err(format!(
            "Arrow IPC: fixed-size list child length {child_total} is smaller than required {required_child_rows}"
        ));
    }
    let child_values = child_value_lists.first().map(Vec::as_slice).unwrap_or(&[]);
    let mut values = Vec::with_capacity(limit);
    let mut nulls_decoded = 0usize;
    let mut value_truncated = false;
    let mut emitted_budget = MAX_DECODED_VALUES_PER_BATCH;
    for row in 0..limit {
        if !validity_bit(validity, row, null_count)? {
            nulls_decoded += 1;
            values.push(Value::Null);
            continue;
        }
        let start = row
            .checked_mul(list_size)
            .ok_or_else(|| "Arrow IPC: fixed-size list offset overflow".to_string())?;
        let end = start
            .checked_add(list_size)
            .ok_or_else(|| "Arrow IPC: fixed-size list offset overflow".to_string())?;
        let mut elements = Vec::new();
        if append_child_slice(&mut elements, child_values, start, end, &mut emitted_budget) {
            value_truncated = true;
        }
        values.push(Value::Array(elements));
    }
    let truncated =
        limit < total || value_truncated || child_columns.iter().any(column_is_truncated);
    Ok(build_column_object(
        field,
        16,
        "fixed_size_list".to_string(),
        total,
        null_count,
        values,
        nulls_decoded,
        true,
        truncated,
        limit < total,
        child_columns,
        None,
    ))
}

#[allow(clippy::too_many_arguments)]
fn decode_struct_column(
    field: &Value,
    layout: &FieldLayout,
    nodes: &[Value],
    buffers: &[Value],
    body: &[u8],
    big_endian: bool,
    total: usize,
    null_count: i64,
    max_rows: usize,
    budget: &mut usize,
    dictionaries: &BTreeMap<i64, DictionaryEntry>,
    depth: usize,
) -> Result<Value, String> {
    if layout.self_buffers < 1 {
        return Err("Arrow IPC: struct layout is invalid".to_string());
    }
    let limit = total.min(max_rows).min(*budget);
    *budget = budget.saturating_sub(limit);
    let validity = column_buffer(body, buffers, 0)?;
    validate_validity_length(validity, total)?;
    let (child_columns, child_value_lists) = decode_child_columns(
        field,
        layout,
        nodes,
        buffers,
        body,
        big_endian,
        limit,
        budget,
        dictionaries,
        depth,
    )?;
    for (index, child_column) in child_columns.iter().enumerate() {
        let child_total = column_total_length(child_column)?;
        if child_total != total {
            return Err(format!(
                "Arrow IPC: struct child {index} length {child_total} does not match struct length {total}"
            ));
        }
    }
    let empty = Vec::new();
    let child_fields = field
        .get("children")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    let child_names: Vec<String> = child_fields
        .iter()
        .enumerate()
        .map(|(index, child)| {
            child
                .get("name")
                .and_then(Value::as_str)
                .filter(|name| !name.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format!("field_{index}"))
        })
        .collect();
    let mut values = Vec::with_capacity(limit);
    let mut nulls_decoded = 0usize;
    let mut value_truncated = false;
    let mut emitted_budget = MAX_DECODED_VALUES_PER_BATCH;
    for row in 0..limit {
        if !validity_bit(validity, row, null_count)? {
            nulls_decoded += 1;
            values.push(Value::Null);
            continue;
        }
        let mut object = Map::new();
        let mut omitted = false;
        for (index, child_values) in child_value_lists.iter().enumerate() {
            if emitted_budget == 0 {
                omitted = true;
                break;
            }
            emitted_budget -= 1;
            let name = child_names
                .get(index)
                .cloned()
                .unwrap_or_else(|| format!("field_{index}"));
            if let Some(value) = child_values.get(row) {
                object.insert(name, value.clone());
            } else {
                value_truncated = true;
                object.insert(
                    name,
                    omitted_value_marker("struct child value beyond decode limit"),
                );
            }
        }
        if omitted {
            value_truncated = true;
            object.insert("$truncated".to_string(), Value::Bool(true));
        }
        values.push(Value::Object(object));
    }
    let truncated =
        limit < total || value_truncated || child_columns.iter().any(column_is_truncated);
    Ok(build_column_object(
        field,
        13,
        "struct".to_string(),
        total,
        null_count,
        values,
        nulls_decoded,
        true,
        truncated,
        limit < total,
        child_columns,
        None,
    ))
}

#[allow(clippy::too_many_arguments)]
fn decode_union_column(
    field: &Value,
    layout: &FieldLayout,
    nodes: &[Value],
    buffers: &[Value],
    body: &[u8],
    big_endian: bool,
    total: usize,
    null_count: i64,
    max_rows: usize,
    budget: &mut usize,
    dictionaries: &BTreeMap<i64, DictionaryEntry>,
    depth: usize,
) -> Result<Value, String> {
    let ty = field
        .get("type")
        .ok_or_else(|| "Arrow IPC: schema field is missing type".to_string())?;
    let dense = ty.get("mode").and_then(Value::as_str) == Some("dense");
    let expected_self_buffers = if dense { 2 } else { 1 };
    if layout.self_buffers < expected_self_buffers {
        return Err("Arrow IPC: union column layout is invalid".to_string());
    }
    let empty = Vec::new();
    let child_fields = field
        .get("children")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    let child_count = layout.children.len();
    if child_fields.len() != child_count {
        return Err("Arrow IPC: union children do not match layout".to_string());
    }
    let mut type_id_map = Vec::with_capacity(child_count);
    match ty.get("type_ids").and_then(Value::as_array) {
        Some(ids) if !ids.is_empty() => {
            if ids.len() != child_count {
                return Err(
                    "Arrow IPC: union type id table length does not match children".to_string(),
                );
            }
            for value in ids {
                let id = value
                    .as_i64()
                    .and_then(|v| i32::try_from(v).ok())
                    .ok_or_else(|| "Arrow IPC: invalid union type id".to_string())?;
                type_id_map.push(id);
            }
        }
        _ => {
            for index in 0..child_count {
                let id = i32::try_from(index).map_err(|_| {
                    "Arrow IPC: union child index exceeds type id range".to_string()
                })?;
                type_id_map.push(id);
            }
        }
    }
    let limit = total.min(max_rows).min(*budget);
    *budget = budget.saturating_sub(limit);
    let type_ids_buffer = column_buffer(body, buffers, 0)?;
    if type_ids_buffer.len() < total {
        return Err("Arrow IPC: union type id buffer is truncated".to_string());
    }
    let offsets_buffer = if dense {
        let offsets = column_buffer(body, buffers, 1)?;
        let required = total
            .checked_mul(4)
            .ok_or_else(|| "Arrow IPC: union offsets buffer size overflow".to_string())?;
        if offsets.len() < required {
            return Err("Arrow IPC: union offsets buffer is truncated".to_string());
        }
        Some(offsets)
    } else {
        None
    };
    let child_max_rows = if dense { usize::MAX } else { limit };
    let (child_columns, child_value_lists) = decode_child_columns(
        field,
        layout,
        nodes,
        buffers,
        body,
        big_endian,
        child_max_rows,
        budget,
        dictionaries,
        depth,
    )?;
    let mut child_totals = Vec::with_capacity(child_columns.len());
    for (index, child_column) in child_columns.iter().enumerate() {
        let child_total = column_total_length(child_column)?;
        if !dense && child_total != total {
            return Err(format!(
                "Arrow IPC: sparse union child {index} length {child_total} does not match union length {total}"
            ));
        }
        child_totals.push(child_total);
    }
    let mut values = Vec::with_capacity(limit);
    let mut value_truncated = false;
    for row in 0..limit {
        let type_byte = *type_ids_buffer
            .get(row)
            .ok_or_else(|| "Arrow IPC: union type id buffer is truncated".to_string())?;
        let type_id = i32::from(type_byte as i8);
        let child_index = type_id_map
            .iter()
            .position(|id| *id == type_id)
            .ok_or_else(|| format!("Arrow IPC: unknown union type id {type_id} at row {row}"))?;
        let child_values = child_value_lists
            .get(child_index)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let value_index = if dense {
            let offsets = offsets_buffer
                .ok_or_else(|| "Arrow IPC: dense union offsets are missing".to_string())?;
            let offset_pos = row
                .checked_mul(4)
                .ok_or_else(|| "Arrow IPC: union offset position overflow".to_string())?;
            let raw = read_column_signed(offsets, offset_pos, 4, big_endian)?;
            if raw < 0 {
                return Err(format!(
                    "Arrow IPC: negative dense union offset at row {row}"
                ));
            }
            let offset = usize::try_from(raw)
                .map_err(|_| "Arrow IPC: union offset exceeds address space".to_string())?;
            if offset >= child_totals[child_index] {
                return Err(format!(
                    "Arrow IPC: dense union offset {offset} out of bounds for child {child_index}"
                ));
            }
            offset
        } else {
            if row >= child_totals[child_index] {
                return Err(format!(
                    "Arrow IPC: sparse union row {row} exceeds child {child_index} length {}",
                    child_totals[child_index]
                ));
            }
            row
        };
        if let Some(value) = child_values.get(value_index) {
            values.push(value.clone());
        } else {
            value_truncated = true;
            values.push(omitted_value_marker(
                "union child value beyond decode limit",
            ));
        }
    }
    let truncated =
        limit < total || value_truncated || child_columns.iter().any(column_is_truncated);
    Ok(build_column_object(
        field,
        14,
        "union".to_string(),
        total,
        null_count,
        values,
        0,
        false,
        truncated,
        limit < total,
        child_columns,
        None,
    ))
}

#[allow(clippy::too_many_arguments)]
fn decode_list_view_column(
    field: &Value,
    layout: &FieldLayout,
    nodes: &[Value],
    buffers: &[Value],
    body: &[u8],
    big_endian: bool,
    total: usize,
    null_count: i64,
    type_id: u8,
    type_name: String,
    max_rows: usize,
    budget: &mut usize,
    dictionaries: &BTreeMap<i64, DictionaryEntry>,
    depth: usize,
) -> Result<Value, String> {
    if layout.self_buffers < 3 {
        return Err("Arrow IPC: list view layout is invalid".to_string());
    }
    let limit = total.min(max_rows).min(*budget);
    *budget = budget.saturating_sub(limit);
    let validity = column_buffer(body, buffers, 0)?;
    let offsets = column_buffer(body, buffers, 1)?;
    let sizes = column_buffer(body, buffers, 2)?;
    validate_validity_length(validity, total)?;
    let width = if type_id == 26 { 8usize } else { 4usize };
    let needed = total
        .checked_mul(width)
        .ok_or_else(|| "Arrow IPC: list view buffer size overflow".to_string())?;
    if offsets.len() < needed || sizes.len() < needed {
        return Err("Arrow IPC: list view offsets or sizes buffer is truncated".to_string());
    }
    let (child_columns, child_value_lists) = decode_child_columns(
        field,
        layout,
        nodes,
        buffers,
        body,
        big_endian,
        usize::MAX,
        budget,
        dictionaries,
        depth,
    )?;
    let child_total = column_total_length(
        child_columns
            .first()
            .ok_or_else(|| "Arrow IPC: list view is missing its child".to_string())?,
    )?;
    let child_values = child_value_lists.first().map(Vec::as_slice).unwrap_or(&[]);
    let mut values = Vec::with_capacity(limit);
    let mut nulls_decoded = 0usize;
    let mut value_truncated = false;
    let mut emitted_budget = MAX_DECODED_VALUES_PER_BATCH;
    for row in 0..limit {
        if !validity_bit(validity, row, null_count)? {
            nulls_decoded += 1;
            values.push(Value::Null);
            continue;
        }
        let position = row
            .checked_mul(width)
            .ok_or_else(|| "Arrow IPC: list view position overflow".to_string())?;
        let start = read_offset_value(offsets, position, width, big_endian)?;
        let size_raw = read_column_signed(sizes, position, width, big_endian)?;
        if size_raw < 0 {
            return Err(format!("Arrow IPC: negative list view size at row {row}"));
        }
        let size = usize::try_from(size_raw)
            .map_err(|_| "Arrow IPC: list view size exceeds address space".to_string())?;
        let end = start
            .checked_add(size)
            .ok_or_else(|| "Arrow IPC: list view range overflow".to_string())?;
        if end > child_total {
            return Err(format!(
                "Arrow IPC: list view range [{start}, {end}) exceeds child length {child_total}"
            ));
        }
        let mut elements = Vec::new();
        if append_child_slice(&mut elements, child_values, start, end, &mut emitted_budget) {
            value_truncated = true;
        }
        values.push(Value::Array(elements));
    }
    let truncated =
        limit < total || value_truncated || child_columns.iter().any(column_is_truncated);
    Ok(build_column_object(
        field,
        type_id,
        type_name,
        total,
        null_count,
        values,
        nulls_decoded,
        true,
        truncated,
        limit < total,
        child_columns,
        None,
    ))
}

fn json_run_end(value: &Value) -> Result<usize, String> {
    if let Some(value) = value.as_i64() {
        if value < 0 {
            return Err("Arrow IPC: negative run end".to_string());
        }
        return usize::try_from(value)
            .map_err(|_| "Arrow IPC: run end exceeds address space".to_string());
    }
    if let Some(value) = value.as_u64() {
        return usize::try_from(value)
            .map_err(|_| "Arrow IPC: run end exceeds address space".to_string());
    }
    Err("Arrow IPC: invalid run end value".to_string())
}

#[allow(clippy::too_many_arguments)]
fn decode_run_end_encoded_column(
    field: &Value,
    layout: &FieldLayout,
    nodes: &[Value],
    buffers: &[Value],
    body: &[u8],
    big_endian: bool,
    total: usize,
    null_count: i64,
    max_rows: usize,
    budget: &mut usize,
    dictionaries: &BTreeMap<i64, DictionaryEntry>,
    depth: usize,
) -> Result<Value, String> {
    if layout.children.len() != 2 {
        return Err("Arrow IPC: run-end encoded column requires two children".to_string());
    }
    let empty = Vec::new();
    let child_fields = field
        .get("children")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    let run_ends_field = child_fields
        .first()
        .ok_or_else(|| "Arrow IPC: run-end encoded column is missing run ends".to_string())?;
    let (run_type_id, _) = column_type_parts(run_ends_field);
    let run_bit_width = run_ends_field
        .get("type")
        .and_then(|value| value.get("bit_width"))
        .and_then(Value::as_i64)
        .unwrap_or(0);
    if run_type_id != 2 || !matches!(run_bit_width, 16 | 32 | 64) {
        return Err("Arrow IPC: run ends child must be a 16/32/64-bit integer".to_string());
    }
    let limit = total.min(max_rows).min(*budget);
    *budget = budget.saturating_sub(limit);
    let (child_columns, child_value_lists) = decode_child_columns(
        field,
        layout,
        nodes,
        buffers,
        body,
        big_endian,
        limit,
        budget,
        dictionaries,
        depth,
    )?;
    let run_ends_column = child_columns
        .first()
        .ok_or_else(|| "Arrow IPC: run-end encoded column is missing run ends".to_string())?;
    let values_column = child_columns
        .get(1)
        .ok_or_else(|| "Arrow IPC: run-end encoded column is missing values".to_string())?;
    let run_total = column_total_length(run_ends_column)?;
    let values_total = column_total_length(values_column)?;
    if run_total != values_total {
        return Err(format!(
            "Arrow IPC: run ends length {run_total} does not match values length {values_total}"
        ));
    }
    if total > 0 && run_total == 0 {
        return Err("Arrow IPC: run-end encoded column has no runs".to_string());
    }
    let run_ends_values = child_value_lists.first().map(Vec::as_slice).unwrap_or(&[]);
    let child_values = child_value_lists.get(1).map(Vec::as_slice).unwrap_or(&[]);
    let mut previous_end = 0usize;
    for value in run_ends_values {
        let end = json_run_end(value)?;
        if end <= previous_end {
            return Err("Arrow IPC: run ends must be strictly increasing".to_string());
        }
        if end > total {
            return Err(format!(
                "Arrow IPC: run end {end} exceeds run-end encoded length {total}"
            ));
        }
        previous_end = end;
    }
    if run_ends_values.len() == run_total && run_total > 0 && previous_end != total {
        return Err(format!(
            "Arrow IPC: last run end {previous_end} does not match length {total}"
        ));
    }
    let mut values = Vec::with_capacity(limit);
    let mut value_truncated = false;
    let mut run_index = 0usize;
    for row in 0..limit {
        while run_index < run_ends_values.len() {
            let run_end = json_run_end(&run_ends_values[run_index])?;
            if run_end > row {
                break;
            }
            run_index = run_index
                .checked_add(1)
                .ok_or_else(|| "Arrow IPC: run index overflow".to_string())?;
        }
        if run_index >= run_ends_values.len() || run_index >= child_values.len() {
            value_truncated = true;
            values.push(omitted_value_marker(
                "run-end encoded value beyond decode limit",
            ));
        } else {
            values.push(child_values[run_index].clone());
        }
    }
    let truncated =
        limit < total || value_truncated || child_columns.iter().any(column_is_truncated);
    Ok(build_column_object(
        field,
        22,
        "run_end_encoded".to_string(),
        total,
        null_count,
        values,
        0,
        false,
        truncated,
        limit < total,
        child_columns,
        None,
    ))
}

#[allow(clippy::too_many_arguments)]
fn decode_view_column(
    field: &Value,
    layout: &FieldLayout,
    buffers: &[Value],
    body: &[u8],
    big_endian: bool,
    total: usize,
    null_count: i64,
    type_id: u8,
    type_name: String,
    max_rows: usize,
    budget: &mut usize,
) -> Result<Value, String> {
    if layout.self_buffers < 2 {
        return Err("Arrow IPC: view column layout is invalid".to_string());
    }
    let limit = total.min(max_rows).min(*budget);
    let validity = column_buffer(body, buffers, 0)?;
    let views = column_buffer(body, buffers, 1)?;
    validate_validity_length(validity, total)?;
    let needed = total
        .checked_mul(16)
        .ok_or_else(|| "Arrow IPC: view buffer size overflow".to_string())?;
    if views.len() < needed {
        return Err("Arrow IPC: view buffer is truncated".to_string());
    }
    let variadic_count = layout.self_buffers.saturating_sub(2);
    let mut variadic_data = Vec::with_capacity(variadic_count);
    for index in 0..variadic_count {
        variadic_data.push(column_buffer(body, buffers, 2 + index)?);
    }
    let is_utf8 = type_id == 24;
    let mut values = Vec::with_capacity(limit);
    let mut nulls_decoded = 0usize;
    let mut value_truncated = false;
    for row in 0..limit {
        if !validity_bit(validity, row, null_count)? {
            nulls_decoded += 1;
            values.push(Value::Null);
            continue;
        }
        let base = row
            .checked_mul(16)
            .ok_or_else(|| "Arrow IPC: view offset overflow".to_string())?;
        let end = base
            .checked_add(16)
            .ok_or_else(|| "Arrow IPC: view offset overflow".to_string())?;
        let view = views
            .get(base..end)
            .ok_or_else(|| "Arrow IPC: view entry is truncated".to_string())?;
        let length_raw = read_column_signed(view, 0, 4, big_endian)?;
        if length_raw < 0 {
            return Err(format!("Arrow IPC: negative view length at row {row}"));
        }
        let length = usize::try_from(length_raw)
            .map_err(|_| "Arrow IPC: view length exceeds address space".to_string())?;
        let data: &[u8] = if length <= 12 {
            let end = 4usize
                .checked_add(length)
                .ok_or_else(|| "Arrow IPC: view inline length overflow".to_string())?;
            view.get(4..end)
                .ok_or_else(|| "Arrow IPC: view inline data is truncated".to_string())?
        } else {
            let buffer_index_raw = read_column_signed(view, 8, 4, big_endian)?;
            if buffer_index_raw < 0 {
                return Err(format!(
                    "Arrow IPC: negative view buffer index at row {row}"
                ));
            }
            let buffer_index = usize::try_from(buffer_index_raw)
                .map_err(|_| "Arrow IPC: view buffer index exceeds address space".to_string())?;
            let buffer = *variadic_data.get(buffer_index).ok_or_else(|| {
                format!("Arrow IPC: view buffer index {buffer_index} out of bounds")
            })?;
            let offset_raw = read_column_signed(view, 12, 4, big_endian)?;
            if offset_raw < 0 {
                return Err(format!("Arrow IPC: negative view offset at row {row}"));
            }
            let offset = usize::try_from(offset_raw)
                .map_err(|_| "Arrow IPC: view offset exceeds address space".to_string())?;
            let end = offset
                .checked_add(length)
                .ok_or_else(|| "Arrow IPC: view data range overflow".to_string())?;
            buffer
                .get(offset..end)
                .ok_or_else(|| "Arrow IPC: view data range extends past buffer".to_string())?
        };
        let (limited, cut) = truncate_bytes_for_json(data);
        if cut {
            value_truncated = true;
        }
        if is_utf8 {
            values.push(Value::String(String::from_utf8_lossy(limited).into_owned()));
        } else {
            values.push(Value::String(hex_lower(limited)));
        }
    }
    *budget = budget.saturating_sub(values.len());
    let truncated = limit < total || value_truncated;
    let encoding = if is_utf8 { None } else { Some("hex") };
    let mut column = build_column_object(
        field,
        type_id,
        type_name,
        total,
        null_count,
        values,
        nulls_decoded,
        true,
        truncated,
        limit < total,
        Vec::new(),
        encoding,
    );
    if let Some(object) = column.as_object_mut() {
        object.insert(
            "variadic_buffer_count".to_string(),
            Value::from(variadic_count as u64),
        );
    }
    Ok(column)
}

#[allow(clippy::too_many_arguments)]
fn decode_column_node(
    field: &Value,
    layout: &FieldLayout,
    nodes: &[Value],
    buffers: &[Value],
    body: &[u8],
    big_endian: bool,
    max_rows: usize,
    budget: &mut usize,
    dictionaries: &BTreeMap<i64, DictionaryEntry>,
    depth: usize,
) -> Result<Value, String> {
    if depth > MAX_NESTING {
        return Err(format!(
            "Arrow IPC: column nesting exceeds limit {MAX_NESTING}"
        ));
    }
    if nodes.len() < layout.nodes || buffers.len() < layout.buffers {
        return Err("Arrow IPC: nested column metadata is truncated".to_string());
    }
    let node = nodes
        .first()
        .ok_or_else(|| "Arrow IPC: field node is missing".to_string())?;
    let (total, null_count) = node_meta(node)?;
    if field.get("dictionary").is_some() {
        return decode_dictionary_column(
            field,
            layout,
            total,
            null_count,
            buffers,
            body,
            big_endian,
            max_rows,
            budget,
            dictionaries,
            depth,
        );
    }
    let (type_id, type_name) = column_type_parts(field);
    match type_id {
        1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 | 9 | 10 | 11 | 15 | 18 | 19 | 20 => {
            let own_buffers = buffers
                .get(..layout.self_buffers)
                .ok_or_else(|| "Arrow IPC: column buffer metadata is truncated".to_string())?;
            let effective_max = max_rows.min(*budget);
            let column =
                decode_flat_column(field, node, own_buffers, body, big_endian, effective_max)?;
            let decoded = column
                .get("decoded_count")
                .and_then(Value::as_u64)
                .and_then(|value| usize::try_from(value).ok())
                .unwrap_or(0);
            *budget = budget.saturating_sub(decoded);
            Ok(column)
        }
        12 | 17 | 21 => decode_list_column(
            field,
            layout,
            nodes,
            buffers,
            body,
            big_endian,
            total,
            null_count,
            type_id,
            type_name,
            max_rows,
            budget,
            dictionaries,
            depth,
        ),
        13 => decode_struct_column(
            field,
            layout,
            nodes,
            buffers,
            body,
            big_endian,
            total,
            null_count,
            max_rows,
            budget,
            dictionaries,
            depth,
        ),
        14 => decode_union_column(
            field,
            layout,
            nodes,
            buffers,
            body,
            big_endian,
            total,
            null_count,
            max_rows,
            budget,
            dictionaries,
            depth,
        ),
        16 => decode_fixed_size_list_column(
            field,
            layout,
            nodes,
            buffers,
            body,
            big_endian,
            total,
            null_count,
            max_rows,
            budget,
            dictionaries,
            depth,
        ),
        22 => decode_run_end_encoded_column(
            field,
            layout,
            nodes,
            buffers,
            body,
            big_endian,
            total,
            null_count,
            max_rows,
            budget,
            dictionaries,
            depth,
        ),
        23 | 24 => decode_view_column(
            field, layout, buffers, body, big_endian, total, null_count, type_id, type_name,
            max_rows, budget,
        ),
        25 | 26 => decode_list_view_column(
            field,
            layout,
            nodes,
            buffers,
            body,
            big_endian,
            total,
            null_count,
            type_id,
            type_name,
            max_rows,
            budget,
            dictionaries,
            depth,
        ),
        other => Err(format!(
            "Arrow IPC: unsupported type id {other} for value decoding"
        )),
    }
}

fn value_type_supported(type_id: u8) -> bool {
    flat_type_supported(type_id)
        || matches!(
            type_id,
            12 | 13 | 14 | 16 | 17 | 21 | 22 | 23 | 24 | 25 | 26
        )
}

fn find_dictionary_field_by_id(field: &Value, id: i64) -> Option<&Value> {
    if field
        .get("dictionary")
        .and_then(|dictionary| dictionary.get("id"))
        .and_then(Value::as_i64)
        == Some(id)
    {
        return Some(field);
    }
    if let Some(children) = field.get("children").and_then(Value::as_array) {
        for child in children {
            if let Some(found) = find_dictionary_field_by_id(child, id) {
                return Some(found);
            }
        }
    }
    None
}

fn find_dictionary_field(schema: &Value, id: i64) -> Option<&Value> {
    let fields = schema.get("fields").and_then(Value::as_array)?;
    for field in fields {
        if let Some(found) = find_dictionary_field_by_id(field, id) {
            return Some(found);
        }
    }
    None
}

fn field_without_dictionary(field: &Value) -> Value {
    let mut copy = field.clone();
    if let Some(object) = copy.as_object_mut() {
        object.remove("dictionary");
    }
    copy
}

fn dictionary_column_available(
    field: &Value,
    dictionaries: &BTreeMap<i64, DictionaryEntry>,
) -> bool {
    field
        .get("dictionary")
        .and_then(|dictionary| dictionary.get("id"))
        .and_then(Value::as_i64)
        .and_then(|id| dictionaries.get(&id))
        .is_some_and(|entry| entry.decoded)
}

fn update_dictionary_batch(
    schema: Option<&Value>,
    dictionary_batch: &Value,
    body: &[u8],
    dictionaries: &mut BTreeMap<i64, DictionaryEntry>,
) -> Map<String, Value> {
    let mut info = Map::new();
    let id = dictionary_batch
        .get("id")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let is_delta = dictionary_batch
        .get("is_delta")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    info.insert("dictionary_decoded".to_string(), Value::Bool(false));
    info.insert("dictionary_id".to_string(), Value::from(id));
    info.insert("dictionary_is_delta".to_string(), Value::Bool(is_delta));
    info.insert(
        "dictionary_action".to_string(),
        Value::String(if is_delta { "delta" } else { "replace" }.to_string()),
    );
    let Some(schema) = schema else {
        info.insert(
            "dictionary_reason".to_string(),
            Value::String("schema is not available to decode dictionary batch".to_string()),
        );
        return info;
    };
    let Some(field) = find_dictionary_field(schema, id) else {
        info.insert(
            "dictionary_reason".to_string(),
            Value::String(format!("no schema field uses dictionary id {id}")),
        );
        return info;
    };
    let Some(data) = dictionary_batch.get("data") else {
        info.insert(
            "dictionary_reason".to_string(),
            Value::String("dictionary batch is missing its data record batch".to_string()),
        );
        return info;
    };
    if data
        .get("nodes_truncated")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || data
            .get("buffers_truncated")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    {
        info.insert(
            "dictionary_reason".to_string(),
            Value::String(
                "dictionary batch field node or buffer metadata was truncated".to_string(),
            ),
        );
        return info;
    }
    let big_endian = schema.get("endianness").and_then(Value::as_str) == Some("big");
    let variadic_counts: Vec<i64> = data
        .get("variadic_buffer_counts")
        .and_then(Value::as_array)
        .map(|values| values.iter().filter_map(Value::as_i64).collect())
        .unwrap_or_default();
    let mut variadic_cursor = 0usize;
    let Some(layout) = build_field_layout(field, &variadic_counts, &mut variadic_cursor, true)
    else {
        info.insert(
            "dictionary_reason".to_string(),
            Value::String("unsupported dictionary value layout".to_string()),
        );
        return info;
    };
    let empty = Vec::new();
    let nodes = data
        .get("nodes")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    let buffers = data
        .get("buffers")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    if nodes.len() < layout.nodes || buffers.len() < layout.buffers {
        info.insert(
            "dictionary_reason".to_string(),
            Value::String(
                "dictionary batch metadata is missing field nodes or buffers".to_string(),
            ),
        );
        return info;
    }
    let node_slice = &nodes[..layout.nodes];
    let prepared = prepare_batch_body(data, &buffers[..layout.buffers], body);
    let buffer_slice: &[Value] = &prepared.buffers;
    let body: &[u8] = &prepared.body;
    let value_field = field_without_dictionary(field);
    let mut budget = MAX_DECODED_DICTIONARY_VALUES;
    let decoded_column = match decode_column_node(
        &value_field,
        &layout,
        node_slice,
        buffer_slice,
        body,
        big_endian,
        MAX_DECODED_DICTIONARY_VALUES,
        &mut budget,
        &*dictionaries,
        0,
    ) {
        Ok(column) => column,
        Err(error) => {
            info.insert("dictionary_reason".to_string(), Value::String(error));
            return info;
        }
    };
    let batch_total = match column_total_length(&decoded_column) {
        Ok(length) => length,
        Err(error) => {
            info.insert("dictionary_reason".to_string(), Value::String(error));
            return info;
        }
    };
    let batch_values = column_values_array(&decoded_column);
    let batch_truncated = column_is_truncated(&decoded_column) || batch_values.len() < batch_total;
    let merged = if is_delta {
        let Some(existing) = dictionaries.get(&id) else {
            info.insert(
                "dictionary_reason".to_string(),
                Value::String("delta dictionary has no base dictionary".to_string()),
            );
            return info;
        };
        if !existing.decoded {
            info.insert(
                "dictionary_reason".to_string(),
                Value::String("delta dictionary base was not decoded".to_string()),
            );
            return info;
        }
        let total_length = match existing.total_length.checked_add(batch_total) {
            Some(total) => total,
            None => {
                info.insert(
                    "dictionary_reason".to_string(),
                    Value::String("dictionary length overflow".to_string()),
                );
                return info;
            }
        };
        let mut values = existing.values.clone();
        let mut truncated = existing.truncated || batch_truncated;
        if existing.values.len() == existing.total_length
            && values.len() < MAX_DECODED_DICTIONARY_VALUES
        {
            let room = MAX_DECODED_DICTIONARY_VALUES - values.len();
            let take = room.min(batch_values.len());
            values.extend(batch_values.iter().take(take).cloned());
        }
        if values.len() < total_length {
            truncated = true;
        }
        DictionaryEntry {
            decoded: true,
            values,
            total_length,
            truncated,
        }
    } else {
        DictionaryEntry {
            decoded: true,
            values: batch_values,
            total_length: batch_total,
            truncated: batch_truncated || batch_total > MAX_DECODED_DICTIONARY_VALUES,
        }
    };
    let truncated = merged.truncated || merged.values.len() < merged.total_length;
    let total_length = merged.total_length;
    let decoded_count = merged.values.len();
    let values = merged.values.clone();
    dictionaries.insert(
        id,
        DictionaryEntry {
            decoded: true,
            values: merged.values,
            total_length,
            truncated,
        },
    );
    info.insert("dictionary_decoded".to_string(), Value::Bool(true));
    info.insert(
        "dictionary_length".to_string(),
        Value::from(total_length as u64),
    );
    info.insert(
        "dictionary_decoded_count".to_string(),
        Value::from(decoded_count as u64),
    );
    info.insert("dictionary_truncated".to_string(), Value::Bool(truncated));
    info.insert("dictionary_values".to_string(), Value::Array(values));
    info
}

fn decode_record_batch_columns(
    schema: Option<&Value>,
    record_batch: &Value,
    body: &[u8],
    dictionaries: &BTreeMap<i64, DictionaryEntry>,
) -> Value {
    let Some(schema) = schema else {
        return Value::Array(Vec::new());
    };
    let Some(fields) = schema.get("fields").and_then(Value::as_array) else {
        return Value::Array(Vec::new());
    };
    let big_endian = schema.get("endianness").and_then(Value::as_str) == Some("big");
    let empty = Vec::new();
    let nodes = record_batch
        .get("nodes")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    let buffers = record_batch
        .get("buffers")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    let metadata_truncated = record_batch
        .get("nodes_truncated")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || record_batch
            .get("buffers_truncated")
            .and_then(Value::as_bool)
            .unwrap_or(false);
    if metadata_truncated {
        return Value::Array(
            fields
                .iter()
                .map(|field| {
                    column_summary(field, None, "field node or buffer metadata was truncated")
                })
                .collect(),
        );
    }
    let prepared = prepare_batch_body(record_batch, buffers, body);
    let buffers: &[Value] = &prepared.buffers;
    let body: &[u8] = &prepared.body;
    let variadic_counts: Vec<i64> = record_batch
        .get("variadic_buffer_counts")
        .and_then(Value::as_array)
        .map(|values| values.iter().filter_map(Value::as_i64).collect())
        .unwrap_or_default();
    let mut variadic_cursor = 0usize;
    let layouts: Vec<Option<FieldLayout>> = fields
        .iter()
        .map(|field| build_field_layout(field, &variadic_counts, &mut variadic_cursor, false))
        .collect();
    let mut columns = Vec::with_capacity(fields.len());
    let mut node_cursor = 0usize;
    let mut buffer_cursor = 0usize;
    let mut value_budget = MAX_DECODED_VALUES_PER_BATCH;
    let mut layout_blocked = false;
    for (index, field) in fields.iter().enumerate() {
        if layout_blocked {
            columns.push(column_summary(
                field,
                None,
                "column layout could not be aligned after an unsupported type",
            ));
            continue;
        }
        let Some(layout) = layouts.get(index).and_then(|layout| layout.as_ref()) else {
            columns.push(column_summary(field, None, "unsupported type layout"));
            layout_blocked = true;
            continue;
        };
        let node_count = layout.nodes;
        let buffer_count = layout.buffers;
        let node = nodes.get(node_cursor);
        let node_end = node_cursor.checked_add(node_count);
        let buffer_end = buffer_cursor.checked_add(buffer_count);
        let nodes_ok = node_end.is_some_and(|end| end <= nodes.len());
        let buffers_ok = buffer_end.is_some_and(|end| end <= buffers.len());
        let column = if !nodes_ok || !buffers_ok {
            column_summary(field, node, "missing field node or buffer metadata")
        } else if field.get("dictionary").is_some()
            && !dictionary_column_available(field, dictionaries)
        {
            column_summary(field, node, "dictionary-encoded column (digest retained)")
        } else if index >= MAX_DECODED_COLUMNS {
            column_summary(field, node, "column decode limit reached")
        } else if value_budget == 0 {
            column_summary(field, node, "value budget exhausted")
        } else {
            let (type_id, _) = column_type_parts(field);
            if !value_type_supported(type_id) {
                column_summary(field, node, "nested or unsupported type not decoded")
            } else {
                let max_rows = value_budget.min(MAX_DECODED_ROWS_PER_BATCH);
                let node_slice = match node_end.and_then(|end| nodes.get(node_cursor..end)) {
                    Some(slice) => slice,
                    None => &[],
                };
                let column_buffers =
                    match buffer_end.and_then(|end| buffers.get(buffer_cursor..end)) {
                        Some(slice) => slice,
                        None => &[],
                    };
                let budget_before = value_budget;
                match decode_column_node(
                    field,
                    layout,
                    node_slice,
                    column_buffers,
                    body,
                    big_endian,
                    max_rows,
                    &mut value_budget,
                    dictionaries,
                    0,
                ) {
                    Ok(column) => column,
                    Err(error) => {
                        value_budget = budget_before;
                        let mut summary =
                            column_summary(field, node, "column value decoding failed");
                        if let Value::Object(object) = &mut summary {
                            object.insert("error".to_string(), Value::String(error));
                        }
                        summary
                    }
                }
            }
        };
        columns.push(column);
        node_cursor = node_end.unwrap_or(node_cursor);
        buffer_cursor = buffer_end.unwrap_or(buffer_cursor);
    }
    Value::Array(columns)
}

fn parse_record_batch(fb: &Fb<'_>, pos: usize) -> Result<Value, String> {
    let length = fb.scalar_i64(pos, 0, 0)?;
    if length < 0 {
        return Err("Arrow IPC: negative record batch length".to_string());
    }
    let mut nodes = Vec::new();
    let mut nodes_truncated = false;
    if let Some((start, len)) = fb.vector_field(pos, 1, 16)? {
        for index in 0..len {
            if nodes.len() >= MAX_NODES_PER_BATCH {
                nodes_truncated = true;
                break;
            }
            let elem = start
                .checked_add(
                    index
                        .checked_mul(16)
                        .ok_or_else(|| "Arrow IPC: field node overflow".to_string())?,
                )
                .ok_or_else(|| "Arrow IPC: field node overflow".to_string())?;
            let node_length = fb.i64(elem)?;
            let null_count = fb.i64(elem + 8)?;
            nodes.push(json!({
                "length": node_length,
                "null_count": null_count,
            }));
        }
    }
    let mut buffers = Vec::new();
    let mut buffers_truncated = false;
    if let Some((start, len)) = fb.vector_field(pos, 2, 16)? {
        for index in 0..len {
            if buffers.len() >= MAX_BUFFERS_PER_BATCH {
                buffers_truncated = true;
                break;
            }
            let elem = start
                .checked_add(
                    index
                        .checked_mul(16)
                        .ok_or_else(|| "Arrow IPC: buffer struct overflow".to_string())?,
                )
                .ok_or_else(|| "Arrow IPC: buffer struct overflow".to_string())?;
            let offset = fb.i64(elem)?;
            let buffer_length = fb.i64(elem + 8)?;
            buffers.push(json!({
                "offset": offset,
                "length": buffer_length,
            }));
        }
    }
    let compression = fb
        .table_field(pos, 3)?
        .map(|target| -> Result<Value, String> {
            let codec = fb.scalar_u8(target, 0, 0)?;
            let method = fb.scalar_u8(target, 1, 0)?;
            Ok(json!({
                "codec": match codec { 0 => "lz4_frame", 1 => "zstd", _ => "unknown" },
                "method": if method == 0 { "buffer" } else { "unknown" },
            }))
        })
        .transpose()?;
    let variadic = match fb.vector_field(pos, 4, 8)? {
        Some((start, len)) => {
            let mut values = Vec::new();
            for index in 0..len.min(MAX_FIELDS) {
                values.push(Value::from(fb.i64(start + index * 8)?));
            }
            Some(Value::Array(values))
        }
        None => None,
    };
    let mut object = Map::new();
    object.insert("length".to_string(), Value::from(length));
    object.insert("nodes".to_string(), Value::Array(nodes));
    if nodes_truncated {
        object.insert("nodes_truncated".to_string(), Value::Bool(true));
    }
    object.insert("buffers".to_string(), Value::Array(buffers));
    if buffers_truncated {
        object.insert("buffers_truncated".to_string(), Value::Bool(true));
    }
    if let Some(compression) = compression {
        object.insert("compression".to_string(), compression);
    }
    if let Some(variadic) = variadic {
        object.insert("variadic_buffer_counts".to_string(), variadic);
    }
    Ok(Value::Object(object))
}

fn parse_dictionary_batch(fb: &Fb<'_>, pos: usize) -> Result<Value, String> {
    let id = fb.scalar_i64(pos, 0, 0)?;
    let is_delta = fb.scalar_bool(pos, 2, false)?;
    let data = match fb.table_field(pos, 1)? {
        Some(target) => parse_record_batch(fb, target)?,
        None => json!({"length": 0, "nodes": [], "buffers": []}),
    };
    Ok(json!({
        "id": id,
        "is_delta": is_delta,
        "data": data,
    }))
}

struct MessageInfo {
    kind: String,
    header_type: u8,
    version: i16,
    body_length: u64,
    header: Value,
    record_batch: Option<Value>,
    dictionary_batch: Option<Value>,
}

fn parse_message(fb: &Fb<'_>, state: &mut ParseState) -> Result<MessageInfo, String> {
    let root = fb.root()?;
    let version = fb.scalar_i16(root, 0, 0)?;
    let header_type = fb.scalar_u8(root, 1, 0)?;
    let body_length = fb.scalar_i64(root, 3, 0)?;
    if body_length < 0 {
        return Err("Arrow IPC: negative message body length".to_string());
    }
    let custom_metadata = parse_key_values(fb, root, 4, state)?;
    let mut record_batch = None;
    let mut dictionary_batch = None;
    let header = match header_type {
        1 => match fb.table_field(root, 2)? {
            Some(target) => parse_schema(fb, target, state)?
                .as_object()
                .map(|object| {
                    let mut map = object.clone();
                    map.insert("kind".to_string(), Value::String("schema".to_string()));
                    Value::Object(map)
                })
                .unwrap_or(Value::Null),
            None => return Err("Arrow IPC: schema message is missing its header".to_string()),
        },
        2 => match fb.table_field(root, 2)? {
            Some(target) => {
                let batch = parse_dictionary_batch(fb, target)?;
                dictionary_batch = Some(batch.clone());
                let mut object = Map::new();
                object.insert(
                    "kind".to_string(),
                    Value::String("dictionary_batch".to_string()),
                );
                if let Value::Object(fields) = batch {
                    for (key, value) in fields {
                        object.insert(key, value);
                    }
                }
                Value::Object(object)
            }
            None => return Err("Arrow IPC: dictionary batch is missing its header".to_string()),
        },
        3 => match fb.table_field(root, 2)? {
            Some(target) => {
                let batch = parse_record_batch(fb, target)?;
                record_batch = Some(batch.clone());
                let mut object = Map::new();
                object.insert(
                    "kind".to_string(),
                    Value::String("record_batch".to_string()),
                );
                if let Value::Object(fields) = batch {
                    for (key, value) in fields {
                        object.insert(key, value);
                    }
                }
                Value::Object(object)
            }
            None => return Err("Arrow IPC: record batch is missing its header".to_string()),
        },
        0 => json!({"kind": "none"}),
        other => json!({"kind": header_kind_name(other)}),
    };
    let mut header = header;
    if let Some(custom_metadata) = custom_metadata
        && let Some(object) = header.as_object_mut()
    {
        object.insert("custom_metadata".to_string(), custom_metadata);
    }
    Ok(MessageInfo {
        kind: header_kind_name(header_type).to_string(),
        header_type,
        version,
        body_length: body_length as u64,
        header,
        record_batch,
        dictionary_batch,
    })
}

fn align8(value: usize) -> Result<usize, String> {
    let remainder = value % 8;
    if remainder == 0 {
        return Ok(value);
    }
    value
        .checked_add(8 - remainder)
        .ok_or_else(|| "Arrow IPC: alignment overflow".to_string())
}

struct Encapsulated<'a> {
    message: MessageInfo,
    body_start: usize,
    body: &'a [u8],
    body_sha256: String,
    consumed: usize,
}

fn read_encapsulated<'a>(
    data: &'a [u8],
    offset: usize,
    expected_metadata_length: Option<usize>,
    state: &mut ParseState,
) -> Result<Option<Encapsulated<'a>>, String> {
    let mut cursor = offset;
    if cursor.checked_add(4).is_none_or(|end| end > data.len()) {
        return Err("Arrow IPC: truncated message prefix".to_string());
    }
    let first = u32::from_le_bytes([
        data[cursor],
        data[cursor + 1],
        data[cursor + 2],
        data[cursor + 3],
    ]);
    let (meta_len, prefix) = if first == 0xFFFF_FFFF {
        let next = cursor + 4;
        if next.checked_add(4).is_none_or(|end| end > data.len()) {
            return Err("Arrow IPC: truncated message metadata length".to_string());
        }
        let len = u32::from_le_bytes([data[next], data[next + 1], data[next + 2], data[next + 3]])
            as usize;
        cursor = next + 4;
        (len, 8usize)
    } else {
        cursor += 4;
        (first as usize, 4usize)
    };
    if meta_len == 0 {
        return Ok(None);
    }
    if expected_metadata_length.is_some_and(|expected| prefix > expected) {
        return Err("Arrow IPC: metadata length exceeds block metadata length".to_string());
    }
    if meta_len > MAX_MESSAGE_METADATA_BYTES {
        return Err(format!(
            "Arrow IPC: message metadata length {meta_len} exceeds limit {MAX_MESSAGE_METADATA_BYTES}"
        ));
    }
    let meta_start = cursor;
    let meta_end = meta_start
        .checked_add(meta_len)
        .ok_or_else(|| "Arrow IPC: message metadata overflow".to_string())?;
    let meta_slice = data
        .get(meta_start..meta_end)
        .ok_or_else(|| "Arrow IPC: truncated message metadata".to_string())?;
    let fb = Fb { data: meta_slice };
    let message = parse_message(&fb, state)?;
    let body_len = usize::try_from(message.body_length)
        .map_err(|_| "Arrow IPC: body length exceeds address space".to_string())?;
    let body_start = if let Some(expected) = expected_metadata_length {
        let prefix_and_meta = prefix
            .checked_add(meta_len)
            .ok_or_else(|| "Arrow IPC: message metadata overflow".to_string())?;
        if expected < prefix_and_meta {
            return Err("Arrow IPC: block metadata length is smaller than its message".to_string());
        }
        offset
            .checked_add(expected)
            .ok_or_else(|| "Arrow IPC: block metadata range overflow".to_string())?
    } else {
        meta_end
    };
    let body_end = body_start
        .checked_add(body_len)
        .ok_or_else(|| "Arrow IPC: message body overflow".to_string())?;
    let body = data
        .get(body_start..body_end)
        .ok_or_else(|| "Arrow IPC: truncated message body".to_string())?;
    let body_sha256 = hex_lower(&Sha256::digest(body));
    let consumed = if let Some(expected) = expected_metadata_length {
        let block_end = offset
            .checked_add(expected)
            .and_then(|end| end.checked_add(body_len))
            .ok_or_else(|| "Arrow IPC: block range overflow".to_string())?;
        if block_end > data.len() {
            return Err("Arrow IPC: record batch block extends past file".to_string());
        }
        expected + body_len
    } else {
        let aligned = align8(body_end)?;
        aligned
            .saturating_sub(offset)
            .min(data.len().saturating_sub(offset))
    };
    Ok(Some(Encapsulated {
        message,
        body_start,
        body,
        body_sha256,
        consumed,
    }))
}

fn blocks(fb: &Fb<'_>, table: usize, index: usize) -> Result<Vec<Value>, String> {
    let Some((start, len)) = fb.vector_field(table, index, 24)? else {
        return Ok(Vec::new());
    };
    if len > MAX_BLOCKS {
        return Err(format!(
            "Arrow IPC: block count {len} exceeds limit {MAX_BLOCKS}"
        ));
    }
    let mut result = Vec::with_capacity(len);
    for block_index in 0..len {
        let elem = start
            .checked_add(
                block_index
                    .checked_mul(24)
                    .ok_or_else(|| "Arrow IPC: block offset overflow".to_string())?,
            )
            .ok_or_else(|| "Arrow IPC: block offset overflow".to_string())?;
        let offset = fb.i64(elem)?;
        let metadata_length = fb.i32(elem + 8)?;
        let body_length = fb.i64(elem + 16)?;
        if offset < 0 || metadata_length < 0 || body_length < 0 {
            return Err("Arrow IPC: negative block field".to_string());
        }
        result.push(json!({
            "offset": offset,
            "metadata_length": metadata_length,
            "body_length": body_length,
        }));
    }
    Ok(result)
}

fn block_field_i64(block: &Value, key: &str) -> Result<i64, String> {
    block
        .get(key)
        .and_then(Value::as_i64)
        .ok_or_else(|| format!("Arrow IPC: missing block {key}"))
}

fn parse_block_message(
    data: &[u8],
    block: &Value,
    expected_kind: u8,
    schema: Option<&Value>,
    dictionaries: &mut BTreeMap<i64, DictionaryEntry>,
    state: &mut ParseState,
) -> Result<Value, String> {
    let offset = block_field_i64(block, "offset")?;
    let metadata_length = block_field_i64(block, "metadata_length")?;
    let body_length = block_field_i64(block, "body_length")?;
    let offset_usize = usize::try_from(offset)
        .map_err(|_| "Arrow IPC: block offset exceeds address space".to_string())?;
    let expected_meta = usize::try_from(metadata_length)
        .map_err(|_| "Arrow IPC: block metadata length exceeds address space".to_string())?;
    if metadata_length > MAX_MESSAGE_METADATA_BYTES as i64 {
        return Err("Arrow IPC: block metadata length exceeds limit".to_string());
    }
    let encapsulated = read_encapsulated(data, offset_usize, Some(expected_meta), state)?
        .ok_or_else(|| "Arrow IPC: block message is empty".to_string())?;
    if encapsulated.message.body_length != body_length as u64 {
        return Err("Arrow IPC: block body length does not match message body length".to_string());
    }
    if encapsulated.message.header_type != expected_kind {
        return Err(format!(
            "Arrow IPC: block message header type {} does not match expected {}",
            encapsulated.message.header_type, expected_kind
        ));
    }
    let mut result = Map::new();
    result.insert("offset".to_string(), Value::from(offset));
    result.insert("metadata_length".to_string(), Value::from(metadata_length));
    result.insert("body_length".to_string(), Value::from(body_length));
    result.insert(
        "message_version".to_string(),
        Value::from(encapsulated.message.version),
    );
    result.insert(
        "message_version_name".to_string(),
        Value::String(metadata_version_name(encapsulated.message.version).to_string()),
    );
    result.insert(
        "body_start".to_string(),
        Value::from(encapsulated.body_start as u64),
    );
    result.insert(
        "body_sha256".to_string(),
        Value::String(encapsulated.body_sha256),
    );
    result.insert("header".to_string(), encapsulated.message.header);
    if let Some(record_batch) = encapsulated.message.record_batch {
        let columns =
            decode_record_batch_columns(schema, &record_batch, encapsulated.body, dictionaries);
        result.insert("columns".to_string(), columns);
        result.insert("record_batch".to_string(), record_batch);
    }
    if let Some(dictionary_batch) = encapsulated.message.dictionary_batch {
        let info =
            update_dictionary_batch(schema, &dictionary_batch, encapsulated.body, dictionaries);
        for (key, value) in info {
            result.insert(key, value);
        }
        result.insert("dictionary_batch".to_string(), dictionary_batch);
    }
    let _ = encapsulated.consumed;
    Ok(Value::Object(result))
}

fn total_record_rows(batches: &[Value]) -> Result<u64, String> {
    let mut total = 0u64;
    for batch in batches {
        let rows = batch
            .get("record_batch")
            .and_then(|value| value.get("length"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        total = total
            .checked_add(rows)
            .ok_or_else(|| "Arrow IPC: total row count overflow".to_string())?;
    }
    Ok(total)
}

/// Parse an Arrow IPC file (`ARROW1` magic at both ends) into deterministic
/// JSON metadata with bounded flat column value samples and body digests.
pub fn parse_arrow_ipc(bytes: &[u8]) -> Result<Value, String> {
    if bytes.len() >= 10 && &bytes[bytes.len() - 6..] == b"ARROW1" {
        parse_arrow_file(bytes)
    } else if is_arrow_stream_header(bytes) || bytes.starts_with(&[0xFF, 0xFF, 0xFF, 0xFF]) {
        parse_arrow_stream(bytes)
    } else if is_arrow_file_header(bytes) {
        Err("Arrow IPC: truncated file footer magic".to_string())
    } else {
        Err("Arrow IPC: missing ARROW1 file magic".to_string())
    }
}

fn parse_arrow_file(bytes: &[u8]) -> Result<Value, String> {
    if bytes.len() < 22 {
        return Err("Arrow IPC: file is too small".to_string());
    }
    if !bytes.starts_with(b"ARROW1") {
        return Err("Arrow IPC: missing ARROW1 header magic".to_string());
    }
    if &bytes[bytes.len() - 6..] != b"ARROW1" {
        return Err("Arrow IPC: missing ARROW1 footer magic".to_string());
    }
    let footer_len_pos = bytes.len() - 10;
    let footer_length = u32::from_le_bytes([
        bytes[footer_len_pos],
        bytes[footer_len_pos + 1],
        bytes[footer_len_pos + 2],
        bytes[footer_len_pos + 3],
    ]) as usize;
    if !(4..=MAX_FOOTER_BYTES).contains(&footer_length) {
        return Err(format!("Arrow IPC: invalid footer length {footer_length}"));
    }
    let footer_start = footer_len_pos
        .checked_sub(footer_length)
        .ok_or_else(|| "Arrow IPC: footer length exceeds file".to_string())?;
    if footer_start < 8 {
        return Err("Arrow IPC: footer overlaps file header".to_string());
    }
    let footer_bytes = &bytes[footer_start..footer_len_pos];
    let fb = Fb { data: footer_bytes };
    let root = fb.root()?;
    let version = fb.scalar_i16(root, 0, 0)?;
    let schema_pos = fb
        .table_field(root, 1)?
        .ok_or_else(|| "Arrow IPC: footer is missing schema".to_string())?;
    let mut state = ParseState::default();
    let schema = parse_schema(&fb, schema_pos, &mut state)?;
    let dictionary_blocks = blocks(&fb, root, 2)?;
    let record_blocks = blocks(&fb, root, 3)?;
    let custom_metadata = parse_key_values(&fb, root, 4, &mut state)?;
    if dictionary_blocks.len() + record_blocks.len() > MAX_BLOCKS {
        return Err(format!(
            "Arrow IPC: total block count exceeds limit {MAX_BLOCKS}"
        ));
    }
    let mut dictionary_state: BTreeMap<i64, DictionaryEntry> = BTreeMap::new();
    let mut dictionaries = Vec::with_capacity(dictionary_blocks.len());
    for block in &dictionary_blocks {
        dictionaries.push(parse_block_message(
            bytes,
            block,
            2,
            Some(&schema),
            &mut dictionary_state,
            &mut state,
        )?);
    }
    let mut record_batches = Vec::with_capacity(record_blocks.len());
    for block in &record_blocks {
        record_batches.push(parse_block_message(
            bytes,
            block,
            3,
            Some(&schema),
            &mut dictionary_state,
            &mut state,
        )?);
    }
    let total_rows = total_record_rows(&record_batches)?;
    let dictionary_ids: Vec<Value> = dictionaries
        .iter()
        .filter_map(|block| {
            block
                .get("dictionary_batch")
                .and_then(|batch| batch.get("id"))
                .cloned()
        })
        .collect();
    let field_count = count_fields(&schema);
    let mut root_object = Map::new();
    root_object.insert("format".to_string(), Value::String("arrow-ipc".to_string()));
    root_object.insert("container".to_string(), Value::String("file".to_string()));
    root_object.insert("magic_valid".to_string(), Value::Bool(true));
    root_object.insert(
        "footer_length".to_string(),
        Value::from(footer_length as u64),
    );
    root_object.insert(
        "footer_sha256".to_string(),
        Value::String(hex_lower(&Sha256::digest(footer_bytes))),
    );
    root_object.insert("version".to_string(), Value::from(version));
    root_object.insert(
        "version_name".to_string(),
        Value::String(metadata_version_name(version).to_string()),
    );
    root_object.insert("schema".to_string(), schema);
    root_object.insert("dictionaries".to_string(), Value::Array(dictionaries));
    root_object.insert("record_batches".to_string(), Value::Array(record_batches));
    if let Some(custom_metadata) = custom_metadata {
        root_object.insert("custom_metadata".to_string(), custom_metadata);
    }
    root_object.insert(
        "summary".to_string(),
        json!({
            "field_count": field_count,
            "dictionary_count": dictionary_ids.len(),
            "dictionary_ids": dictionary_ids,
            "record_batch_count": record_blocks.len(),
            "total_rows": total_rows,
            "metadata_truncated": state.truncated,
        }),
    );
    Ok(Value::Object(root_object))
}

fn count_fields(schema: &Value) -> usize {
    fn visit(field: &Value) -> usize {
        1 + field
            .get("children")
            .and_then(Value::as_array)
            .map(|children| children.iter().map(visit).sum::<usize>())
            .unwrap_or(0)
    }
    schema
        .get("fields")
        .and_then(Value::as_array)
        .map(|fields| fields.iter().map(visit).sum())
        .unwrap_or(0)
}

fn parse_arrow_stream(bytes: &[u8]) -> Result<Value, String> {
    if bytes.len() < 8 || bytes[..4] != [0xFF, 0xFF, 0xFF, 0xFF] {
        return Err("Arrow IPC: missing stream continuation marker".to_string());
    }
    let mut state = ParseState::default();
    let mut messages = Vec::new();
    let mut offset = 0usize;
    let mut total_rows = 0u64;
    let mut schema_messages = 0usize;
    let mut dictionary_count = 0usize;
    let mut record_batch_count = 0usize;
    let mut dictionary_ids = Vec::new();
    let mut saw_eos = false;
    let mut schema_value: Option<Value> = None;
    let mut dictionary_state: BTreeMap<i64, DictionaryEntry> = BTreeMap::new();
    while offset < bytes.len() {
        if messages.len() >= MAX_MESSAGES {
            return Err(format!(
                "Arrow IPC: stream message count exceeds limit {MAX_MESSAGES}"
            ));
        }
        let encapsulated = read_encapsulated(bytes, offset, None, &mut state)?;
        let Some(encapsulated) = encapsulated else {
            saw_eos = true;
            break;
        };
        let message = &encapsulated.message;
        match message.header_type {
            1 => {
                schema_messages += 1;
                schema_value = Some(message.header.clone());
                dictionary_state.clear();
            }
            2 => {
                dictionary_count += 1;
                if let Some(id) = encapsulated
                    .message
                    .dictionary_batch
                    .as_ref()
                    .and_then(|value| value.get("id"))
                    .cloned()
                {
                    dictionary_ids.push(id);
                }
            }
            3 => {
                record_batch_count += 1;
                let rows = encapsulated
                    .message
                    .record_batch
                    .as_ref()
                    .and_then(|value| value.get("length"))
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                total_rows = total_rows
                    .checked_add(rows)
                    .ok_or_else(|| "Arrow IPC: total row count overflow".to_string())?;
            }
            _ => {}
        }
        let mut entry = Map::new();
        entry.insert("offset".to_string(), Value::from(offset as u64));
        entry.insert(
            "message_kind".to_string(),
            Value::String(message.kind.clone()),
        );
        entry.insert("header_type".to_string(), Value::from(message.header_type));
        entry.insert("version".to_string(), Value::from(message.version));
        entry.insert(
            "version_name".to_string(),
            Value::String(metadata_version_name(message.version).to_string()),
        );
        entry.insert("body_length".to_string(), Value::from(message.body_length));
        entry.insert(
            "body_start".to_string(),
            Value::from(encapsulated.body_start as u64),
        );
        entry.insert(
            "body_sha256".to_string(),
            Value::String(encapsulated.body_sha256.clone()),
        );
        entry.insert("header".to_string(), message.header.clone());
        if let Some(record_batch) = &message.record_batch {
            entry.insert(
                "columns".to_string(),
                decode_record_batch_columns(
                    schema_value.as_ref(),
                    record_batch,
                    encapsulated.body,
                    &dictionary_state,
                ),
            );
            entry.insert("record_batch".to_string(), record_batch.clone());
        }
        if let Some(dictionary_batch) = &message.dictionary_batch {
            let info = update_dictionary_batch(
                schema_value.as_ref(),
                dictionary_batch,
                encapsulated.body,
                &mut dictionary_state,
            );
            for (key, value) in info {
                entry.insert(key, value);
            }
            entry.insert("dictionary_batch".to_string(), dictionary_batch.clone());
        }
        messages.push(Value::Object(entry));
        let next = offset
            .checked_add(encapsulated.consumed.max(1))
            .ok_or_else(|| "Arrow IPC: stream offset overflow".to_string())?;
        if next <= offset || next > bytes.len() {
            if next == offset {
                return Err("Arrow IPC: stream parser made no progress".to_string());
            }
            // Trailing padding after the final message is tolerated.
            break;
        }
        offset = next;
    }
    let mut root = Map::new();
    root.insert("format".to_string(), Value::String("arrow-ipc".to_string()));
    root.insert("container".to_string(), Value::String("stream".to_string()));
    root.insert("magic_valid".to_string(), Value::Bool(schema_messages > 0));
    root.insert("messages".to_string(), Value::Array(messages));
    root.insert(
        "summary".to_string(),
        json!({
            "message_count": record_batch_count + dictionary_count + schema_messages,
            "schema_messages": schema_messages,
            "dictionary_count": dictionary_count,
            "dictionary_ids": dictionary_ids,
            "record_batch_count": record_batch_count,
            "total_rows": total_rows,
            "end_of_stream": saw_eos,
            "metadata_truncated": state.truncated,
        }),
    );
    Ok(Value::Object(root))
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len().checked_mul(2).unwrap_or(0));
    for byte in bytes {
        let _ = write!(output, "{byte:02x}");
    }
    output
}

// Keep BTreeMap in scope for deterministic local helper use in future
// extensions without changing JSON key ordering.
#[allow(dead_code)]
type DeterministicMap = BTreeMap<String, String>;

#[cfg(test)]
#[path = "../../tests/unit/diff/arrow_ipc.rs"]
mod tests;
