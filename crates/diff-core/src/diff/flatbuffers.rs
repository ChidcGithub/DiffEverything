//! Bounded FlatBuffers schema (`.fbs`) parser and generic binary validator.
//!
//! Binary FlatBuffers has no magic number, so arbitrary `.fb`/`.flatbuffer`
//! files are validated structurally (root offset, vtable/table bounds, a
//! bounded table probe and an optional printable file identifier) without
//! claiming schema-aware field decoding. TensorFlow Lite models use the same
//! bounded reader in `tflite.rs` with the `TFL3` file identifier.

use crate::panic_guard::catch_silent;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::fmt::Write as _;

const MAX_SCHEMA_BYTES: usize = 8 * 1024 * 1024;
const MAX_SCHEMA_TOKENS: usize = 1_000_000;
const MAX_SCHEMA_ITEMS: usize = 250_000;
const MAX_SCHEMA_STRING: usize = 1_048_576;
const MAX_TYPE_DEPTH: usize = 8;

const MAX_VTABLE_BYTES: usize = 8192;
const MAX_TABLE_SIZE: usize = 65_535;
const MAX_STRING_BYTES: usize = 4 * 1024 * 1024;
const MAX_PROBE_DEPTH: usize = 16;
const MAX_PROBE_TABLES: usize = 4096;

/// Parse a FlatBuffers schema text or validate a binary FlatBuffers buffer.
///
/// Text schemas are recognized by their leading declaration keyword (skipping
/// comments); everything else is treated as a binary FlatBuffers buffer.
pub fn parse_flatbuffers(bytes: &[u8]) -> Result<Value, String> {
    match catch_silent(|| parse_flatbuffers_inner(bytes)) {
        Ok(result) => result,
        Err(()) => Err("flatbuffers: parser panicked".to_string()),
    }
}

fn parse_flatbuffers_inner(bytes: &[u8]) -> Result<Value, String> {
    if looks_like_schema_text(bytes) {
        parse_schema(bytes)
    } else {
        validate_binary(bytes)
    }
}

fn looks_like_schema_text(bytes: &[u8]) -> bool {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    if bytes.is_empty() || bytes.len() > MAX_SCHEMA_BYTES || bytes.contains(&0) {
        return false;
    }
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    let raw = text.as_bytes();
    let mut index = 0usize;
    loop {
        while index < raw.len() && raw[index].is_ascii_whitespace() {
            index += 1;
        }
        if index + 1 < raw.len() && raw[index] == b'/' && raw[index + 1] == b'/' {
            index += 2;
            while index < raw.len() && raw[index] != b'\n' && raw[index] != b'\r' {
                index += 1;
            }
            continue;
        }
        if index + 1 < raw.len() && raw[index] == b'/' && raw[index + 1] == b'*' {
            index += 2;
            let mut closed = false;
            while index + 1 < raw.len() {
                if raw[index] == b'*' && raw[index + 1] == b'/' {
                    index += 2;
                    closed = true;
                    break;
                }
                index += 1;
            }
            if !closed {
                return false;
            }
            continue;
        }
        break;
    }
    if index >= raw.len() || !(raw[index].is_ascii_alphabetic() || raw[index] == b'_') {
        return false;
    }
    let start = index;
    while index < raw.len() && (raw[index].is_ascii_alphanumeric() || raw[index] == b'_') {
        index += 1;
    }
    matches!(
        &text[start..index],
        "namespace"
            | "include"
            | "attribute"
            | "root_type"
            | "file_identifier"
            | "file_extension"
            | "table"
            | "struct"
            | "enum"
            | "union"
    )
}

/* ------------------------------------------------------------------------- */
/* Bounded binary reader                                                      */
/* ------------------------------------------------------------------------- */

/// A checked FlatBuffers reader over an immutable byte buffer.
#[derive(Clone, Copy)]
pub(crate) struct Fb<'a> {
    data: &'a [u8],
}

#[derive(Clone, Copy)]
pub(crate) struct FbTable {
    pos: usize,
    vtable: usize,
    vtable_offset: i32,
    vtable_size: usize,
    table_size: usize,
}

impl FbTable {
    pub(crate) fn pos(self) -> usize {
        self.pos
    }

    pub(crate) fn vtable_pos(self) -> usize {
        self.vtable
    }

    pub(crate) fn vtable_offset(self) -> i32 {
        self.vtable_offset
    }

    pub(crate) fn vtable_size(self) -> usize {
        self.vtable_size
    }

    pub(crate) fn table_size(self) -> usize {
        self.table_size
    }

    pub(crate) fn field_slots(self) -> usize {
        self.vtable_size.saturating_sub(4) / 2
    }

    fn table_end(self) -> usize {
        self.pos.saturating_add(self.table_size)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct FbVector {
    pub(crate) count: usize,
    start: usize,
    elem_size: usize,
}

impl<'a> Fb<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        Self { data }
    }

    pub(crate) fn len(&self) -> usize {
        self.data.len()
    }

    fn range(&self, pos: usize, len: usize) -> Result<&'a [u8], String> {
        let end = pos
            .checked_add(len)
            .ok_or_else(|| "FlatBuffers: offset overflow".to_string())?;
        self.data
            .get(pos..end)
            .ok_or_else(|| "FlatBuffers: range out of bounds".to_string())
    }

    fn u16_at(&self, pos: usize) -> Result<u16, String> {
        let bytes = self.range(pos, 2)?;
        Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    fn i32_at(&self, pos: usize) -> Result<i32, String> {
        let bytes = self.range(pos, 4)?;
        Ok(i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn u32_at(&self, pos: usize) -> Result<u32, String> {
        let bytes = self.range(pos, 4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn table_info(&self, pos: usize) -> Result<FbTable, String> {
        let soffset = self.i32_at(pos)?;
        if soffset == 0 {
            return Err("FlatBuffers: zero vtable offset".to_string());
        }
        let vtable_i64 = i64::try_from(pos)
            .map_err(|_| "FlatBuffers: table offset too large".to_string())?
            .checked_sub(i64::from(soffset))
            .ok_or_else(|| "FlatBuffers: vtable offset overflow".to_string())?;
        let vtable = usize::try_from(vtable_i64)
            .map_err(|_| "FlatBuffers: invalid vtable offset".to_string())?;
        let vtable_size = self.u16_at(vtable)? as usize;
        if vtable_size < 4 || !vtable_size.is_multiple_of(2) || vtable_size > MAX_VTABLE_BYTES {
            return Err(format!("FlatBuffers: invalid vtable size {vtable_size}"));
        }
        let _ = self.range(vtable, vtable_size)?;
        let table_size = self.u16_at(
            vtable
                .checked_add(2)
                .ok_or_else(|| "FlatBuffers: vtable offset overflow".to_string())?,
        )? as usize;
        if !(4..=MAX_TABLE_SIZE).contains(&table_size) {
            return Err(format!("FlatBuffers: invalid table size {table_size}"));
        }
        let table_end = pos
            .checked_add(table_size)
            .ok_or_else(|| "FlatBuffers: table offset overflow".to_string())?;
        if table_end > self.data.len() {
            return Err("FlatBuffers: table extends past end of buffer".to_string());
        }
        Ok(FbTable {
            pos,
            vtable,
            vtable_offset: soffset,
            vtable_size,
            table_size,
        })
    }

    pub(crate) fn root_table(&self) -> Result<FbTable, String> {
        if self.data.len() < 4 {
            return Err("FlatBuffers: buffer is shorter than the root offset".to_string());
        }
        let root = self.u32_at(0)? as usize;
        if root < 4 || root >= self.data.len() {
            return Err(format!("FlatBuffers: invalid root offset {root}"));
        }
        self.table_info(root)
    }

    pub(crate) fn table_at(&self, pos: usize) -> Result<FbTable, String> {
        self.table_info(pos)
    }

    pub(crate) fn field_pos(&self, table: &FbTable, index: usize) -> Result<Option<usize>, String> {
        let slot = index
            .checked_mul(2)
            .and_then(|value| value.checked_add(4))
            .ok_or_else(|| "FlatBuffers: field index overflow".to_string())?;
        let slot_end = slot
            .checked_add(2)
            .ok_or_else(|| "FlatBuffers: field index overflow".to_string())?;
        if slot_end > table.vtable_size {
            return Ok(None);
        }
        let vtable_slot = table
            .vtable
            .checked_add(slot)
            .ok_or_else(|| "FlatBuffers: vtable offset overflow".to_string())?;
        let offset = self.u16_at(vtable_slot)? as usize;
        if offset == 0 {
            return Ok(None);
        }
        if offset < 4 {
            return Err("FlatBuffers: field overlaps vtable offset".to_string());
        }
        let pos = table
            .pos
            .checked_add(offset)
            .ok_or_else(|| "FlatBuffers: field offset overflow".to_string())?;
        if pos >= table.table_end() || pos >= self.data.len() {
            return Err("FlatBuffers: field offset out of bounds".to_string());
        }
        Ok(Some(pos))
    }

    fn field_slice(
        &self,
        table: &FbTable,
        index: usize,
        len: usize,
    ) -> Result<Option<&'a [u8]>, String> {
        let Some(pos) = self.field_pos(table, index)? else {
            return Ok(None);
        };
        let end = pos
            .checked_add(len)
            .ok_or_else(|| "FlatBuffers: field offset overflow".to_string())?;
        if end > table.table_end() || end > self.data.len() {
            return Err("FlatBuffers: field extends past table".to_string());
        }
        self.range(pos, len).map(Some)
    }

    pub(crate) fn field_u8(&self, table: &FbTable, index: usize) -> Result<Option<u8>, String> {
        Ok(self.field_slice(table, index, 1)?.map(|bytes| bytes[0]))
    }

    pub(crate) fn field_i8(&self, table: &FbTable, index: usize) -> Result<Option<i8>, String> {
        Ok(self.field_u8(table, index)?.map(|value| value as i8))
    }

    pub(crate) fn field_bool(&self, table: &FbTable, index: usize) -> Result<Option<bool>, String> {
        Ok(self.field_u8(table, index)?.map(|value| value != 0))
    }

    pub(crate) fn field_i32(&self, table: &FbTable, index: usize) -> Result<Option<i32>, String> {
        Ok(self
            .field_slice(table, index, 4)?
            .map(|bytes| i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])))
    }

    pub(crate) fn field_u32(&self, table: &FbTable, index: usize) -> Result<Option<u32>, String> {
        Ok(self
            .field_slice(table, index, 4)?
            .map(|bytes| u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])))
    }

    fn offset_target(&self, table: &FbTable, index: usize) -> Result<Option<usize>, String> {
        let Some(bytes) = self.field_slice(table, index, 4)? else {
            return Ok(None);
        };
        let pos = self
            .field_pos(table, index)?
            .ok_or_else(|| "FlatBuffers: missing offset field".to_string())?;
        let offset = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
        if offset == 0 {
            return Err("FlatBuffers: null uoffset field".to_string());
        }
        let target = pos
            .checked_add(offset)
            .ok_or_else(|| "FlatBuffers: uoffset overflow".to_string())?;
        if target >= self.data.len() {
            return Err("FlatBuffers: uoffset out of bounds".to_string());
        }
        Ok(Some(target))
    }

    pub(crate) fn field_string(
        &self,
        table: &FbTable,
        index: usize,
    ) -> Result<Option<String>, String> {
        let Some(target) = self.offset_target(table, index)? else {
            return Ok(None);
        };
        let len = self.u32_at(target)? as usize;
        if len > MAX_STRING_BYTES {
            return Err(format!(
                "FlatBuffers: string length {len} exceeds limit {MAX_STRING_BYTES}"
            ));
        }
        let start = target
            .checked_add(4)
            .ok_or_else(|| "FlatBuffers: string offset overflow".to_string())?;
        let bytes = self.range(start, len)?;
        let end = start
            .checked_add(len)
            .ok_or_else(|| "FlatBuffers: string offset overflow".to_string())?;
        if self.data.get(end) != Some(&0) {
            return Err("FlatBuffers: string is missing its NUL terminator".to_string());
        }
        let text = std::str::from_utf8(bytes)
            .map_err(|_| "FlatBuffers: string is not valid UTF-8".to_string())?;
        Ok(Some(text.to_string()))
    }

    pub(crate) fn field_table(
        &self,
        table: &FbTable,
        index: usize,
    ) -> Result<Option<FbTable>, String> {
        let Some(target) = self.offset_target(table, index)? else {
            return Ok(None);
        };
        self.table_info(target).map(Some)
    }

    pub(crate) fn field_vector(
        &self,
        table: &FbTable,
        index: usize,
        elem_size: usize,
        max_items: usize,
    ) -> Result<Option<FbVector>, String> {
        let Some(target) = self.offset_target(table, index)? else {
            return Ok(None);
        };
        let count = self.u32_at(target)? as usize;
        if count > max_items {
            return Err(format!(
                "FlatBuffers: vector length {count} exceeds limit {max_items}"
            ));
        }
        let total = count
            .checked_mul(elem_size)
            .ok_or_else(|| "FlatBuffers: vector byte length overflow".to_string())?;
        let start = target
            .checked_add(4)
            .ok_or_else(|| "FlatBuffers: vector offset overflow".to_string())?;
        let _ = self.range(start, total)?;
        Ok(Some(FbVector {
            count,
            start,
            elem_size,
        }))
    }

    pub(crate) fn vector_bytes(&self, vector: FbVector) -> Result<&'a [u8], String> {
        if vector.elem_size != 1 {
            return Err("FlatBuffers: byte vector has wrong element size".to_string());
        }
        self.range(vector.start, vector.count)
    }

    pub(crate) fn vector_i32(&self, vector: FbVector) -> Result<Vec<i32>, String> {
        if vector.elem_size != 4 {
            return Err("FlatBuffers: i32 vector has wrong element size".to_string());
        }
        let mut values = Vec::with_capacity(vector.count);
        for index in 0..vector.count {
            let pos = vector
                .start
                .checked_add(
                    index
                        .checked_mul(4)
                        .ok_or_else(|| "FlatBuffers: vector offset overflow".to_string())?,
                )
                .ok_or_else(|| "FlatBuffers: vector offset overflow".to_string())?;
            let bytes = self.range(pos, 4)?;
            values.push(i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]));
        }
        Ok(values)
    }

    pub(crate) fn vector_f32(&self, vector: FbVector) -> Result<Vec<f32>, String> {
        if vector.elem_size != 4 {
            return Err("FlatBuffers: f32 vector has wrong element size".to_string());
        }
        let mut values = Vec::with_capacity(vector.count);
        for index in 0..vector.count {
            let pos = vector
                .start
                .checked_add(
                    index
                        .checked_mul(4)
                        .ok_or_else(|| "FlatBuffers: vector offset overflow".to_string())?,
                )
                .ok_or_else(|| "FlatBuffers: vector offset overflow".to_string())?;
            let bytes = self.range(pos, 4)?;
            values.push(f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]));
        }
        Ok(values)
    }

    pub(crate) fn vector_i64(&self, vector: FbVector) -> Result<Vec<i64>, String> {
        if vector.elem_size != 8 {
            return Err("FlatBuffers: i64 vector has wrong element size".to_string());
        }
        let mut values = Vec::with_capacity(vector.count);
        for index in 0..vector.count {
            let pos = vector
                .start
                .checked_add(
                    index
                        .checked_mul(8)
                        .ok_or_else(|| "FlatBuffers: vector offset overflow".to_string())?,
                )
                .ok_or_else(|| "FlatBuffers: vector offset overflow".to_string())?;
            let bytes = self.range(pos, 8)?;
            values.push(i64::from_le_bytes([
                bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
            ]));
        }
        Ok(values)
    }

    pub(crate) fn vector_table_at(
        &self,
        vector: FbVector,
        index: usize,
    ) -> Result<FbTable, String> {
        if vector.elem_size != 4 {
            return Err("FlatBuffers: table vector has wrong element size".to_string());
        }
        if index >= vector.count {
            return Err("FlatBuffers: table vector index out of bounds".to_string());
        }
        let pos = vector
            .start
            .checked_add(
                index
                    .checked_mul(4)
                    .ok_or_else(|| "FlatBuffers: vector offset overflow".to_string())?,
            )
            .ok_or_else(|| "FlatBuffers: vector offset overflow".to_string())?;
        let offset = self.u32_at(pos)? as usize;
        if offset == 0 {
            return Err("FlatBuffers: null table vector element".to_string());
        }
        let target = pos
            .checked_add(offset)
            .ok_or_else(|| "FlatBuffers: uoffset overflow".to_string())?;
        if target >= self.data.len() {
            return Err("FlatBuffers: table vector element out of bounds".to_string());
        }
        self.table_info(target)
    }
}

/* ------------------------------------------------------------------------- */
/* Generic binary structural validation                                       */
/* ------------------------------------------------------------------------- */

fn validate_binary(bytes: &[u8]) -> Result<Value, String> {
    if bytes.len() < 4 {
        return Err("FlatBuffers: buffer is truncated".to_string());
    }
    let fb = Fb::new(bytes);
    let root = fb.root_table()?;

    let mut out = Map::new();
    out.insert(
        "format".to_string(),
        Value::String("flatbuffers-binary".to_string()),
    );
    out.insert("size".to_string(), Value::from(bytes.len() as u64));
    out.insert("root_offset".to_string(), Value::from(root.pos() as u64));
    out.insert("schema_decoded".to_string(), Value::Bool(false));
    out.insert("sha256".to_string(), Value::String(sha256_hex(bytes)));

    if root.pos() >= 8 && bytes.len() >= 8 {
        let identifier = &bytes[4..8];
        if identifier.iter().all(|byte| byte.is_ascii_graphic())
            && let Ok(text) = std::str::from_utf8(identifier)
        {
            out.insert(
                "file_identifier".to_string(),
                Value::String(text.to_string()),
            );
        }
    }

    let mut table_obj = Map::new();
    table_obj.insert("offset".to_string(), Value::from(root.pos() as u64));
    table_obj.insert(
        "vtable_offset".to_string(),
        Value::from(i64::from(root.vtable_offset())),
    );
    table_obj.insert(
        "vtable_pos".to_string(),
        Value::from(root.vtable_pos() as u64),
    );
    table_obj.insert(
        "vtable_size".to_string(),
        Value::from(root.vtable_size() as u64),
    );
    table_obj.insert(
        "table_size".to_string(),
        Value::from(root.table_size() as u64),
    );
    table_obj.insert(
        "field_slots".to_string(),
        Value::from(root.field_slots() as u64),
    );
    out.insert("root_table".to_string(), Value::Object(table_obj));

    // Best-effort bounded probe of fields that look like valid child tables.
    // This never interprets schema field names or scalar types.
    let mut visited: HashSet<usize> = HashSet::new();
    let mut queue: VecDeque<(FbTable, usize)> = VecDeque::new();
    visited.insert(root.pos());
    queue.push_back((root, 1usize));
    let mut max_depth = 1usize;
    let mut tables_validated = 1usize;
    while let Some((table, depth)) = queue.pop_front() {
        if depth >= MAX_PROBE_DEPTH || tables_validated >= MAX_PROBE_TABLES {
            continue;
        }
        for index in 0..table.field_slots() {
            if tables_validated >= MAX_PROBE_TABLES {
                break;
            }
            let Ok(Some(candidate)) = fb.field_u32(&table, index) else {
                continue;
            };
            let Ok(Some(field_pos)) = fb.field_pos(&table, index) else {
                continue;
            };
            let Some(target) = field_pos.checked_add(candidate as usize) else {
                continue;
            };
            if target < 4 || target >= bytes.len() || visited.contains(&target) {
                continue;
            }
            let Ok(child) = fb.table_at(target) else {
                continue;
            };
            visited.insert(target);
            tables_validated = tables_validated.saturating_add(1);
            let child_depth = depth.saturating_add(1);
            if child_depth > max_depth {
                max_depth = child_depth;
            }
            queue.push_back((child, child_depth));
        }
    }
    out.insert("depth".to_string(), Value::from(max_depth as u64));
    out.insert(
        "tables_validated".to_string(),
        Value::from(tables_validated as u64),
    );

    Ok(Value::Object(out))
}

/* ------------------------------------------------------------------------- */
/* FlatBuffers schema text parser                                             */
/* ------------------------------------------------------------------------- */

#[derive(Clone)]
enum Token {
    Ident(String),
    Str(String),
    Num(String),
    Sym(char),
    Eof,
}

fn token_desc(token: &Token) -> String {
    match token {
        Token::Ident(value) => format!("identifier '{value}'"),
        Token::Str(value) => format!("string \"{value}\""),
        Token::Num(value) => format!("number '{value}'"),
        Token::Sym(value) => format!("symbol '{value}'"),
        Token::Eof => "end of file".to_string(),
    }
}

fn tokenize(text: &str) -> Result<Vec<Token>, String> {
    let raw = text.as_bytes();
    let mut index = 0usize;
    let mut tokens = Vec::new();
    while index < raw.len() {
        let byte = raw[index];
        if byte.is_ascii_whitespace() {
            index += 1;
            continue;
        }
        if byte == b'/' && index + 1 < raw.len() {
            if raw[index + 1] == b'/' {
                index += 2;
                while index < raw.len() && raw[index] != b'\n' && raw[index] != b'\r' {
                    index += 1;
                }
                continue;
            }
            if raw[index + 1] == b'*' {
                index += 2;
                let mut closed = false;
                while index + 1 < raw.len() {
                    if raw[index] == b'*' && raw[index + 1] == b'/' {
                        index += 2;
                        closed = true;
                        break;
                    }
                    index += 1;
                }
                if !closed {
                    return Err("flatbuffers schema: unterminated block comment".to_string());
                }
                continue;
            }
        }
        let token = if byte == b'"' {
            index += 1;
            let mut value = String::new();
            let mut closed = false;
            while index < raw.len() {
                let Some(ch) = text[index..].chars().next() else {
                    break;
                };
                index += ch.len_utf8();
                if ch == '"' {
                    closed = true;
                    break;
                }
                if ch == '\\' {
                    let Some(escape) = text[index..].chars().next() else {
                        return Err("flatbuffers schema: truncated string escape".to_string());
                    };
                    index += escape.len_utf8();
                    match escape {
                        'n' => value.push('\n'),
                        'r' => value.push('\r'),
                        't' => value.push('\t'),
                        '\\' => value.push('\\'),
                        '"' => value.push('"'),
                        '\'' => value.push('\''),
                        '/' => value.push('/'),
                        '0' => value.push('\0'),
                        'u' => {
                            if index + 4 > raw.len() {
                                return Err(
                                    "flatbuffers schema: truncated unicode escape".to_string()
                                );
                            }
                            let digits = &raw[index..index + 4];
                            let text_digits = std::str::from_utf8(digits).map_err(|_| {
                                "flatbuffers schema: invalid unicode escape".to_string()
                            })?;
                            let code = u32::from_str_radix(text_digits, 16).map_err(|_| {
                                "flatbuffers schema: invalid unicode escape".to_string()
                            })?;
                            value.push(char::from_u32(code).unwrap_or('\u{FFFD}'));
                            index += 4;
                        }
                        other => {
                            value.push('\\');
                            value.push(other);
                        }
                    }
                } else {
                    value.push(ch);
                }
                if value.len() > MAX_SCHEMA_STRING {
                    return Err("flatbuffers schema: string literal too long".to_string());
                }
            }
            if !closed {
                return Err("flatbuffers schema: unterminated string literal".to_string());
            }
            Token::Str(value)
        } else if matches!(
            byte,
            b'{' | b'}' | b'[' | b']' | b'(' | b')' | b':' | b';' | b',' | b'=' | b'.'
        ) {
            index += 1;
            Token::Sym(char::from(byte))
        } else if byte.is_ascii_alphabetic() || byte == b'_' {
            let start = index;
            while index < raw.len() && (raw[index].is_ascii_alphanumeric() || raw[index] == b'_') {
                index += 1;
            }
            Token::Ident(text[start..index].to_string())
        } else if (byte == b'-' || byte == b'+')
            && index + 1 < raw.len()
            && raw[index + 1].is_ascii_alphabetic()
        {
            let start = index;
            index += 1;
            while index < raw.len() && (raw[index].is_ascii_alphanumeric() || raw[index] == b'_') {
                index += 1;
            }
            Token::Ident(text[start..index].to_string())
        } else if byte.is_ascii_digit()
            || ((byte == b'-' || byte == b'+')
                && index + 1 < raw.len()
                && (raw[index + 1].is_ascii_digit() || raw[index + 1] == b'.'))
            || (byte == b'.' && index + 1 < raw.len() && raw[index + 1].is_ascii_digit())
        {
            let start = index;
            if byte == b'-' || byte == b'+' {
                index += 1;
            }
            while index < raw.len() {
                let current = raw[index];
                if current.is_ascii_alphanumeric()
                    || current == b'.'
                    || ((current == b'+' || current == b'-')
                        && index > start
                        && matches!(raw[index - 1], b'e' | b'E'))
                {
                    index += 1;
                } else {
                    break;
                }
            }
            Token::Num(text[start..index].to_string())
        } else {
            return Err(format!(
                "flatbuffers schema: unexpected character 0x{byte:02x}"
            ));
        };
        tokens.push(token);
        if tokens.len() > MAX_SCHEMA_TOKENS {
            return Err(format!(
                "flatbuffers schema: token count exceeds limit {MAX_SCHEMA_TOKENS}"
            ));
        }
    }
    tokens.push(Token::Eof);
    Ok(tokens)
}

struct SchemaParser {
    tokens: Vec<Token>,
    pos: usize,
    items: usize,
}

struct TypeRef {
    name: String,
    vector: bool,
    fixed: Option<String>,
}

impl SchemaParser {
    fn next_token(&mut self) -> Token {
        match self.tokens.get(self.pos) {
            Some(token) => {
                self.pos = self.pos.saturating_add(1);
                token.clone()
            }
            None => Token::Eof,
        }
    }

    fn peek_is_sym(&self, symbol: char) -> bool {
        matches!(self.tokens.get(self.pos), Some(Token::Sym(value)) if *value == symbol)
    }

    fn peek_is_ident(&self) -> bool {
        matches!(self.tokens.get(self.pos), Some(Token::Ident(_)))
    }

    fn consume_sym(&mut self, symbol: char) -> bool {
        if self.peek_is_sym(symbol) {
            self.pos = self.pos.saturating_add(1);
            true
        } else {
            false
        }
    }

    fn expect_sym(&mut self, symbol: char) -> Result<(), String> {
        if self.consume_sym(symbol) {
            Ok(())
        } else {
            Err(format!(
                "flatbuffers schema: expected '{symbol}', found {}",
                token_desc(&self.next_token())
            ))
        }
    }

    fn expect_ident(&mut self) -> Result<String, String> {
        match self.next_token() {
            Token::Ident(value) => Ok(value),
            other => Err(format!(
                "flatbuffers schema: expected identifier, found {}",
                token_desc(&other)
            )),
        }
    }

    fn expect_string(&mut self) -> Result<String, String> {
        match self.next_token() {
            Token::Str(value) => Ok(value),
            other => Err(format!(
                "flatbuffers schema: expected string, found {}",
                token_desc(&other)
            )),
        }
    }

    fn expect_number(&mut self) -> Result<String, String> {
        match self.next_token() {
            Token::Num(value) => Ok(value),
            other => Err(format!(
                "flatbuffers schema: expected number, found {}",
                token_desc(&other)
            )),
        }
    }

    fn expect_qualified_name(&mut self) -> Result<String, String> {
        let mut name = self.expect_ident()?;
        while self.consume_sym('.') {
            name.push('.');
            name.push_str(&self.expect_ident()?);
        }
        Ok(name)
    }

    fn charge_item(&mut self) -> Result<(), String> {
        self.items = self
            .items
            .checked_add(1)
            .ok_or_else(|| "flatbuffers schema: item count overflow".to_string())?;
        if self.items > MAX_SCHEMA_ITEMS {
            return Err(format!(
                "flatbuffers schema: declaration/field count exceeds limit {MAX_SCHEMA_ITEMS}"
            ));
        }
        Ok(())
    }

    fn parse_type(&mut self, depth: usize) -> Result<TypeRef, String> {
        if depth > MAX_TYPE_DEPTH {
            return Err("flatbuffers schema: type nesting too deep".to_string());
        }
        if self.consume_sym('[') {
            let inner = self.parse_type(depth + 1)?;
            if inner.vector || inner.fixed.is_some() {
                return Err("flatbuffers schema: nested array/vector type".to_string());
            }
            if self.consume_sym(':') {
                let raw = self.expect_number()?;
                self.expect_sym(']')?;
                return Ok(TypeRef {
                    name: inner.name,
                    vector: false,
                    fixed: Some(raw),
                });
            }
            self.expect_sym(']')?;
            return Ok(TypeRef {
                name: inner.name,
                vector: true,
                fixed: None,
            });
        }
        let name = self.expect_qualified_name()?;
        Ok(TypeRef {
            name,
            vector: false,
            fixed: None,
        })
    }

    fn parse_default(&mut self) -> Result<Value, String> {
        match self.next_token() {
            Token::Num(raw) => Ok(number_value(&raw)),
            Token::Str(value) => Ok(Value::String(value)),
            Token::Ident(value) => match value.as_str() {
                "true" => Ok(Value::Bool(true)),
                "false" => Ok(Value::Bool(false)),
                "null" => Ok(Value::Null),
                _ => Ok(Value::String(value)),
            },
            other => Err(format!(
                "flatbuffers schema: invalid default value {}",
                token_desc(&other)
            )),
        }
    }

    fn parse_attr_value(&mut self) -> Result<Value, String> {
        match self.next_token() {
            Token::Str(value) => Ok(Value::String(value)),
            Token::Num(raw) => Ok(number_value(&raw)),
            Token::Ident(value) => match value.as_str() {
                "true" => Ok(Value::Bool(true)),
                "false" => Ok(Value::Bool(false)),
                "null" => Ok(Value::Null),
                _ => {
                    if let Ok(number) = value.parse::<i64>() {
                        Ok(Value::from(number))
                    } else {
                        Ok(Value::String(value))
                    }
                }
            },
            other => Err(format!(
                "flatbuffers schema: invalid attribute value {}",
                token_desc(&other)
            )),
        }
    }

    fn parse_attributes(&mut self) -> Result<Map<String, Value>, String> {
        self.expect_sym('(')?;
        let mut attributes = Map::new();
        if self.consume_sym(')') {
            return Ok(attributes);
        }
        loop {
            let key = match self.next_token() {
                Token::Ident(value) => value,
                Token::Str(value) => value,
                other => {
                    return Err(format!(
                        "flatbuffers schema: expected attribute name, found {}",
                        token_desc(&other)
                    ));
                }
            };
            let value = if self.consume_sym(':') {
                self.parse_attr_value()?
            } else {
                Value::Bool(true)
            };
            self.charge_item()?;
            attributes.insert(key, value);
            if self.consume_sym(',') {
                if self.consume_sym(')') {
                    break;
                }
                continue;
            }
            self.expect_sym(')')?;
            break;
        }
        Ok(attributes)
    }

    fn parse_field(&mut self) -> Result<Value, String> {
        let name = self.expect_ident()?;
        self.expect_sym(':')?;
        let ty = self.parse_type(0)?;
        let mut field = Map::new();
        field.insert("name".to_string(), Value::String(name));
        field.insert("type".to_string(), Value::String(ty.name));
        field.insert("vector".to_string(), Value::Bool(ty.vector));
        if let Some(fixed) = ty.fixed {
            field.insert("fixed_array".to_string(), Value::String(fixed));
        }
        if self.consume_sym('=') {
            let default = self.parse_default()?;
            field.insert("default".to_string(), default);
        }
        if self.peek_is_sym('(') {
            let attributes = self.parse_attributes()?;
            if !attributes.is_empty() {
                field.insert("attributes".to_string(), Value::Object(attributes));
            }
        }
        self.expect_sym(';')?;
        self.charge_item()?;
        Ok(Value::Object(field))
    }

    fn parse_record(&mut self, target: &mut BTreeMap<String, Value>) -> Result<(), String> {
        let name = self.expect_ident()?;
        let mut record_attributes = Map::new();
        if self.peek_is_sym('(') {
            record_attributes = self.parse_attributes()?;
        }
        self.expect_sym('{')?;
        let mut fields = Vec::new();
        let mut field_names: HashSet<String> = HashSet::new();
        loop {
            if self.consume_sym('}') {
                break;
            }
            let field = self.parse_field()?;
            if let Some(field_name) = field.get("name").and_then(Value::as_str)
                && !field_names.insert(field_name.to_string())
            {
                return Err(format!(
                    "flatbuffers schema: duplicate field '{field_name}' in '{name}'"
                ));
            }
            fields.push(field);
        }
        if self.peek_is_sym('(') {
            let extra = self.parse_attributes()?;
            for (key, value) in extra {
                record_attributes.insert(key, value);
            }
        }
        let mut object = Map::new();
        object.insert("fields".to_string(), Value::Array(fields));
        if !record_attributes.is_empty() {
            object.insert("attributes".to_string(), Value::Object(record_attributes));
        }
        if target.insert(name.clone(), Value::Object(object)).is_some() {
            return Err(format!(
                "flatbuffers schema: duplicate type declaration '{name}'"
            ));
        }
        self.charge_item()?;
        Ok(())
    }

    fn parse_enum(&mut self) -> Result<(String, Value), String> {
        let name = self.expect_ident()?;
        let mut underlying = None;
        if self.consume_sym(':') {
            underlying = Some(self.expect_qualified_name()?);
        }
        let mut attributes = Map::new();
        if self.peek_is_sym('(') {
            attributes = self.parse_attributes()?;
        }
        self.expect_sym('{')?;
        let mut members = Vec::new();
        let mut next_value: i128 = 0;
        let mut member_names: HashSet<String> = HashSet::new();
        loop {
            if self.consume_sym('}') {
                break;
            }
            let member = self.expect_ident()?;
            if !member_names.insert(member.clone()) {
                return Err(format!(
                    "flatbuffers schema: duplicate enum member '{member}' in '{name}'"
                ));
            }
            let value = if self.consume_sym('=') {
                let raw = self.expect_number()?;
                parse_integer(&raw)?
            } else {
                next_value
            };
            next_value = value
                .checked_add(1)
                .ok_or_else(|| "flatbuffers schema: enum value overflow".to_string())?;
            let mut object = Map::new();
            object.insert("name".to_string(), Value::String(member));
            object.insert("value".to_string(), integer_value(value)?);
            members.push(Value::Object(object));
            self.charge_item()?;
            if self.consume_sym(',') {
                continue;
            }
            if self.peek_is_sym('}') || self.peek_is_ident() {
                continue;
            }
            self.expect_sym('}')?;
            break;
        }
        let mut object = Map::new();
        if let Some(underlying) = underlying {
            object.insert("underlying_type".to_string(), Value::String(underlying));
        }
        if !attributes.is_empty() {
            object.insert("attributes".to_string(), Value::Object(attributes));
        }
        object.insert("members".to_string(), Value::Array(members));
        Ok((name, Value::Object(object)))
    }

    fn parse_union(&mut self) -> Result<(String, Value), String> {
        let name = self.expect_ident()?;
        let mut underlying = None;
        if self.consume_sym(':') {
            underlying = Some(self.expect_qualified_name()?);
        }
        let mut attributes = Map::new();
        if self.peek_is_sym('(') {
            attributes = self.parse_attributes()?;
        }
        self.expect_sym('{')?;
        let mut members = Vec::new();
        let mut member_names: HashSet<String> = HashSet::new();
        loop {
            if self.consume_sym('}') {
                break;
            }
            let member = self.expect_ident()?;
            if !member_names.insert(member.clone()) {
                return Err(format!(
                    "flatbuffers schema: duplicate union member '{member}' in '{name}'"
                ));
            }
            let mut object = Map::new();
            object.insert("name".to_string(), Value::String(member));
            if self.consume_sym(':') {
                let alias = self.expect_qualified_name()?;
                object.insert("type".to_string(), Value::String(alias));
            }
            if self.consume_sym('=') {
                let raw = self.expect_number()?;
                let value = parse_integer(&raw)?;
                object.insert("value".to_string(), integer_value(value)?);
            }
            members.push(Value::Object(object));
            self.charge_item()?;
            if self.consume_sym(',') {
                continue;
            }
            if self.peek_is_sym('}') || self.peek_is_ident() {
                continue;
            }
            self.expect_sym('}')?;
            break;
        }
        let mut object = Map::new();
        if let Some(underlying) = underlying {
            object.insert("underlying_type".to_string(), Value::String(underlying));
        }
        if !attributes.is_empty() {
            object.insert("attributes".to_string(), Value::Object(attributes));
        }
        object.insert("members".to_string(), Value::Array(members));
        Ok((name, Value::Object(object)))
    }

    fn parse(mut self) -> Result<Value, String> {
        let mut namespace: Option<String> = None;
        let mut root_type: Option<String> = None;
        let mut file_identifier: Option<String> = None;
        let mut file_extension: Option<String> = None;
        let mut includes: Vec<Value> = Vec::new();
        let mut declared_attributes: Vec<Value> = Vec::new();
        let mut tables: BTreeMap<String, Value> = BTreeMap::new();
        let mut structs: BTreeMap<String, Value> = BTreeMap::new();
        let mut enums: BTreeMap<String, Value> = BTreeMap::new();
        let mut unions: BTreeMap<String, Value> = BTreeMap::new();

        loop {
            match self.next_token() {
                Token::Eof => break,
                Token::Ident(keyword) => match keyword.as_str() {
                    "namespace" => {
                        let value = self.expect_qualified_name()?;
                        self.expect_sym(';')?;
                        namespace = Some(value);
                    }
                    "include" => {
                        let value = self.expect_string()?;
                        self.expect_sym(';')?;
                        includes.push(Value::String(value));
                        self.charge_item()?;
                    }
                    "attribute" => {
                        let value = match self.next_token() {
                            Token::Str(value) => value,
                            Token::Ident(value) => value,
                            other => {
                                return Err(format!(
                                    "flatbuffers schema: invalid attribute declaration {}",
                                    token_desc(&other)
                                ));
                            }
                        };
                        self.expect_sym(';')?;
                        declared_attributes.push(Value::String(value));
                        self.charge_item()?;
                    }
                    "root_type" => {
                        let value = self.expect_qualified_name()?;
                        self.expect_sym(';')?;
                        root_type = Some(value);
                    }
                    "file_identifier" => {
                        let value = self.expect_string()?;
                        self.expect_sym(';')?;
                        if value.len() != 4 || !value.is_ascii() {
                            return Err(
                                "flatbuffers schema: file_identifier must be 4 ASCII characters"
                                    .to_string(),
                            );
                        }
                        file_identifier = Some(value);
                    }
                    "file_extension" => {
                        let value = self.expect_string()?;
                        self.expect_sym(';')?;
                        file_extension = Some(value);
                    }
                    "table" => self.parse_record(&mut tables)?,
                    "struct" => self.parse_record(&mut structs)?,
                    "enum" => {
                        let (name, value) = self.parse_enum()?;
                        if enums.insert(name.clone(), value).is_some() {
                            return Err(format!(
                                "flatbuffers schema: duplicate enum declaration '{name}'"
                            ));
                        }
                    }
                    "union" => {
                        let (name, value) = self.parse_union()?;
                        if unions.insert(name.clone(), value).is_some() {
                            return Err(format!(
                                "flatbuffers schema: duplicate union declaration '{name}'"
                            ));
                        }
                    }
                    other => {
                        return Err(format!(
                            "flatbuffers schema: unexpected declaration '{other}'"
                        ));
                    }
                },
                other => {
                    return Err(format!(
                        "flatbuffers schema: unexpected token {}",
                        token_desc(&other)
                    ));
                }
            }
        }

        let mut out = Map::new();
        out.insert(
            "format".to_string(),
            Value::String("flatbuffers-schema".to_string()),
        );
        if let Some(namespace) = namespace {
            out.insert("namespace".to_string(), Value::String(namespace));
        }
        if let Some(root_type) = root_type {
            out.insert("root_type".to_string(), Value::String(root_type));
        }
        if let Some(file_identifier) = file_identifier {
            out.insert(
                "file_identifier".to_string(),
                Value::String(file_identifier),
            );
        }
        if let Some(file_extension) = file_extension {
            out.insert("file_extension".to_string(), Value::String(file_extension));
        }
        if !includes.is_empty() {
            out.insert("includes".to_string(), Value::Array(includes));
        }
        if !declared_attributes.is_empty() {
            out.insert(
                "declared_attributes".to_string(),
                Value::Array(declared_attributes),
            );
        }
        out.insert(
            "tables".to_string(),
            Value::Object(tables.into_iter().collect()),
        );
        out.insert(
            "structs".to_string(),
            Value::Object(structs.into_iter().collect()),
        );
        out.insert(
            "enums".to_string(),
            Value::Object(enums.into_iter().collect()),
        );
        out.insert(
            "unions".to_string(),
            Value::Object(unions.into_iter().collect()),
        );
        Ok(Value::Object(out))
    }
}

fn parse_schema(bytes: &[u8]) -> Result<Value, String> {
    if bytes.len() > MAX_SCHEMA_BYTES {
        return Err(format!(
            "flatbuffers schema: size {} exceeds limit {MAX_SCHEMA_BYTES} bytes",
            bytes.len()
        ));
    }
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    let text = std::str::from_utf8(bytes)
        .map_err(|_| "flatbuffers schema: text is not valid UTF-8".to_string())?;
    let tokens = tokenize(text)?;
    SchemaParser {
        tokens,
        pos: 0,
        items: 0,
    }
    .parse()
}

fn number_value(raw: &str) -> Value {
    if let Ok(value) = raw.parse::<i64>() {
        return Value::from(value);
    }
    if let Ok(value) = raw.parse::<u64>() {
        return Value::from(value);
    }
    let (negative, body) = match raw.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, raw.strip_prefix('+').unwrap_or(raw)),
    };
    if let Some(hex) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X"))
        && let Ok(value) = u64::from_str_radix(hex, 16)
    {
        if !negative {
            return Value::from(value);
        }
        if value <= (i64::MAX as u64).saturating_add(1)
            && let Ok(value) = i64::try_from(-(value as i128))
        {
            return Value::from(value);
        }
    }
    if let Ok(value) = raw.parse::<f64>()
        && value.is_finite()
        && let Some(number) = serde_json::Number::from_f64(value)
    {
        return Value::Number(number);
    }
    Value::String(raw.to_string())
}

fn parse_integer(raw: &str) -> Result<i128, String> {
    let (negative, body) = match raw.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, raw.strip_prefix('+').unwrap_or(raw)),
    };
    let value: u128 = if let Some(hex) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X"))
    {
        u128::from_str_radix(hex, 16)
            .map_err(|_| format!("flatbuffers schema: invalid integer '{raw}'"))?
    } else {
        body.parse::<u128>()
            .map_err(|_| format!("flatbuffers schema: invalid integer '{raw}'"))?
    };
    if negative {
        if value > (i128::MAX as u128).saturating_add(1) {
            return Err(format!("flatbuffers schema: integer '{raw}' out of range"));
        }
        if value == (i128::MAX as u128).saturating_add(1) {
            return Ok(i128::MIN);
        }
        Ok(-(value as i128))
    } else {
        i128::try_from(value)
            .map_err(|_| format!("flatbuffers schema: integer '{raw}' out of range"))
    }
}

fn integer_value(value: i128) -> Result<Value, String> {
    if let Ok(signed) = i64::try_from(value) {
        Ok(Value::from(signed))
    } else if let Ok(unsigned) = u64::try_from(value) {
        Ok(Value::from(unsigned))
    } else {
        Err("flatbuffers schema: enum value out of JSON integer range".to_string())
    }
}

pub(crate) fn sha256_hex(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

#[cfg(test)]
#[path = "../../tests/unit/diff/flatbuffers.rs"]
mod tests;
