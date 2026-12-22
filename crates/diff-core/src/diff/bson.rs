//! BSON document parser producing deterministic JSON-friendly values.
//!
//! A `.bson` file may contain a single document or a concatenation of
//! top-level documents (common for exports). A single top-level document is
//! returned directly as a JSON object; two or more documents are returned as
//! `{"$documents": [<doc>, ...]}` so the stream shape stays distinguishable
//! from a single document. Empty input, trailing garbage, malformed lengths,
//! invalid UTF-8, unknown element types, and nesting deeper than
//! [`MAX_DEPTH`] are rejected with an error.
//!
//! Type mapping:
//! - double: finite values become JSON numbers; non-finite values become
//!   `{"$float": "nan" | "inf" | "-inf"}`
//! - string / JavaScript code / symbol: JSON string
//! - embedded document: JSON object (duplicate keys: last value wins)
//! - array: JSON array; element keys must be sequential decimal indexes
//! - binary: `{"$binary": "<base64>", "subtype": <u8>}`
//! - undefined: `{"$undefined": true}`
//! - ObjectId: 24-character lowercase hex string
//! - UTC datetime: `{"$date_ms": <i64>}`
//! - regex: `{"$regex": pattern, "options": options}`
//! - DBPointer: `{"$db_pointer": {"ref": namespace, "id": <hex>}}`
//! - code with scope: `{"$code_with_scope": {"code": code, "scope": <doc>}}`
//! - timestamp: `{"$timestamp": <u64>}`
//! - decimal128: `{"$decimal128": "<32 lowercase hex>"}`
//! - max key / min key: `{"$max_key": true}` / `{"$min_key": true}`

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Map, Number, Value, json};

/// Maximum nesting depth accepted for embedded documents and arrays.
const MAX_DEPTH: usize = 128;
/// Maximum number of elements accepted across all parsed documents.
const MAX_ELEMENTS: usize = 1_000_000;

/// Parse one or more concatenated BSON documents.
pub fn parse_bson(bytes: &[u8]) -> Result<Value, String> {
    if bytes.is_empty() {
        return Err("BSON input is empty".to_string());
    }
    let mut parser = BsonParser {
        bytes,
        pos: 0,
        elements: 0,
    };
    let mut documents = Vec::new();
    while parser.pos < bytes.len() {
        let entries = parser.parse_document_entries(bytes.len(), 0)?;
        let mut document = Map::new();
        for (key, value) in entries {
            document.insert(key, value);
        }
        documents.push(Value::Object(document));
    }
    match documents.len() {
        0 => Err("BSON input is empty".to_string()),
        1 => documents
            .pop()
            .ok_or_else(|| "BSON input is empty".to_string()),
        _ => Ok(json!({ "$documents": documents })),
    }
}

struct BsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
    elements: usize,
}

impl<'a> BsonParser<'a> {
    fn read_exact(&mut self, len: usize, limit: usize) -> Result<&'a [u8], String> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| "BSON: offset overflow".to_string())?;
        if end > limit || end > self.bytes.len() {
            return Err("BSON: truncated element".to_string());
        }
        let slice = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn read_exact_array<const N: usize>(&mut self, limit: usize) -> Result<[u8; N], String> {
        let slice = self.read_exact(N, limit)?;
        slice
            .try_into()
            .map_err(|_| "BSON: truncated fixed-width field".to_string())
    }

    fn read_u8(&mut self, limit: usize) -> Result<u8, String> {
        Ok(self.read_exact(1, limit)?[0])
    }

    fn read_i32(&mut self, limit: usize) -> Result<i32, String> {
        Ok(i32::from_le_bytes(self.read_exact_array::<4>(limit)?))
    }

    fn read_i64(&mut self, limit: usize) -> Result<i64, String> {
        Ok(i64::from_le_bytes(self.read_exact_array::<8>(limit)?))
    }

    fn read_cstring(&mut self, limit: usize) -> Result<String, String> {
        let start = self.pos;
        if start > limit || limit > self.bytes.len() {
            return Err("BSON: truncated cstring".to_string());
        }
        let haystack = &self.bytes[start..limit];
        let Some(offset) = haystack.iter().position(|&byte| byte == 0) else {
            return Err("BSON: unterminated cstring".to_string());
        };
        let end = start + offset;
        let text = std::str::from_utf8(&self.bytes[start..end])
            .map_err(|_| "BSON: cstring is not valid UTF-8".to_string())?;
        self.pos = end + 1;
        Ok(text.to_string())
    }

    fn read_string(&mut self, limit: usize) -> Result<String, String> {
        let length = self.read_i32(limit)?;
        if length < 1 {
            return Err(format!("BSON: invalid string length {length}"));
        }
        let bytes = self.read_exact(length as usize, limit)?;
        let (content, terminator) = bytes.split_at(length as usize - 1);
        if terminator.first() != Some(&0) {
            return Err("BSON: string is not NUL-terminated".to_string());
        }
        let text = std::str::from_utf8(content)
            .map_err(|_| "BSON: string is not valid UTF-8".to_string())?;
        Ok(text.to_string())
    }

    fn parse_document_entries(
        &mut self,
        limit: usize,
        depth: usize,
    ) -> Result<Vec<(String, Value)>, String> {
        if depth > MAX_DEPTH {
            return Err(format!("BSON: nesting exceeds {MAX_DEPTH} levels"));
        }
        let start = self.pos;
        let length = self.read_i32(limit)?;
        if length < 5 {
            return Err(format!(
                "BSON: document length {length} is smaller than the 5-byte minimum"
            ));
        }
        let end = start
            .checked_add(length as usize)
            .ok_or_else(|| "BSON: document length overflow".to_string())?;
        if end > limit || end > self.bytes.len() {
            return Err("BSON: document length exceeds available bytes".to_string());
        }
        let terminator = end - 1;
        self.pos = start + 4;
        let mut entries = Vec::new();
        while self.pos < terminator {
            let tag = self.read_u8(terminator)?;
            if tag == 0 {
                return Err("BSON: premature document terminator".to_string());
            }
            let key = self.read_cstring(terminator)?;
            let value = self.parse_value(tag, terminator, depth)?;
            self.elements = self
                .elements
                .checked_add(1)
                .ok_or_else(|| "BSON: element count overflow".to_string())?;
            if self.elements > MAX_ELEMENTS {
                return Err(format!(
                    "BSON: document exceeds the limit of {MAX_ELEMENTS} elements"
                ));
            }
            entries.push((key, value));
        }
        if self.pos != terminator {
            return Err("BSON: document elements exceed declared length".to_string());
        }
        if self.bytes.get(terminator).copied() != Some(0) {
            return Err("BSON: missing document NUL terminator".to_string());
        }
        self.pos = end;
        Ok(entries)
    }

    fn parse_document(&mut self, limit: usize, depth: usize) -> Result<Map<String, Value>, String> {
        let entries = self.parse_document_entries(limit, depth)?;
        let mut document = Map::new();
        for (key, value) in entries {
            document.insert(key, value);
        }
        Ok(document)
    }

    fn parse_array(&mut self, limit: usize, depth: usize) -> Result<Vec<Value>, String> {
        let entries = self.parse_document_entries(limit, depth)?;
        let mut values = Vec::with_capacity(entries.len());
        for (expected, (key, value)) in entries.into_iter().enumerate() {
            let index = parse_array_index(&key)?;
            if index != expected {
                return Err(format!(
                    "BSON: array index {index} is out of order (expected {expected})"
                ));
            }
            values.push(value);
        }
        Ok(values)
    }

    fn parse_value(&mut self, tag: u8, limit: usize, depth: usize) -> Result<Value, String> {
        match tag {
            0x01 => {
                let bits = u64::from_le_bytes(self.read_exact_array::<8>(limit)?);
                let value = f64::from_bits(bits);
                if value.is_finite() {
                    Number::from_f64(value)
                        .map(Value::Number)
                        .ok_or_else(|| "BSON: invalid double".to_string())
                } else {
                    let label = if value.is_nan() {
                        "nan"
                    } else if value.is_sign_negative() {
                        "-inf"
                    } else {
                        "inf"
                    };
                    Ok(json!({ "$float": label }))
                }
            }
            0x02 => Ok(Value::String(self.read_string(limit)?)),
            0x03 => Ok(Value::Object(self.parse_document(limit, depth + 1)?)),
            0x04 => Ok(Value::Array(self.parse_array(limit, depth + 1)?)),
            0x05 => {
                let length = self.read_i32(limit)?;
                if length < 0 {
                    return Err(format!("BSON: invalid binary length {length}"));
                }
                let subtype = self.read_u8(limit)?;
                let data = self.read_exact(length as usize, limit)?;
                Ok(json!({
                    "$binary": BASE64.encode(data),
                    "subtype": subtype,
                }))
            }
            0x06 => Ok(json!({ "$undefined": true })),
            0x07 => {
                let raw = self.read_exact(12, limit)?;
                Ok(Value::String(hex_encode(raw)))
            }
            0x08 => {
                let byte = self.read_u8(limit)?;
                match byte {
                    0 => Ok(Value::Bool(false)),
                    1 => Ok(Value::Bool(true)),
                    other => Err(format!("BSON: invalid boolean value {other}")),
                }
            }
            0x09 => {
                let millis = self.read_i64(limit)?;
                Ok(json!({ "$date_ms": millis }))
            }
            0x0A => Ok(Value::Null),
            0x0B => {
                let pattern = self.read_cstring(limit)?;
                let options = self.read_cstring(limit)?;
                Ok(json!({ "$regex": pattern, "options": options }))
            }
            0x0C => {
                let namespace = self.read_string(limit)?;
                let id = hex_encode(self.read_exact(12, limit)?);
                Ok(json!({
                    "$db_pointer": {
                        "ref": namespace,
                        "id": id,
                    }
                }))
            }
            0x0D => Ok(Value::String(self.read_string(limit)?)),
            0x0E => Ok(Value::String(self.read_string(limit)?)),
            0x0F => {
                let start = self.pos;
                let total = self.read_i32(limit)?;
                if total < 4 {
                    return Err(format!("BSON: invalid code-with-scope length {total}"));
                }
                let end = start
                    .checked_add(total as usize)
                    .ok_or_else(|| "BSON: code-with-scope length overflow".to_string())?;
                if end > limit || end > self.bytes.len() {
                    return Err("BSON: code-with-scope length exceeds available bytes".to_string());
                }
                let code = self.read_string(end)?;
                let scope = self.parse_document(end, depth + 1)?;
                if self.pos != end {
                    return Err("BSON: code-with-scope length mismatch".to_string());
                }
                Ok(json!({
                    "$code_with_scope": {
                        "code": code,
                        "scope": Value::Object(scope),
                    }
                }))
            }
            0x10 => Ok(Value::Number(Number::from(self.read_i32(limit)?))),
            0x11 => {
                let raw = u64::from_le_bytes(self.read_exact_array::<8>(limit)?);
                Ok(json!({ "$timestamp": raw }))
            }
            0x12 => Ok(Value::Number(Number::from(self.read_i64(limit)?))),
            0x13 => {
                let raw = self.read_exact(16, limit)?;
                Ok(json!({ "$decimal128": hex_encode(raw) }))
            }
            0x7F => Ok(json!({ "$max_key": true })),
            0xFF => Ok(json!({ "$min_key": true })),
            other => Err(format!("BSON: unsupported element type 0x{other:02x}")),
        }
    }
}

fn parse_array_index(key: &str) -> Result<usize, String> {
    if key.is_empty()
        || (key.len() > 1 && key.starts_with('0'))
        || !key.bytes().all(|byte| byte.is_ascii_digit())
    {
        return Err(format!("BSON: invalid array index {key:?}"));
    }
    key.parse::<usize>()
        .map_err(|_| format!("BSON: array index {key:?} is out of range"))
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        output.push(HEX[usize::from(byte >> 4)] as char);
        output.push(HEX[usize::from(byte & 0x0f)] as char);
    }
    output
}

#[cfg(test)]
#[path = "../../tests/unit/diff/bson.rs"]
mod tests;
