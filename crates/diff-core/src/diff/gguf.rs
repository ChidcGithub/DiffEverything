//! Parser for GGUF (GPT-Generated Unified Format) model files.

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt::Write as _;

const MAX_ENTRIES: u64 = 1_000_000;
const MAX_ARRAY_ITEMS: u64 = 1_000_000;
const MAX_DECODED_VALUES: usize = 10_000_000;
const MAX_TENSOR_DIMS: u32 = 8;
const MAX_ARRAY_DEPTH: usize = 32;
const MIN_METADATA_ENTRY_BYTES: u64 = 13;
const MIN_TENSOR_INFO_BYTES: u64 = 24;

/// Parse a GGUF file into a JSON summary with typed metadata and tensor hashes.
pub fn parse_gguf(bytes: &[u8]) -> Result<Value, String> {
    if bytes.len() < 4 || bytes.get(..4) != Some(b"GGUF".as_slice()) {
        return Err("not a GGUF file: bad magic".to_string());
    }

    let mut parser = GgufParser {
        cursor: Cursor { bytes, pos: 4 },
        values_decoded: 0,
    };

    let version = parser.cursor.read_u32()?;
    if !matches!(version, 2 | 3) {
        return Err(format!(
            "unsupported GGUF version {version} (supported: 2, 3)"
        ));
    }
    let tensor_count = parser.cursor.read_u64()?;
    let metadata_count = parser.cursor.read_u64()?;

    if tensor_count > MAX_ENTRIES {
        return Err(format!(
            "GGUF tensor count {tensor_count} exceeds limit of {MAX_ENTRIES}"
        ));
    }
    if metadata_count > MAX_ENTRIES {
        return Err(format!(
            "GGUF metadata count {metadata_count} exceeds limit of {MAX_ENTRIES}"
        ));
    }
    let remaining = parser.cursor.remaining() as u64;
    if metadata_count
        .checked_mul(MIN_METADATA_ENTRY_BYTES)
        .is_none_or(|needed| needed > remaining)
    {
        return Err(format!(
            "truncated GGUF metadata: {metadata_count} entries cannot fit in {remaining} remaining bytes"
        ));
    }
    if tensor_count
        .checked_mul(MIN_TENSOR_INFO_BYTES)
        .is_none_or(|needed| needed > remaining)
    {
        return Err(format!(
            "truncated GGUF tensor info: {tensor_count} entries cannot fit in {remaining} remaining bytes"
        ));
    }

    let metadata_count_usize = usize::try_from(metadata_count)
        .map_err(|_| "GGUF metadata count exceeds addressable memory".to_string())?;
    let tensor_count_usize = usize::try_from(tensor_count)
        .map_err(|_| "GGUF tensor count exceeds addressable memory".to_string())?;

    let mut metadata: BTreeMap<String, Value> = BTreeMap::new();
    for _ in 0..metadata_count_usize {
        let key = parser.cursor.read_string()?;
        if key.is_empty() {
            return Err("empty GGUF metadata key".to_string());
        }
        let value_type = parser.cursor.read_u32()?;
        let value = parser.parse_value(value_type, 0)?;
        if metadata.insert(key.clone(), value).is_some() {
            return Err(format!("duplicate GGUF metadata key '{key}'"));
        }
    }

    let mut tensor_infos = Vec::with_capacity(tensor_count_usize.min(4096));
    for _ in 0..tensor_count_usize {
        let name = parser.cursor.read_string()?;
        if name.is_empty() {
            return Err("empty GGUF tensor name".to_string());
        }
        let n_dimensions = parser.cursor.read_u32()?;
        if n_dimensions > MAX_TENSOR_DIMS {
            return Err(format!(
                "GGUF tensor '{name}' has {n_dimensions} dimensions (max {MAX_TENSOR_DIMS})"
            ));
        }
        let mut dimensions = Vec::with_capacity(n_dimensions as usize);
        for _ in 0..n_dimensions {
            dimensions.push(parser.cursor.read_u64()?);
        }
        let tensor_type = parser.cursor.read_u32()?;
        let offset = parser.cursor.read_u64()?;
        tensor_infos.push(TensorInfo {
            name,
            dimensions,
            tensor_type,
            offset,
        });
    }

    let alignment = match metadata.get("general.alignment") {
        Some(value) => {
            let Some(alignment) = value.as_u64() else {
                return Err(
                    "GGUF metadata 'general.alignment' must be an unsigned integer".to_string(),
                );
            };
            alignment
        }
        None => 32,
    };
    if alignment == 0 {
        return Err("GGUF 'general.alignment' must be greater than zero".to_string());
    }
    if alignment > (1u64 << 30) {
        return Err(format!(
            "GGUF alignment {alignment} exceeds maximum supported alignment"
        ));
    }

    let info_end = u64::try_from(parser.cursor.pos)
        .map_err(|_| "GGUF header offset exceeds u64".to_string())?;
    let aligned_data_start = align_up(info_end, alignment)?;
    let data_start = usize::try_from(aligned_data_start)
        .map_err(|_| "GGUF aligned data offset exceeds addressable memory".to_string())?;
    let data_start = if data_start > bytes.len() {
        if tensor_count == 0 {
            bytes.len()
        } else {
            return Err(format!(
                "truncated GGUF alignment padding: tensor data starts at {data_start}, file has {} bytes",
                bytes.len()
            ));
        }
    } else {
        data_start
    };
    let data = &bytes[data_start..];
    let data_len =
        u64::try_from(data.len()).map_err(|_| "GGUF data section exceeds u64".to_string())?;

    let mut previous_offset: Option<u64> = None;
    for info in &tensor_infos {
        if let Some(previous) = previous_offset
            && info.offset <= previous
        {
            return Err(format!(
                "GGUF tensor '{}' offset {} is not strictly greater than previous offset {previous}",
                info.name, info.offset
            ));
        }
        if info.offset % alignment != 0 {
            return Err(format!(
                "GGUF tensor '{}' offset {} is not aligned to {alignment}",
                info.name, info.offset
            ));
        }
        if info.offset > data_len {
            return Err(format!(
                "GGUF tensor '{}' offset {} exceeds data section of {data_len} bytes",
                info.name, info.offset
            ));
        }
        previous_offset = Some(info.offset);
    }

    let mut tensors = Vec::with_capacity(tensor_infos.len());
    for (index, info) in tensor_infos.iter().enumerate() {
        let start_u64 = info.offset;
        let end_u64 = tensor_infos
            .get(index + 1)
            .map(|next| next.offset)
            .unwrap_or(data_len);
        let start = usize::try_from(start_u64)
            .map_err(|_| format!("GGUF tensor '{}' offset too large", info.name))?;
        let end = usize::try_from(end_u64)
            .map_err(|_| format!("GGUF tensor '{}' end offset too large", info.name))?;
        let region = data.get(start..end).ok_or_else(|| {
            format!(
                "GGUF tensor '{}' data range {start_u64}..{end_u64} is out of bounds",
                info.name
            )
        })?;
        let dimensions: Vec<Value> = info
            .dimensions
            .iter()
            .map(|&dim| Value::from(dim))
            .collect();
        let mut tensor = Map::new();
        tensor.insert("name".to_string(), Value::String(info.name.clone()));
        tensor.insert("dimensions".to_string(), Value::Array(dimensions));
        tensor.insert("type".to_string(), Value::from(info.tensor_type));
        tensor.insert("offset".to_string(), Value::from(info.offset));
        tensor.insert("data_bytes".to_string(), Value::from(end_u64 - start_u64));
        tensor.insert("data_sha256".to_string(), Value::String(hex_digest(region)));
        tensors.push(Value::Object(tensor));
    }

    let mut metadata_json = Map::new();
    for (key, value) in metadata {
        metadata_json.insert(key, value);
    }

    let mut out = Map::new();
    out.insert("format".to_string(), Value::String("gguf".to_string()));
    out.insert("version".to_string(), Value::from(version));
    out.insert("tensor_count".to_string(), Value::from(tensor_count));
    out.insert("metadata_count".to_string(), Value::from(metadata_count));
    out.insert("alignment".to_string(), Value::from(alignment));
    out.insert("metadata".to_string(), Value::Object(metadata_json));
    out.insert("tensors".to_string(), Value::Array(tensors));
    Ok(Value::Object(out))
}

struct TensorInfo {
    name: String,
    dimensions: Vec<u64>,
    tensor_type: u32,
    offset: u64,
}

fn align_up(value: u64, alignment: u64) -> Result<u64, String> {
    let remainder = value % alignment;
    if remainder == 0 {
        Ok(value)
    } else {
        value
            .checked_add(alignment - remainder)
            .ok_or_else(|| "GGUF alignment offset overflow".to_string())
    }
}

fn hex_digest(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

struct Cursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.pos)
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], String> {
        let end = self
            .pos
            .checked_add(len)
            .filter(|&end| end <= self.bytes.len())
            .ok_or_else(|| {
                format!(
                    "truncated GGUF data at offset {}: need {len} bytes, {} remain",
                    self.pos,
                    self.remaining()
                )
            })?;
        let slice = &self.bytes[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn read_u8(&mut self) -> Result<u8, String> {
        self.take(1)?
            .first()
            .copied()
            .ok_or_else(|| "truncated GGUF byte".to_string())
    }

    fn read_i8(&mut self) -> Result<i8, String> {
        Ok(self.read_u8()? as i8)
    }

    fn read_u16(&mut self) -> Result<u16, String> {
        let bytes: [u8; 2] = self
            .take(2)?
            .try_into()
            .map_err(|_| "truncated GGUF u16".to_string())?;
        Ok(u16::from_le_bytes(bytes))
    }

    fn read_i16(&mut self) -> Result<i16, String> {
        let bytes: [u8; 2] = self
            .take(2)?
            .try_into()
            .map_err(|_| "truncated GGUF i16".to_string())?;
        Ok(i16::from_le_bytes(bytes))
    }

    fn read_u32(&mut self) -> Result<u32, String> {
        let bytes: [u8; 4] = self
            .take(4)?
            .try_into()
            .map_err(|_| "truncated GGUF u32".to_string())?;
        Ok(u32::from_le_bytes(bytes))
    }

    fn read_i32(&mut self) -> Result<i32, String> {
        let bytes: [u8; 4] = self
            .take(4)?
            .try_into()
            .map_err(|_| "truncated GGUF i32".to_string())?;
        Ok(i32::from_le_bytes(bytes))
    }

    fn read_u64(&mut self) -> Result<u64, String> {
        let bytes: [u8; 8] = self
            .take(8)?
            .try_into()
            .map_err(|_| "truncated GGUF u64".to_string())?;
        Ok(u64::from_le_bytes(bytes))
    }

    fn read_i64(&mut self) -> Result<i64, String> {
        let bytes: [u8; 8] = self
            .take(8)?
            .try_into()
            .map_err(|_| "truncated GGUF i64".to_string())?;
        Ok(i64::from_le_bytes(bytes))
    }

    fn read_f32(&mut self) -> Result<f32, String> {
        let bytes: [u8; 4] = self
            .take(4)?
            .try_into()
            .map_err(|_| "truncated GGUF f32".to_string())?;
        Ok(f32::from_le_bytes(bytes))
    }

    fn read_f64(&mut self) -> Result<f64, String> {
        let bytes: [u8; 8] = self
            .take(8)?
            .try_into()
            .map_err(|_| "truncated GGUF f64".to_string())?;
        Ok(f64::from_le_bytes(bytes))
    }

    fn read_string(&mut self) -> Result<String, String> {
        let len = self.read_u64()?;
        let len = usize::try_from(len)
            .map_err(|_| format!("GGUF string length {len} exceeds addressable memory"))?;
        if len > self.remaining() {
            return Err(format!(
                "truncated GGUF string: declared {len} bytes, {} remain",
                self.remaining()
            ));
        }
        let bytes = self.take(len)?;
        let text =
            std::str::from_utf8(bytes).map_err(|_| "GGUF string is not valid UTF-8".to_string())?;
        Ok(text.to_string())
    }
}

fn validate_value_type(value_type: u32) -> Result<(), String> {
    if value_type <= 12 {
        Ok(())
    } else {
        Err(format!("unknown GGUF metadata value type {value_type}"))
    }
}

fn min_value_size(value_type: u32) -> u64 {
    match value_type {
        0 | 1 | 7 => 1,
        2 | 3 => 2,
        4..=6 => 4,
        8 | 10 | 11 | 12 => 8,
        9 => 12,
        _ => 1,
    }
}

fn float32_value(value: f32) -> Value {
    float64_value(f64::from(value))
}

fn float64_value(value: f64) -> Value {
    if let Some(number) = serde_json::Number::from_f64(value) {
        Value::Number(number)
    } else if value.is_nan() {
        Value::String("NaN".to_string())
    } else if value.is_sign_positive() {
        Value::String("Infinity".to_string())
    } else {
        Value::String("-Infinity".to_string())
    }
}

struct GgufParser<'a> {
    cursor: Cursor<'a>,
    values_decoded: usize,
}

impl GgufParser<'_> {
    fn parse_value(&mut self, value_type: u32, depth: usize) -> Result<Value, String> {
        if depth > MAX_ARRAY_DEPTH {
            return Err("GGUF metadata array nesting is too deep".to_string());
        }
        validate_value_type(value_type)?;
        self.values_decoded = self
            .values_decoded
            .checked_add(1)
            .ok_or_else(|| "GGUF metadata value count overflow".to_string())?;
        if self.values_decoded > MAX_DECODED_VALUES {
            return Err(format!(
                "GGUF metadata contains more than {MAX_DECODED_VALUES} values"
            ));
        }

        match value_type {
            0 => Ok(Value::from(self.cursor.read_u8()?)),
            1 => Ok(Value::from(self.cursor.read_i8()?)),
            2 => Ok(Value::from(self.cursor.read_u16()?)),
            3 => Ok(Value::from(self.cursor.read_i16()?)),
            4 => Ok(Value::from(self.cursor.read_u32()?)),
            5 => Ok(Value::from(self.cursor.read_i32()?)),
            6 => Ok(float32_value(self.cursor.read_f32()?)),
            7 => match self.cursor.read_u8()? {
                0 => Ok(Value::Bool(false)),
                1 => Ok(Value::Bool(true)),
                other => Err(format!("invalid GGUF boolean value {other}")),
            },
            8 => Ok(Value::String(self.cursor.read_string()?)),
            9 => {
                let element_type = self.cursor.read_u32()?;
                validate_value_type(element_type)?;
                let count = self.cursor.read_u64()?;
                if count > MAX_ARRAY_ITEMS {
                    return Err(format!(
                        "GGUF array count {count} exceeds limit of {MAX_ARRAY_ITEMS}"
                    ));
                }
                let needed = count
                    .checked_mul(min_value_size(element_type))
                    .ok_or_else(|| "GGUF array byte size overflows".to_string())?;
                let remaining = self.cursor.remaining() as u64;
                if needed > remaining {
                    return Err(format!(
                        "truncated GGUF array: {count} elements need at least {needed} bytes, {remaining} remain"
                    ));
                }
                let count_usize = usize::try_from(count)
                    .map_err(|_| "GGUF array count exceeds addressable memory".to_string())?;
                let mut items = Vec::with_capacity(count_usize.min(4096));
                for _ in 0..count_usize {
                    items.push(self.parse_value(element_type, depth + 1)?);
                }
                Ok(Value::Array(items))
            }
            10 => Ok(Value::from(self.cursor.read_u64()?)),
            11 => Ok(Value::from(self.cursor.read_i64()?)),
            12 => Ok(float64_value(self.cursor.read_f64()?)),
            other => Err(format!("unknown GGUF metadata value type {other}")),
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/diff/gguf.rs"]
mod tests;
