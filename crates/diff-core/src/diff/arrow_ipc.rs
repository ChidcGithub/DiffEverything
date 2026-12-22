//! Bounded parser for Apache Arrow IPC file and stream metadata and columns.
//!
//! The parser reads the FlatBuffers `Footer`/`Schema`/`RecordBatch`/
//! `DictionaryBatch` metadata and decodes bounded prefix samples of flat
//! record-batch column values (primitive, binary/string, bool, decimal and
//! temporal types). Record batch and dictionary body payloads remain covered
//! by SHA-256 digests, nested/dictionary-encoded columns are summarized
//! without decoding, and all work is bounded and deterministic.

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt::Write as _;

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
        if offset <= 0 {
            return Err("Arrow IPC: invalid FlatBuffers vtable offset".to_string());
        }
        let vtable = table
            .checked_sub(offset as usize)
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

fn column_layout_counts(field: &Value) -> Option<(usize, usize)> {
    if field.get("dictionary").is_some() {
        return Some((1, 2));
    }
    let type_id = column_type_parts(field).0;
    let ty = field.get("type")?;
    match type_id {
        1 => Some((1, 0)),
        2 | 3 | 6 | 7 | 8 | 9 | 10 | 11 | 15 | 18 => Some((1, 2)),
        4 | 5 | 19 | 20 => Some((1, 3)),
        12 | 21 | 17 => {
            let children = field
                .get("children")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            if children.len() != 1 {
                return None;
            }
            let (nodes, buffers) = column_layout_counts(&children[0])?;
            Some((nodes.checked_add(1)?, buffers.checked_add(2)?))
        }
        16 => {
            let children = field
                .get("children")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            if children.len() != 1 {
                return None;
            }
            let (nodes, buffers) = column_layout_counts(&children[0])?;
            Some((nodes.checked_add(1)?, buffers.checked_add(1)?))
        }
        13 => {
            let (nodes, buffers) = column_children_counts(field)?;
            Some((nodes.checked_add(1)?, buffers.checked_add(1)?))
        }
        14 => {
            let dense = ty.get("mode").and_then(Value::as_str) == Some("dense");
            let (nodes, buffers) = column_children_counts(field)?;
            Some((
                nodes.checked_add(1)?,
                buffers.checked_add(if dense { 2 } else { 1 })?,
            ))
        }
        _ => None,
    }
}

fn column_children_counts(field: &Value) -> Option<(usize, usize)> {
    let children = field
        .get("children")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let mut nodes = 0usize;
    let mut buffers = 0usize;
    for child in children {
        let (child_nodes, child_buffers) = column_layout_counts(child)?;
        nodes = nodes.checked_add(child_nodes)?;
        buffers = buffers.checked_add(child_buffers)?;
    }
    Some((nodes, buffers))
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

fn read_column_buffer<'a>(body: &'a [u8], buffer: &Value) -> Result<&'a [u8], String> {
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
        1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 | 9 | 10 | 15 | 18 | 19 | 20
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

fn decode_record_batch_columns(schema: Option<&Value>, record_batch: &Value, body: &[u8]) -> Value {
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
        let Some((node_count, buffer_count)) = column_layout_counts(field) else {
            columns.push(column_summary(field, None, "unsupported type layout"));
            layout_blocked = true;
            continue;
        };
        let node = nodes.get(node_cursor);
        let node_end = node_cursor.checked_add(node_count);
        let buffer_end = buffer_cursor.checked_add(buffer_count);
        let nodes_ok = node_end.is_some_and(|end| end <= nodes.len());
        let buffers_ok = buffer_end.is_some_and(|end| end <= buffers.len());
        let column = if !nodes_ok || !buffers_ok {
            column_summary(field, node, "missing field node or buffer metadata")
        } else if field.get("dictionary").is_some() {
            column_summary(field, node, "dictionary-encoded column (digest retained)")
        } else if index >= MAX_DECODED_COLUMNS {
            column_summary(field, node, "column decode limit reached")
        } else if value_budget == 0 {
            column_summary(field, node, "value budget exhausted")
        } else {
            let (type_id, _) = column_type_parts(field);
            if !flat_type_supported(type_id) {
                column_summary(field, node, "nested or unsupported type not decoded")
            } else {
                let max_rows = value_budget.min(MAX_DECODED_ROWS_PER_BATCH);
                let node_value = &nodes[node_cursor];
                let column_buffers = match buffer_end {
                    Some(end) => buffers.get(buffer_cursor..end).unwrap_or(&[]),
                    None => &[],
                };
                match decode_flat_column(
                    field,
                    node_value,
                    column_buffers,
                    body,
                    big_endian,
                    max_rows,
                ) {
                    Ok(column) => {
                        let decoded = column
                            .get("decoded_count")
                            .and_then(Value::as_u64)
                            .and_then(|value| usize::try_from(value).ok())
                            .unwrap_or(0);
                        value_budget = value_budget.saturating_sub(decoded);
                        column
                    }
                    Err(error) => {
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
        let columns = decode_record_batch_columns(schema, &record_batch, encapsulated.body);
        result.insert("columns".to_string(), columns);
        result.insert("record_batch".to_string(), record_batch);
    }
    if let Some(dictionary_batch) = encapsulated.message.dictionary_batch {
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
    let mut dictionaries = Vec::with_capacity(dictionary_blocks.len());
    for block in &dictionary_blocks {
        dictionaries.push(parse_block_message(bytes, block, 2, None, &mut state)?);
    }
    let mut record_batches = Vec::with_capacity(record_blocks.len());
    for block in &record_blocks {
        record_batches.push(parse_block_message(
            bytes,
            block,
            3,
            Some(&schema),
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
                decode_record_batch_columns(schema_value.as_ref(), record_batch, encapsulated.body),
            );
            entry.insert("record_batch".to_string(), record_batch.clone());
        }
        if let Some(dictionary_batch) = &message.dictionary_batch {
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
