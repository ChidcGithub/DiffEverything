use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Map, Number, Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// Decode a CBOR document into a JSON value.
///
/// Byte strings become `{"$bytes": "<base64>"}`, tags become
/// `{"$tag": <number>, "value": ...}` and non-finite floats become
/// `{"$float": "nan" | "inf" | "-inf"}` so no information is silently lost.
/// Maximum nesting accepted from an untrusted serialization payload. Every
/// recursive decoder in this module shares the limit so a small malicious
/// file cannot exhaust the process stack.
const MAX_NESTING: usize = 128;

pub fn parse_cbor(bytes: &[u8]) -> Result<Value, String> {
    let mut reader = CborReader { bytes, pos: 0 };
    let mut values = Vec::new();
    while !reader.is_empty() {
        values.push(reader.value(0)?);
    }
    match values.len() {
        0 => Err("CBOR input is empty".to_string()),
        1 => Ok(values.remove(0)),
        // A stream of top-level values is not the same thing as one array
        // containing those values; keep them distinguishable.
        _ => Ok(json!({ "$sequence": values })),
    }
}

struct CborReader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl CborReader<'_> {
    fn is_empty(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    fn byte(&mut self) -> Result<u8, String> {
        let value = *self
            .bytes
            .get(self.pos)
            .ok_or_else(|| "CBOR: unexpected end of input".to_string())?;
        self.pos += 1;
        Ok(value)
    }

    fn take(&mut self, len: usize) -> Result<&[u8], String> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| "CBOR: length overflow".to_string())?;
        let slice = self
            .bytes
            .get(self.pos..end)
            .ok_or_else(|| "CBOR: truncated payload".to_string())?;
        self.pos = end;
        Ok(slice)
    }

    fn take_array<const N: usize>(&mut self) -> Result<[u8; N], String> {
        self.take(N)?
            .try_into()
            .map_err(|_| "CBOR: truncated fixed-width field".to_string())
    }

    fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.pos)
    }

    fn argument(&mut self, info: u8) -> Result<Option<u64>, String> {
        Ok(match info {
            0..=23 => Some(u64::from(info)),
            24 => Some(u64::from(self.byte()?)),
            25 => Some(u64::from(u16::from_be_bytes(self.take_array::<2>()?))),
            26 => Some(u64::from(u32::from_be_bytes(self.take_array::<4>()?))),
            27 => Some(u64::from_be_bytes(self.take_array::<8>()?)),
            31 => None,
            _ => return Err(format!("CBOR: reserved additional information {info}")),
        })
    }

    fn value(&mut self, depth: usize) -> Result<Value, String> {
        if depth > MAX_NESTING {
            return Err(format!("CBOR: nesting exceeds {MAX_NESTING} levels"));
        }
        let initial = self.byte()?;
        let major = initial >> 5;
        let info = initial & 0x1f;
        match major {
            0 => {
                let value = self
                    .argument(info)?
                    .ok_or_else(|| "CBOR: indefinite integer".to_string())?;
                Ok(Value::Number(Number::from(value)))
            }
            1 => {
                let value = self
                    .argument(info)?
                    .ok_or_else(|| "CBOR: indefinite negative integer".to_string())?;
                if value <= i64::MAX as u64 {
                    Ok(Value::Number(Number::from(-1i64 - value as i64)))
                } else {
                    Ok(Value::String(format!("-{}", u128::from(value) + 1)))
                }
            }
            2 => self.byte_string(info),
            3 => self.text_string(info),
            4 => self.array(info, depth + 1),
            5 => self.map(info, depth + 1),
            6 => {
                let tag = self
                    .argument(info)?
                    .ok_or_else(|| "CBOR: indefinite tag".to_string())?;
                let value = self.value(depth + 1)?;
                Ok(json!({"$tag": tag, "value": value}))
            }
            7 => self.simple(info),
            _ => Err(format!("CBOR: unsupported major type {major}")),
        }
    }

    fn byte_string(&mut self, info: u8) -> Result<Value, String> {
        let data = match self.argument(info)? {
            Some(len) => self.take(usize::try_from(len).map_err(|_| "CBOR: length overflow")?)?,
            None => {
                let mut data = Vec::new();
                loop {
                    if self.peek() == Some(0xff) {
                        self.pos += 1;
                        break;
                    }
                    if self.byte()? >> 5 != 2 {
                        return Err("CBOR: mixed indefinite byte-string chunks".to_string());
                    }
                    let chunk_info = self.bytes[self.pos - 1] & 0x1f;
                    let len = self
                        .argument(chunk_info)?
                        .ok_or_else(|| "CBOR: nested indefinite byte string".to_string())?;
                    data.extend_from_slice(
                        self.take(usize::try_from(len).map_err(|_| "CBOR: length overflow")?)?,
                    );
                }
                return Ok(json!({"$bytes": BASE64.encode(data)}));
            }
        };
        Ok(json!({"$bytes": BASE64.encode(data)}))
    }

    fn text_string(&mut self, info: u8) -> Result<Value, String> {
        let data = match self.argument(info)? {
            Some(len) => self.take(usize::try_from(len).map_err(|_| "CBOR: length overflow")?)?,
            None => {
                let mut data = Vec::new();
                loop {
                    if self.peek() == Some(0xff) {
                        self.pos += 1;
                        break;
                    }
                    let chunk = self.byte()?;
                    if chunk >> 5 != 3 {
                        return Err("CBOR: mixed indefinite text-string chunks".to_string());
                    }
                    let len = self
                        .argument(chunk & 0x1f)?
                        .ok_or_else(|| "CBOR: nested indefinite text string".to_string())?;
                    data.extend_from_slice(
                        self.take(usize::try_from(len).map_err(|_| "CBOR: length overflow")?)?,
                    );
                }
                return String::from_utf8(data)
                    .map(Value::String)
                    .map_err(|error| format!("CBOR: invalid UTF-8: {error}"));
            }
        };
        String::from_utf8(data.to_vec())
            .map(Value::String)
            .map_err(|error| format!("CBOR: invalid UTF-8: {error}"))
    }

    fn array(&mut self, info: u8, depth: usize) -> Result<Value, String> {
        let mut values = Vec::new();
        match self.argument(info)? {
            Some(len) => {
                if len > self.remaining() as u64 {
                    return Err("CBOR: array length exceeds remaining input".to_string());
                }
                for _ in 0..len {
                    values.push(self.value(depth)?);
                }
            }
            None => {
                while self.peek() != Some(0xff) {
                    values.push(self.value(depth)?);
                }
                self.pos += 1;
            }
        }
        Ok(Value::Array(values))
    }

    fn map(&mut self, info: u8, depth: usize) -> Result<Value, String> {
        let mut entries = Vec::new();
        let read_entry =
            |reader: &mut Self, entries: &mut Vec<(Value, Value)>| -> Result<(), String> {
                let key = reader.value(depth)?;
                let value = reader.value(depth)?;
                entries.push((key, value));
                Ok(())
            };
        match self.argument(info)? {
            Some(len) => {
                if len > (self.remaining() / 2) as u64 {
                    return Err("CBOR: map length exceeds remaining input".to_string());
                }
                for _ in 0..len {
                    read_entry(self, &mut entries)?;
                }
            }
            None => {
                while self.peek() != Some(0xff) {
                    read_entry(self, &mut entries)?;
                }
                self.pos += 1;
            }
        }
        Ok(map_to_value(entries))
    }

    fn simple(&mut self, info: u8) -> Result<Value, String> {
        match info {
            20 => Ok(Value::Bool(false)),
            21 => Ok(Value::Bool(true)),
            22 | 23 => Ok(Value::Null),
            24 => Ok(json!({"$simple": self.byte()?})),
            25 => {
                let bits = u16::from_be_bytes(self.take_array::<2>()?);
                Ok(float_to_json(f64::from(f16_to_f32(bits))))
            }
            26 => {
                let value = f32::from_be_bytes(self.take_array::<4>()?) as f64;
                Ok(float_to_json(value))
            }
            27 => {
                let value = f64::from_be_bytes(self.take_array::<8>()?);
                Ok(float_to_json(value))
            }
            _ => Err(format!("CBOR: unsupported simple value {info}")),
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }
}

fn f16_to_f32(bits: u16) -> f32 {
    let sign = if bits & 0x8000 == 0 { 1.0 } else { -1.0 };
    let exponent = (bits >> 10) & 0x1f;
    let fraction = bits & 0x03ff;
    match exponent {
        0 => sign * (fraction as f32) * 2f32.powi(-24),
        31 if fraction == 0 => sign * f32::INFINITY,
        31 => f32::NAN,
        _ => sign * (1.0 + fraction as f32 / 1024.0) * 2f32.powi(i32::from(exponent) - 15),
    }
}

/// Decode a MessagePack document into a JSON value.
pub fn parse_messagepack(bytes: &[u8]) -> Result<Value, String> {
    let mut reader = MsgPackReader { bytes, pos: 0 };
    let mut values = Vec::new();
    while !reader.is_empty() {
        values.push(reader.value(0)?);
    }
    match values.len() {
        0 => Err("MessagePack input is empty".to_string()),
        1 => Ok(values.remove(0)),
        _ => Ok(json!({ "$sequence": values })),
    }
}

struct MsgPackReader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl MsgPackReader<'_> {
    fn is_empty(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    fn take(&mut self, len: usize) -> Result<&[u8], String> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| "MessagePack: length overflow".to_string())?;
        let slice = self
            .bytes
            .get(self.pos..end)
            .ok_or_else(|| "MessagePack: truncated payload".to_string())?;
        self.pos = end;
        Ok(slice)
    }

    fn take_array<const N: usize>(&mut self) -> Result<[u8; N], String> {
        self.take(N)?
            .try_into()
            .map_err(|_| "MessagePack: truncated fixed-width field".to_string())
    }

    fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.pos)
    }

    fn byte(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }

    fn value(&mut self, depth: usize) -> Result<Value, String> {
        if depth > MAX_NESTING {
            return Err(format!("MessagePack: nesting exceeds {MAX_NESTING} levels"));
        }
        let marker = self.byte()?;
        match marker {
            0x00..=0x7f => Ok(Value::Number(Number::from(marker))),
            0x80..=0x8f => self.map(usize::from(marker & 0x0f), depth + 1),
            0x90..=0x9f => self.array(usize::from(marker & 0x0f), depth + 1),
            0xa0..=0xbf => self.string(usize::from(marker & 0x1f)),
            0xc0 => Ok(Value::Null),
            0xc2 => Ok(Value::Bool(false)),
            0xc3 => Ok(Value::Bool(true)),
            0xc4 => {
                let len = usize::from(self.byte()?);
                self.binary(len)
            }
            0xc5 => {
                let len = usize::from(u16::from_be_bytes(self.take_array::<2>()?));
                self.binary(len)
            }
            0xc6 => {
                let len = usize::try_from(u32::from_be_bytes(self.take_array::<4>()?))
                    .map_err(|_| "MessagePack: length overflow")?;
                self.binary(len)
            }
            0xc7 => {
                let len = usize::from(self.byte()?);
                self.extension(len)
            }
            0xc8 => {
                let len = usize::from(u16::from_be_bytes(self.take_array::<2>()?));
                self.extension(len)
            }
            0xc9 => {
                let len = usize::try_from(u32::from_be_bytes(self.take_array::<4>()?))
                    .map_err(|_| "MessagePack: length overflow")?;
                self.extension(len)
            }
            0xca => Ok(float32(f32::from_be_bytes(self.take_array::<4>()?))),
            0xcb => Ok(float64(f64::from_be_bytes(self.take_array::<8>()?))),
            0xcc => Ok(Value::Number(Number::from(self.byte()?))),
            0xcd => Ok(Value::Number(Number::from(u16::from_be_bytes(
                self.take_array::<2>()?,
            )))),
            0xce => Ok(Value::Number(Number::from(u32::from_be_bytes(
                self.take_array::<4>()?,
            )))),
            0xcf => Ok(Value::Number(Number::from(u64::from_be_bytes(
                self.take_array::<8>()?,
            )))),
            0xd0 => Ok(Value::Number(Number::from(i64::from(i8::from_be_bytes(
                self.take_array::<1>()?,
            ))))),
            0xd1 => Ok(Value::Number(Number::from(i64::from(i16::from_be_bytes(
                self.take_array::<2>()?,
            ))))),
            0xd2 => Ok(Value::Number(Number::from(i64::from(i32::from_be_bytes(
                self.take_array::<4>()?,
            ))))),
            0xd3 => Ok(Value::Number(Number::from(i64::from_be_bytes(
                self.take_array::<8>()?,
            )))),
            0xd4..=0xd8 => {
                let len = 1usize << (marker - 0xd4);
                self.extension(len)
            }
            0xd9 => {
                let len = usize::from(self.byte()?);
                self.string(len)
            }
            0xda => {
                let len = usize::from(u16::from_be_bytes(self.take_array::<2>()?));
                self.string(len)
            }
            0xdb => {
                let len = usize::try_from(u32::from_be_bytes(self.take_array::<4>()?))
                    .map_err(|_| "MessagePack: length overflow")?;
                self.string(len)
            }
            0xdc => {
                let len = usize::from(u16::from_be_bytes(self.take_array::<2>()?));
                self.array(len, depth + 1)
            }
            0xdd => {
                let len = usize::try_from(u32::from_be_bytes(self.take_array::<4>()?))
                    .map_err(|_| "MessagePack: length overflow")?;
                self.array(len, depth + 1)
            }
            0xde => {
                let len = usize::from(u16::from_be_bytes(self.take_array::<2>()?));
                self.map(len, depth + 1)
            }
            0xdf => {
                let len = usize::try_from(u32::from_be_bytes(self.take_array::<4>()?))
                    .map_err(|_| "MessagePack: length overflow")?;
                self.map(len, depth + 1)
            }
            0xe0..=0xff => Ok(Value::Number(Number::from(i64::from(marker as i8)))),
            _ => Err(format!("MessagePack: unsupported marker 0x{marker:02x}")),
        }
    }

    fn string(&mut self, len: usize) -> Result<Value, String> {
        let data = self.take(len)?;
        String::from_utf8(data.to_vec())
            .map(Value::String)
            .map_err(|error| format!("MessagePack: invalid UTF-8: {error}"))
    }

    fn binary(&mut self, len: usize) -> Result<Value, String> {
        Ok(json!({"$bytes": BASE64.encode(self.take(len)?)}))
    }

    fn extension(&mut self, len: usize) -> Result<Value, String> {
        let kind = i8::from_be_bytes(self.take_array::<1>()?);
        let data = self.take(len)?;
        Ok(json!({"$ext": kind, "data": BASE64.encode(data)}))
    }

    fn array(&mut self, len: usize, depth: usize) -> Result<Value, String> {
        if len > self.remaining() {
            return Err("MessagePack: array length exceeds remaining input".to_string());
        }
        let mut values = Vec::with_capacity(len.min(1024));
        for _ in 0..len {
            values.push(self.value(depth)?);
        }
        Ok(Value::Array(values))
    }

    fn map(&mut self, len: usize, depth: usize) -> Result<Value, String> {
        if len > self.remaining() / 2 {
            return Err("MessagePack: map length exceeds remaining input".to_string());
        }
        let mut entries = Vec::with_capacity(len.min(1024));
        for _ in 0..len {
            let key = self.value(depth)?;
            let value = self.value(depth)?;
            entries.push((key, value));
        }
        Ok(map_to_value(entries))
    }
}

fn map_key(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        Value::Bool(value) => value.to_string(),
        Value::Null => "null".to_string(),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

/// Convert decoded map entries into a JSON object without losing distinct keys
/// that happen to share a string rendering (for example integer `1` and string
/// `"1"`). Text keys keep their spelling; non-text keys keep their legacy
/// rendering unless that would collide, in which case a deterministic
/// `$key:<json>` key is used. Entries are emitted in sorted key order so map
/// comparison does not depend on wire ordering.
fn map_to_value(entries: Vec<(Value, Value)>) -> Value {
    let mut text_entries: BTreeMap<String, Value> = BTreeMap::new();
    let mut other_entries: BTreeMap<String, (String, Value)> = BTreeMap::new();
    for (key, value) in entries {
        match key {
            Value::String(text) => {
                text_entries.insert(text, value);
            }
            other => {
                let identity = serde_json::to_string(&other).unwrap_or_default();
                let rendered = map_key(&other);
                other_entries.insert(identity, (rendered, value));
            }
        }
    }
    let mut used: BTreeSet<String> = text_entries.keys().cloned().collect();
    let mut map: BTreeMap<String, Value> = text_entries.into_iter().collect();
    for (identity, (rendered, value)) in other_entries {
        let mut key = rendered;
        if used.contains(&key) {
            let base = format!("$key:{identity}");
            key = base.clone();
            let mut suffix = 2usize;
            while used.contains(&key) {
                key = format!("{base}#{suffix}");
                suffix += 1;
            }
        }
        used.insert(key.clone());
        map.insert(key, value);
    }
    Value::Object(map.into_iter().collect())
}

fn float_to_json(value: f64) -> Value {
    if let Some(number) = Number::from_f64(value) {
        Value::Number(number)
    } else if value.is_nan() {
        json!({"$float": "nan"})
    } else if value.is_sign_negative() {
        json!({"$float": "-inf"})
    } else {
        json!({"$float": "inf"})
    }
}

fn float32(value: f32) -> Value {
    float_to_json(f64::from(value))
}

fn float64(value: f64) -> Value {
    float_to_json(value)
}

/// Decode protobuf wire data without a schema.
///
/// Field numbers are exposed as `field_N`; nested length-delimited messages are
/// recursively decoded when they look like protobuf data, otherwise printable
/// payloads become strings and binary payloads become base64 objects.
pub fn parse_protobuf(bytes: &[u8]) -> Result<Value, String> {
    let mut reader = ProtoReader { bytes, pos: 0 };
    let fields = reader.fields(None, 0)?;
    if reader.pos != bytes.len() {
        return Err("protobuf: trailing bytes".to_string());
    }
    Ok(Value::Object(fields))
}

struct ProtoReader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

const MAX_PROTOBUF_FIELD_NUMBER: u64 = (1 << 29) - 1;

impl ProtoReader<'_> {
    fn varint(&mut self) -> Result<u64, String> {
        let mut value = 0u64;
        for index in 0..10u32 {
            let byte = *self
                .bytes
                .get(self.pos)
                .ok_or_else(|| "protobuf: truncated varint".to_string())?;
            self.pos += 1;
            if index == 9 {
                if byte & 0x80 != 0 {
                    return Err("protobuf: varint too long".to_string());
                }
                if byte > 1 {
                    return Err("protobuf: varint overflow".to_string());
                }
            }
            value |= u64::from(byte & 0x7f) << (index * 7);
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err("protobuf: varint too long".to_string())
    }

    fn take(&mut self, len: usize) -> Result<&[u8], String> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| "protobuf: length overflow".to_string())?;
        let slice = self
            .bytes
            .get(self.pos..end)
            .ok_or_else(|| "protobuf: truncated field".to_string())?;
        self.pos = end;
        Ok(slice)
    }

    fn fields(
        &mut self,
        end_group: Option<u64>,
        depth: usize,
    ) -> Result<Map<String, Value>, String> {
        if depth > MAX_NESTING {
            return Err(format!("protobuf: nesting exceeds {MAX_NESTING} levels"));
        }
        let mut map = Map::new();
        while self.pos < self.bytes.len() {
            let key = self.varint()?;
            let field = key >> 3;
            let wire = (key & 7) as u8;
            if field == 0 {
                return Err("protobuf: field number 0".to_string());
            }
            if field > MAX_PROTOBUF_FIELD_NUMBER {
                return Err(format!(
                    "protobuf: field number {field} exceeds {MAX_PROTOBUF_FIELD_NUMBER}"
                ));
            }
            if wire == 4 {
                return match end_group {
                    Some(expected) if expected == field => Ok(map),
                    Some(expected) => Err(format!(
                        "protobuf: end group {field} does not match {expected}"
                    )),
                    None => Err("protobuf: unexpected end group".to_string()),
                };
            }
            let value = match wire {
                0 => Value::Number(Number::from(self.varint()?)),
                1 => {
                    let bytes = self.take(8)?;
                    Value::String(format!("0x{}", hex(bytes)))
                }
                2 => {
                    let len = usize::try_from(self.varint()?)
                        .map_err(|_| "protobuf: length overflow".to_string())?;
                    self.length_delimited(len, depth + 1)?
                }
                3 => {
                    let nested = self.fields(Some(field), depth + 1)?;
                    Value::Object(nested)
                }
                5 => {
                    let bytes = self.take(4)?;
                    Value::String(format!("0x{}", hex(bytes)))
                }
                other => return Err(format!("protobuf: unsupported wire type {other}")),
            };
            insert_field(&mut map, format!("field_{field}"), value);
        }
        if end_group.is_some() {
            Err("protobuf: unterminated group".to_string())
        } else {
            Ok(map)
        }
    }

    fn length_delimited(&mut self, len: usize, depth: usize) -> Result<Value, String> {
        let data = self.take(len)?;
        if let Ok(text) = std::str::from_utf8(data)
            && is_printable(text)
        {
            return Ok(Value::String(text.to_string()));
        }
        if len > 0 && depth <= MAX_NESTING {
            let mut nested = ProtoReader {
                bytes: data,
                pos: 0,
            };
            if let Ok(fields) = nested.fields(None, depth)
                && nested.pos == data.len()
                && !fields.is_empty()
            {
                return Ok(Value::Object(fields));
            }
        }
        Ok(json!({"$bytes": BASE64.encode(data)}))
    }
}

fn insert_field(map: &mut Map<String, Value>, name: String, value: Value) {
    match map.remove(&name) {
        None => {
            map.insert(name, value);
        }
        Some(Value::Array(mut values)) => {
            values.push(value);
            map.insert(name, Value::Array(values));
        }
        Some(existing) => {
            map.insert(name, Value::Array(vec![existing, value]));
        }
    }
}

fn is_printable(text: &str) -> bool {
    !text.is_empty()
        && text
            .chars()
            .all(|ch| !ch.is_control() || matches!(ch, '\n' | '\r' | '\t'))
}

fn hex(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(output, "{byte:02x}");
    }
    output
}

#[cfg(test)]
#[path = "../../tests/unit/diff/serialization.rs"]
mod tests;
