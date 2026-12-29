//! Bounded, panic-safe MATLAB `.mat` parser.
//!
//! Detects Level 4 (headerless matrix stream), Level 5 (MATLAB 5.0 header)
//! and Level 7.3 (512-byte MATLAB user block followed by HDF5). Parses Level 5
//! miMATRIX/miCOMPRESSED elements with bounded zlib decompression and
//! recursion, numeric/logical/char/struct/cell/sparse class data, and bounded
//! digest/statistics summaries for large arrays. Level 7.3 reuses the existing
//! HDF5 metadata parser without changing HDF5 handling.

use crate::diff::hdf5::{HDF5_SIGNATURE, parse_hdf5};
use crate::diff::tensor_stats::{Endian, ScalarType, summarize_raw};
use flate2::read::ZlibDecoder;
use serde_json::{Map, Number, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::Read as _;

const MI_INT8: u32 = 1;
const MI_UINT8: u32 = 2;
const MI_INT16: u32 = 3;
const MI_UINT16: u32 = 4;
const MI_INT32: u32 = 5;
const MI_UINT32: u32 = 6;
const MI_SINGLE: u32 = 7;
const MI_DOUBLE: u32 = 9;
const MI_INT64: u32 = 12;
const MI_UINT64: u32 = 13;
const MI_MATRIX: u32 = 14;
const MI_COMPRESSED: u32 = 15;
const MI_UTF8: u32 = 16;
const MI_UTF16: u32 = 17;
const MI_UTF32: u32 = 18;

const MX_CELL_CLASS: u32 = 1;
const MX_STRUCT_CLASS: u32 = 2;
const MX_OBJECT_CLASS: u32 = 3;
const MX_CHAR_CLASS: u32 = 4;
const MX_SPARSE_CLASS: u32 = 5;
const MX_DOUBLE_CLASS: u32 = 6;
const MX_SINGLE_CLASS: u32 = 7;
const MX_INT8_CLASS: u32 = 8;
const MX_UINT8_CLASS: u32 = 9;
const MX_INT16_CLASS: u32 = 10;
const MX_UINT16_CLASS: u32 = 11;
const MX_INT32_CLASS: u32 = 12;
const MX_UINT32_CLASS: u32 = 13;
const MX_INT64_CLASS: u32 = 14;
const MX_UINT64_CLASS: u32 = 15;

const MAX_RECURSION_DEPTH: usize = 32;
const MAX_DECOMPRESSED_BYTES: usize = 64 * 1024 * 1024;
const MAX_MATRICES: usize = 50_000;
const MAX_CONTAINER_ITEMS: usize = 4096;
const MAX_TOTAL_CONTAINER_ITEMS: usize = 100_000;
const MAX_INLINE_ELEMENTS: usize = 256;
const MAX_INLINE_TOTAL_VALUES: usize = 20_000;
const MAX_DIMS: usize = 32;
const MAX_FIELDS: usize = 256;
const MAX_FIELD_NAME_LEN: usize = 1024;
const MAX_STRING_CHARS: usize = 4096;
const MAX_VARIABLES: usize = 10_000;

#[derive(Clone, Copy)]
struct Tag {
    mdtype: u32,
    byte_count: usize,
    data_start: usize,
    next: usize,
}

struct Budget {
    matrices: usize,
    container_items: usize,
    decompressed_bytes: usize,
    inline_values: usize,
}

impl Budget {
    fn new() -> Self {
        Self {
            matrices: 0,
            container_items: 0,
            decompressed_bytes: 0,
            inline_values: 0,
        }
    }
}

fn hex_digest(bytes: &[u8]) -> String {
    hex_digest_chunks(&[bytes])
}

fn hex_digest_chunks(chunks: &[&[u8]]) -> String {
    let mut hasher = Sha256::new();
    for chunk in chunks {
        hasher.update(chunk);
    }
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn json_f64(value: f64) -> Value {
    if value.is_finite() {
        Number::from_f64(value)
            .map(Value::Number)
            .unwrap_or(Value::Null)
    } else if value.is_nan() {
        Value::String("NaN".to_string())
    } else if value.is_sign_negative() {
        Value::String("-Infinity".to_string())
    } else {
        Value::String("Infinity".to_string())
    }
}

fn read_u16(data: &[u8], pos: usize, endian: Endian) -> Result<u16, String> {
    let end = pos
        .checked_add(2)
        .ok_or_else(|| "MATLAB: offset overflow".to_string())?;
    let bytes = data
        .get(pos..end)
        .ok_or_else(|| "MATLAB: truncated 16-bit value".to_string())?;
    Ok(match endian {
        Endian::Little => u16::from_le_bytes([bytes[0], bytes[1]]),
        Endian::Big => u16::from_be_bytes([bytes[0], bytes[1]]),
    })
}

fn read_u32(data: &[u8], pos: usize, endian: Endian) -> Result<u32, String> {
    let end = pos
        .checked_add(4)
        .ok_or_else(|| "MATLAB: offset overflow".to_string())?;
    let bytes = data
        .get(pos..end)
        .ok_or_else(|| "MATLAB: truncated 32-bit value".to_string())?;
    Ok(match endian {
        Endian::Little => u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
        Endian::Big => u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
    })
}

fn read_u64(data: &[u8], pos: usize, endian: Endian) -> Result<u64, String> {
    let end = pos
        .checked_add(8)
        .ok_or_else(|| "MATLAB: offset overflow".to_string())?;
    let bytes = data
        .get(pos..end)
        .ok_or_else(|| "MATLAB: truncated 64-bit value".to_string())?;
    let mut array = [0u8; 8];
    array.copy_from_slice(bytes);
    Ok(match endian {
        Endian::Little => u64::from_le_bytes(array),
        Endian::Big => u64::from_be_bytes(array),
    })
}

fn read_i32(data: &[u8], pos: usize, endian: Endian) -> Result<i32, String> {
    Ok(read_u32(data, pos, endian)? as i32)
}

fn align8(value: usize) -> Option<usize> {
    value.checked_add(7).map(|lo| lo & !7usize)
}

fn read_tag(
    data: &[u8],
    pos: usize,
    end: usize,
    endian: Endian,
    allow_small: bool,
    padded: bool,
) -> Result<Tag, String> {
    if pos > end || end > data.len() {
        return Err("MATLAB: invalid tag bounds".to_string());
    }
    if end.saturating_sub(pos) < 8 {
        return Err(format!("MATLAB: truncated tag at offset {pos}"));
    }
    let word0 = read_u32(data, pos, endian)?;
    let upper = word0 >> 16;
    let lower = word0 & 0xFFFF;
    if allow_small && upper != 0 && upper <= 4 && lower != 0 {
        let data_start = pos
            .checked_add(4)
            .ok_or_else(|| "MATLAB: offset overflow".to_string())?;
        let byte_count = upper as usize;
        if data_start.saturating_add(byte_count) > pos + 8 {
            return Err("MATLAB: malformed small data element".to_string());
        }
        return Ok(Tag {
            mdtype: lower,
            byte_count,
            data_start,
            next: pos + 8,
        });
    }
    let raw_count = read_u32(data, pos + 4, endian)?;
    let byte_count = usize::try_from(raw_count)
        .map_err(|_| "MATLAB: data element length is too large".to_string())?;
    let data_start = pos
        .checked_add(8)
        .ok_or_else(|| "MATLAB: offset overflow".to_string())?;
    let raw_end = data_start
        .checked_add(byte_count)
        .filter(|raw_end| *raw_end <= end)
        .ok_or_else(|| "MATLAB: data element length exceeds bounds".to_string())?;
    let next = if padded {
        align8(byte_count)
            .and_then(|aligned| data_start.checked_add(aligned))
            .filter(|aligned_end| *aligned_end <= end)
            .unwrap_or(end)
    } else {
        raw_end
    };
    Ok(Tag {
        mdtype: word0,
        byte_count,
        data_start,
        next,
    })
}

fn tag_data<'a>(data: &'a [u8], tag: &Tag) -> Result<&'a [u8], String> {
    let end = tag
        .data_start
        .checked_add(tag.byte_count)
        .ok_or_else(|| "MATLAB: offset overflow".to_string())?;
    data.get(tag.data_start..end)
        .ok_or_else(|| "MATLAB: truncated data element".to_string())
}

fn mat_scalar_type(mdtype: u32) -> Option<ScalarType> {
    match mdtype {
        MI_INT8 => Some(ScalarType::I8),
        MI_UINT8 => Some(ScalarType::U8),
        MI_INT16 => Some(ScalarType::I16),
        MI_UINT16 => Some(ScalarType::U16),
        MI_INT32 => Some(ScalarType::I32),
        MI_UINT32 => Some(ScalarType::U32),
        MI_SINGLE => Some(ScalarType::F32),
        MI_DOUBLE => Some(ScalarType::F64),
        MI_INT64 => Some(ScalarType::I64),
        MI_UINT64 => Some(ScalarType::U64),
        _ => None,
    }
}

fn mat_mdtype_name(mdtype: u32) -> &'static str {
    match mdtype {
        MI_INT8 => "int8",
        MI_UINT8 => "uint8",
        MI_INT16 => "int16",
        MI_UINT16 => "uint16",
        MI_INT32 => "int32",
        MI_UINT32 => "uint32",
        MI_SINGLE => "single",
        MI_DOUBLE => "double",
        MI_INT64 => "int64",
        MI_UINT64 => "uint64",
        MI_UTF8 => "utf8",
        MI_UTF16 => "utf16",
        MI_UTF32 => "utf32",
        MI_MATRIX => "matrix",
        MI_COMPRESSED => "compressed",
        _ => "unknown",
    }
}

fn class_name(class_code: u32, logical: bool) -> String {
    if logical && matches!(class_code, MX_DOUBLE_CLASS..=MX_UINT64_CLASS) {
        return "logical".to_string();
    }
    match class_code {
        MX_CELL_CLASS => "cell",
        MX_STRUCT_CLASS => "struct",
        MX_OBJECT_CLASS => "object",
        MX_CHAR_CLASS => "char",
        MX_SPARSE_CLASS => "sparse",
        MX_DOUBLE_CLASS => "double",
        MX_SINGLE_CLASS => "single",
        MX_INT8_CLASS => "int8",
        MX_UINT8_CLASS => "uint8",
        MX_INT16_CLASS => "int16",
        MX_UINT16_CLASS => "uint16",
        MX_INT32_CLASS => "int32",
        MX_UINT32_CLASS => "uint32",
        MX_INT64_CLASS => "int64",
        MX_UINT64_CLASS => "uint64",
        _ => "unknown",
    }
    .to_string()
}

fn decode_scalar_json(
    bytes: &[u8],
    offset: usize,
    scalar: ScalarType,
    endian: Endian,
) -> Option<Value> {
    let width = scalar.bytes();
    let slice = bytes.get(offset..offset.checked_add(width)?)?;
    let value = match scalar {
        ScalarType::F64 => {
            let mut array = [0u8; 8];
            array.copy_from_slice(slice);
            let bits = match endian {
                Endian::Little => u64::from_le_bytes(array),
                Endian::Big => u64::from_be_bytes(array),
            };
            json_f64(f64::from_bits(bits))
        }
        ScalarType::F32 => {
            let bits = match endian {
                Endian::Little => u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]),
                Endian::Big => u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]),
            };
            json_f64(f64::from(f32::from_bits(bits)))
        }
        ScalarType::F16 | ScalarType::BF16 => return None,
        ScalarType::I64 => {
            let mut array = [0u8; 8];
            array.copy_from_slice(slice);
            let value = match endian {
                Endian::Little => i64::from_le_bytes(array),
                Endian::Big => i64::from_be_bytes(array),
            };
            Value::from(value)
        }
        ScalarType::U64 => {
            let mut array = [0u8; 8];
            array.copy_from_slice(slice);
            let value = match endian {
                Endian::Little => u64::from_le_bytes(array),
                Endian::Big => u64::from_be_bytes(array),
            };
            Value::from(value)
        }
        ScalarType::I32 => {
            let value = match endian {
                Endian::Little => i32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]),
                Endian::Big => i32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]),
            };
            Value::from(value)
        }
        ScalarType::U32 => {
            let value = match endian {
                Endian::Little => u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]),
                Endian::Big => u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]),
            };
            Value::from(value)
        }
        ScalarType::I16 => {
            let value = match endian {
                Endian::Little => i16::from_le_bytes([slice[0], slice[1]]),
                Endian::Big => i16::from_be_bytes([slice[0], slice[1]]),
            };
            Value::from(value)
        }
        ScalarType::U16 => {
            let value = match endian {
                Endian::Little => u16::from_le_bytes([slice[0], slice[1]]),
                Endian::Big => u16::from_be_bytes([slice[0], slice[1]]),
            };
            Value::from(value)
        }
        ScalarType::I8 => Value::from(slice[0] as i8),
        ScalarType::U8 => Value::from(slice[0]),
        ScalarType::Bool => Value::Bool(slice[0] != 0),
    };
    Some(value)
}

fn value_to_bool(value: &Value) -> bool {
    match value {
        Value::Bool(flag) => *flag,
        Value::Number(number) => {
            if let Some(value) = number.as_u64() {
                value != 0
            } else if let Some(value) = number.as_i64() {
                value != 0
            } else {
                number
                    .as_f64()
                    .is_some_and(|value| value != 0.0 && !value.is_nan())
            }
        }
        _ => false,
    }
}

fn decode_scalar_logical(
    bytes: &[u8],
    offset: usize,
    scalar: ScalarType,
    endian: Endian,
) -> Option<Value> {
    let value = decode_scalar_json(bytes, offset, scalar, endian)?;
    Some(Value::Bool(value_to_bool(&value)))
}

fn decode_char_bytes(raw: &[u8], mdtype: u32, endian: Endian) -> Result<(String, bool), String> {
    let mut output = String::new();
    let mut chars_written = 0usize;
    let mut truncated = false;
    match mdtype {
        MI_UTF8 | MI_UINT8 | MI_INT8 => {
            let max_bytes = MAX_STRING_CHARS.saturating_mul(4);
            if raw.len() > max_bytes {
                truncated = true;
            }
            let limited = raw.get(..raw.len().min(max_bytes)).unwrap_or(&[]);
            let decoded = String::from_utf8_lossy(limited);
            for ch in decoded.chars() {
                if chars_written >= MAX_STRING_CHARS {
                    truncated = true;
                    break;
                }
                if ch != '\0' {
                    output.push(ch);
                    chars_written += 1;
                }
            }
        }
        MI_UTF16 | MI_UINT16 => {
            let units_total = raw.len() / 2;
            let units_keep = units_total.min(MAX_STRING_CHARS.saturating_add(1));
            if units_total > units_keep {
                truncated = true;
            }
            let mut units = Vec::with_capacity(units_keep);
            for index in 0..units_keep {
                let offset = match index.checked_mul(2) {
                    Some(offset) => offset,
                    None => break,
                };
                if let Ok(unit) = read_u16(raw, offset, endian) {
                    units.push(unit);
                } else {
                    break;
                }
            }
            for ch in char::decode_utf16(units) {
                let ch = ch.unwrap_or(char::REPLACEMENT_CHARACTER);
                if chars_written >= MAX_STRING_CHARS {
                    truncated = true;
                    break;
                }
                if ch != '\0' {
                    output.push(ch);
                    chars_written += 1;
                }
            }
        }
        MI_UTF32 => {
            let units_total = raw.len() / 4;
            if units_total > MAX_STRING_CHARS {
                truncated = true;
            }
            for index in 0..units_total.min(MAX_STRING_CHARS) {
                let offset = index.saturating_mul(4);
                match read_u32(raw, offset, endian) {
                    Ok(code) => {
                        let ch = char::from_u32(code).unwrap_or(char::REPLACEMENT_CHARACTER);
                        if ch != '\0' && chars_written < MAX_STRING_CHARS {
                            output.push(ch);
                            chars_written = chars_written.saturating_add(1);
                        }
                    }
                    Err(_) => break,
                }
            }
            let _ = chars_written;
        }
        _ => {
            let limited = raw.get(..raw.len().min(MAX_STRING_CHARS)).unwrap_or(&[]);
            for byte in limited {
                if *byte != 0 {
                    output.push(char::from(*byte));
                }
            }
            if raw.len() > MAX_STRING_CHARS {
                truncated = true;
            }
        }
    }
    Ok((output, truncated))
}

fn bounded_decompress(compressed: &[u8], budget: &mut Budget) -> Result<Vec<u8>, String> {
    let remaining = MAX_DECOMPRESSED_BYTES.saturating_sub(budget.decompressed_bytes);
    if remaining == 0 {
        return Err(format!(
            "MATLAB: decompressed data exceeds limit of {MAX_DECOMPRESSED_BYTES} bytes"
        ));
    }
    let decoder = ZlibDecoder::new(compressed);
    let mut limited = decoder.take((remaining as u64).saturating_add(1));
    let mut output = Vec::new();
    limited
        .read_to_end(&mut output)
        .map_err(|error| format!("MATLAB: compressed stream error: {error}"))?;
    if output.len() > remaining {
        return Err(format!(
            "MATLAB: decompressed data exceeds limit of {MAX_DECOMPRESSED_BYTES} bytes"
        ));
    }
    budget.decompressed_bytes = budget.decompressed_bytes.saturating_add(output.len());
    Ok(output)
}

#[allow(clippy::too_many_arguments)]
fn parse_numeric_data(
    content: &[u8],
    pos: usize,
    element_count: u64,
    complex: bool,
    logical: bool,
    endian: Endian,
    budget: &mut Budget,
    object: &mut Map<String, Value>,
) -> Result<(), String> {
    let end = content.len();
    let mut cursor = pos;
    let read_element = |cursor: &mut usize| -> Result<Option<(u32, &[u8])>, String> {
        if *cursor >= end {
            return Ok(None);
        }
        let tag = read_tag(content, *cursor, end, endian, true, true)?;
        let data = tag_data(content, &tag)?;
        *cursor = tag.next;
        Ok(Some((tag.mdtype, data)))
    };
    let (mdtype, real) = match read_element(&mut cursor)? {
        Some(entry) => entry,
        None if element_count == 0 => (MI_DOUBLE, &[][..]),
        None => return Err("MATLAB: missing numeric data element".to_string()),
    };
    let imag = if complex {
        match read_element(&mut cursor)? {
            Some((_, data)) => Some(data),
            None if element_count == 0 => Some(&[][..]),
            None => return Err("MATLAB: missing complex imaginary data element".to_string()),
        }
    } else {
        None
    };
    let scalar = mat_scalar_type(mdtype)
        .ok_or_else(|| format!("MATLAB: unsupported numeric data type {mdtype}"))?;
    let width = scalar.bytes();
    let expected = element_count
        .checked_mul(width as u64)
        .ok_or_else(|| "MATLAB: numeric data size overflow".to_string())?;
    if real.len() as u64 != expected {
        return Err(format!(
            "MATLAB: numeric data length {} does not match dimensions ({} bytes expected)",
            real.len(),
            expected
        ));
    }
    if let Some(imag_data) = imag
        && imag_data.len() as u64 != expected
    {
        return Err(format!(
            "MATLAB: complex imaginary data length {} does not match dimensions ({} bytes expected)",
            imag_data.len(),
            expected
        ));
    }
    object.insert(
        "data_type".to_string(),
        Value::String(mat_mdtype_name(mdtype).to_string()),
    );
    let digest = match imag {
        Some(imag_data) => hex_digest_chunks(&[real, imag_data]),
        None => hex_digest(real),
    };
    object.insert("data_sha256".to_string(), Value::String(digest));
    let total_bytes = real
        .len()
        .checked_add(imag.map_or(0, |data| data.len()))
        .ok_or_else(|| "MATLAB: numeric byte count overflow".to_string())?;
    object.insert("bytes".to_string(), Value::from(total_bytes as u64));

    let stats = summarize_raw(real, scalar, endian);
    let imag_stats = imag.and_then(|imag_data| summarize_raw(imag_data, scalar, endian));
    let stats_sampled = stats
        .as_ref()
        .and_then(|value| value.get("sampled"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || imag_stats
            .as_ref()
            .and_then(|value| value.get("sampled"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
    if let Some(stats) = stats {
        object.insert("stats".to_string(), stats);
    }
    if let Some(imag_stats) = imag_stats {
        object.insert("imag_stats".to_string(), imag_stats);
    }

    let include = element_count <= MAX_INLINE_ELEMENTS as u64
        && budget.inline_values.saturating_add(element_count as usize) <= MAX_INLINE_TOTAL_VALUES;
    if include {
        budget.inline_values = budget.inline_values.saturating_add(element_count as usize);
        let mut values = Vec::with_capacity(element_count as usize);
        for index in 0..element_count as usize {
            let offset = match index.checked_mul(width) {
                Some(offset) => offset,
                None => break,
            };
            let real_value = if logical {
                decode_scalar_logical(real, offset, scalar, endian)
            } else {
                decode_scalar_json(real, offset, scalar, endian)
            };
            let Some(real_value) = real_value else {
                return Err("MATLAB: truncated numeric value".to_string());
            };
            if let Some(imag_data) = imag {
                let imag_value = if logical {
                    decode_scalar_logical(imag_data, offset, scalar, endian)
                } else {
                    decode_scalar_json(imag_data, offset, scalar, endian)
                };
                let Some(imag_value) = imag_value else {
                    return Err("MATLAB: truncated imaginary value".to_string());
                };
                let mut pair = Map::new();
                pair.insert("real".to_string(), real_value);
                pair.insert("imag".to_string(), imag_value);
                values.push(Value::Object(pair));
            } else {
                values.push(real_value);
            }
        }
        object.insert("values".to_string(), Value::Array(values));
    }
    object.insert("values_omitted".to_string(), Value::Bool(!include));
    object.insert(
        "sampled".to_string(),
        Value::Bool(!include || stats_sampled),
    );
    Ok(())
}

fn parse_char_data(
    content: &[u8],
    pos: usize,
    endian: Endian,
    object: &mut Map<String, Value>,
) -> Result<(), String> {
    let end = content.len();
    let (mdtype, raw) = if pos >= end {
        (MI_UTF8, &[][..])
    } else {
        let tag = read_tag(content, pos, end, endian, true, true)?;
        let data = tag_data(content, &tag)?;
        (tag.mdtype, data)
    };
    let (text, truncated) = decode_char_bytes(raw, mdtype, endian)?;
    object.insert("value".to_string(), Value::String(text));
    if truncated {
        object.insert("string_truncated".to_string(), Value::Bool(true));
    }
    object.insert(
        "data_type".to_string(),
        Value::String(mat_mdtype_name(mdtype).to_string()),
    );
    object.insert("bytes".to_string(), Value::from(raw.len() as u64));
    object.insert("data_sha256".to_string(), Value::String(hex_digest(raw)));
    Ok(())
}

fn parse_cell_data(
    content: &[u8],
    mut pos: usize,
    endian: Endian,
    budget: &mut Budget,
    depth: usize,
    element_count: u64,
    object: &mut Map<String, Value>,
) -> Result<(), String> {
    if element_count > MAX_CONTAINER_ITEMS as u64 {
        return Err(format!(
            "MATLAB: cell element count {element_count} exceeds limit {MAX_CONTAINER_ITEMS}"
        ));
    }
    budget.container_items = budget
        .container_items
        .saturating_add(element_count as usize);
    if budget.container_items > MAX_TOTAL_CONTAINER_ITEMS {
        return Err(format!(
            "MATLAB: container item count exceeds limit {MAX_TOTAL_CONTAINER_ITEMS}"
        ));
    }
    let end = content.len();
    let mut elements = Vec::with_capacity(element_count as usize);
    for _ in 0..element_count {
        if pos >= end {
            return Err("MATLAB: truncated cell element".to_string());
        }
        let tag = read_tag(content, pos, end, endian, true, true)?;
        if tag.mdtype != MI_MATRIX {
            return Err(format!(
                "MATLAB: expected miMATRIX in cell, found {}",
                tag.mdtype
            ));
        }
        let data = tag_data(content, &tag)?;
        pos = tag.next;
        let (_name, value) = parse_matrix(data, endian, budget, depth + 1)?;
        elements.push(value);
    }
    object.insert("elements".to_string(), Value::Array(elements));
    Ok(())
}

fn parse_struct_data(
    content: &[u8],
    mut pos: usize,
    endian: Endian,
    budget: &mut Budget,
    depth: usize,
    element_count: u64,
    object: &mut Map<String, Value>,
) -> Result<(), String> {
    let end = content.len();
    if pos >= end {
        return Err("MATLAB: missing struct field name length".to_string());
    }
    let length_tag = read_tag(content, pos, end, endian, true, true)?;
    let length_data = tag_data(content, &length_tag)?;
    if length_data.len() < 4 {
        return Err("MATLAB: truncated struct field name length".to_string());
    }
    let field_name_len = read_i32(length_data, 0, endian)?;
    if field_name_len <= 0 || field_name_len as usize > MAX_FIELD_NAME_LEN {
        return Err(format!(
            "MATLAB: invalid struct field name length {field_name_len}"
        ));
    }
    let field_name_len = field_name_len as usize;
    pos = length_tag.next;
    if pos >= end {
        return Err("MATLAB: missing struct field names".to_string());
    }
    let names_tag = read_tag(content, pos, end, endian, true, true)?;
    let names_data = tag_data(content, &names_tag)?;
    pos = names_tag.next;
    if names_data.len() % field_name_len != 0 {
        return Err(
            "MATLAB: struct field names length is not a multiple of field name length".to_string(),
        );
    }
    let field_count = names_data.len() / field_name_len;
    if field_count > MAX_FIELDS {
        return Err(format!(
            "MATLAB: struct field count {field_count} exceeds limit {MAX_FIELDS}"
        ));
    }
    let mut fields = Vec::with_capacity(field_count);
    for index in 0..field_count {
        let start = match index.checked_mul(field_name_len) {
            Some(start) => start,
            None => break,
        };
        let raw_name = names_data.get(start..start + field_name_len).unwrap_or(&[]);
        let trimmed = raw_name
            .iter()
            .position(|byte| *byte == 0)
            .map(|null_at| raw_name.get(..null_at).unwrap_or(raw_name))
            .unwrap_or(raw_name);
        fields.push(String::from_utf8_lossy(trimmed).into_owned());
    }
    object.insert(
        "fields".to_string(),
        Value::Array(
            fields
                .iter()
                .map(|field| Value::String(field.clone()))
                .collect(),
        ),
    );

    if element_count > MAX_CONTAINER_ITEMS as u64 {
        return Err(format!(
            "MATLAB: struct element count {element_count} exceeds limit {MAX_CONTAINER_ITEMS}"
        ));
    }
    budget.container_items = budget
        .container_items
        .saturating_add(element_count as usize);
    if budget.container_items > MAX_TOTAL_CONTAINER_ITEMS {
        return Err(format!(
            "MATLAB: container item count exceeds limit {MAX_TOTAL_CONTAINER_ITEMS}"
        ));
    }
    let mut elements = Vec::with_capacity(element_count as usize);
    for _ in 0..element_count {
        let mut element = Map::new();
        for field in &fields {
            if pos >= end {
                return Err("MATLAB: truncated struct field value".to_string());
            }
            let tag = read_tag(content, pos, end, endian, true, true)?;
            if tag.mdtype != MI_MATRIX {
                return Err(format!(
                    "MATLAB: expected miMATRIX in struct field, found {}",
                    tag.mdtype
                ));
            }
            let data = tag_data(content, &tag)?;
            pos = tag.next;
            let (_name, value) = parse_matrix(data, endian, budget, depth + 1)?;
            element.insert(field.clone(), value);
        }
        elements.push(Value::Object(element));
    }
    object.insert("elements".to_string(), Value::Array(elements));
    Ok(())
}

fn read_sparse_indices(
    content: &[u8],
    pos: &mut usize,
    endian: Endian,
) -> Result<(Vec<u32>, u64), String> {
    let end = content.len();
    if *pos >= end {
        return Err("MATLAB: truncated sparse index element".to_string());
    }
    let tag = read_tag(content, *pos, end, endian, true, true)?;
    if tag.mdtype != MI_INT32 && tag.mdtype != MI_UINT32 {
        return Err(format!(
            "MATLAB: sparse index element has unexpected type {}",
            tag.mdtype
        ));
    }
    let data = tag_data(content, &tag)?;
    if data.len() % 4 != 0 {
        return Err("MATLAB: sparse index element length is not a multiple of 4".to_string());
    }
    let count = (data.len() / 4) as u64;
    let keep = (data.len() / 4).min(64);
    let mut indices = Vec::with_capacity(keep);
    for index in 0..keep {
        if let Ok(value) = read_u32(data, index * 4, endian) {
            indices.push(value);
        }
    }
    *pos = tag.next;
    Ok((indices, count))
}

fn read_sparse_data_tag<'a>(
    content: &'a [u8],
    pos: &mut usize,
    endian: Endian,
    allow_empty: bool,
) -> Result<Option<(u32, &'a [u8])>, String> {
    let end = content.len();
    if *pos >= end {
        if allow_empty {
            return Ok(None);
        }
        return Err("MATLAB: missing sparse data element".to_string());
    }
    let tag = read_tag(content, *pos, end, endian, true, true)?;
    let data = tag_data(content, &tag)?;
    *pos = tag.next;
    Ok(Some((tag.mdtype, data)))
}

fn parse_sparse_data(
    content: &[u8],
    mut pos: usize,
    endian: Endian,
    budget: &mut Budget,
    dims: &[u64],
    complex: bool,
    object: &mut Map<String, Value>,
) -> Result<(), String> {
    let (ir_indices, ir_count) = read_sparse_indices(content, &mut pos, endian)?;
    let (jc_pointers, jc_count) = read_sparse_indices(content, &mut pos, endian)?;
    if let Some(columns) = dims.get(1)
        && jc_count != columns.saturating_add(1)
    {
        return Err(format!(
            "MATLAB: sparse column pointer count {jc_count} does not match columns {columns}"
        ));
    }
    let (real_mdtype, real_data) =
        match read_sparse_data_tag(content, &mut pos, endian, ir_count == 0)? {
            Some((mdtype, data)) => (mdtype, data),
            None => (MI_DOUBLE, &[][..]),
        };
    let imag = if complex {
        match read_sparse_data_tag(content, &mut pos, endian, ir_count == 0)? {
            Some((_mdtype, data)) => Some(data),
            None => Some(&[][..]),
        }
    } else {
        None
    };
    let real_scalar = mat_scalar_type(real_mdtype)
        .ok_or_else(|| format!("MATLAB: unsupported sparse data type {real_mdtype}"))?;
    let width = real_scalar.bytes();
    let expected = ir_count
        .checked_mul(width as u64)
        .ok_or_else(|| "MATLAB: sparse data size overflow".to_string())?;
    if real_data.len() as u64 != expected {
        return Err(format!(
            "MATLAB: sparse data length {} does not match non-zero count ({} bytes expected)",
            real_data.len(),
            expected
        ));
    }
    if let Some(imag_data) = imag
        && imag_data.len() as u64 != expected
    {
        return Err(
            "MATLAB: sparse imaginary data length does not match non-zero count".to_string(),
        );
    }
    object.insert("nnz".to_string(), Value::from(ir_count));
    object.insert("row_index_count".to_string(), Value::from(ir_count));
    object.insert("column_pointer_count".to_string(), Value::from(jc_count));
    if !ir_indices.is_empty() && ir_count <= 64 {
        object.insert(
            "row_indices".to_string(),
            Value::Array(ir_indices.into_iter().map(Value::from).collect()),
        );
    }
    if !jc_pointers.is_empty() && jc_count <= 64 {
        object.insert(
            "column_pointers".to_string(),
            Value::Array(jc_pointers.into_iter().map(Value::from).collect()),
        );
    }
    object.insert(
        "data_type".to_string(),
        Value::String(mat_mdtype_name(real_mdtype).to_string()),
    );
    let digest = match imag {
        Some(imag_data) => hex_digest_chunks(&[real_data, imag_data]),
        None => hex_digest(real_data),
    };
    object.insert("data_sha256".to_string(), Value::String(digest));
    if let Some(stats) = summarize_raw(real_data, real_scalar, endian) {
        object.insert("stats".to_string(), stats);
    }
    if let Some(imag_data) = imag
        && let Some(stats) = summarize_raw(imag_data, real_scalar, endian)
    {
        object.insert("imag_stats".to_string(), stats);
    }
    let include = ir_count <= MAX_INLINE_ELEMENTS as u64
        && budget.inline_values.saturating_add(ir_count as usize) <= MAX_INLINE_TOTAL_VALUES;
    if include {
        budget.inline_values = budget.inline_values.saturating_add(ir_count as usize);
        let mut values = Vec::with_capacity(ir_count as usize);
        for index in 0..ir_count as usize {
            let offset = match index.checked_mul(width) {
                Some(offset) => offset,
                None => break,
            };
            let Some(real_value) = decode_scalar_json(real_data, offset, real_scalar, endian)
            else {
                return Err("MATLAB: truncated sparse value".to_string());
            };
            if let Some(imag_data) = imag {
                let Some(imag_value) = decode_scalar_json(imag_data, offset, real_scalar, endian)
                else {
                    return Err("MATLAB: truncated sparse imaginary value".to_string());
                };
                let mut pair = Map::new();
                pair.insert("real".to_string(), real_value);
                pair.insert("imag".to_string(), imag_value);
                values.push(Value::Object(pair));
            } else {
                values.push(real_value);
            }
        }
        object.insert("values".to_string(), Value::Array(values));
    }
    object.insert("values_omitted".to_string(), Value::Bool(!include));
    let sampled = !include
        || object
            .get("stats")
            .and_then(|value| value.get("sampled"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
    object.insert("sampled".to_string(), Value::Bool(sampled));
    Ok(())
}

fn parse_matrix(
    content: &[u8],
    endian: Endian,
    budget: &mut Budget,
    depth: usize,
) -> Result<(String, Value), String> {
    if depth > MAX_RECURSION_DEPTH {
        return Err(format!(
            "MATLAB: matrix nesting exceeds limit {MAX_RECURSION_DEPTH}"
        ));
    }
    budget.matrices = budget
        .matrices
        .checked_add(1)
        .ok_or_else(|| "MATLAB: matrix count overflow".to_string())?;
    if budget.matrices > MAX_MATRICES {
        return Err(format!("MATLAB: matrix count exceeds limit {MAX_MATRICES}"));
    }
    let end = content.len();
    if end < 16 {
        return Err("MATLAB: truncated miMATRIX content".to_string());
    }
    let flags_tag = read_tag(content, 0, end, endian, true, true)?;
    if flags_tag.mdtype != MI_UINT32 {
        return Err("MATLAB: matrix is missing array flags".to_string());
    }
    let flags_data = tag_data(content, &flags_tag)?;
    if flags_data.len() < 4 {
        return Err("MATLAB: truncated array flags".to_string());
    }
    let flags = read_u32(flags_data, 0, endian)?;
    let class_code = flags & 0xFF;
    let logical = flags & 0x0200 != 0;
    let global = flags & 0x0400 != 0;
    let complex = flags & 0x0800 != 0;
    let nzmax = if flags_data.len() >= 8 {
        read_u32(flags_data, 4, endian).ok()
    } else {
        None
    };
    let mut pos = flags_tag.next;

    let dims_tag = read_tag(content, pos, end, endian, true, true)?;
    if dims_tag.mdtype != MI_INT32 && dims_tag.mdtype != MI_UINT32 {
        return Err("MATLAB: matrix is missing dimensions".to_string());
    }
    let dims_data = tag_data(content, &dims_tag)?;
    if dims_data.len() % 4 != 0 {
        return Err("MATLAB: dimensions length is not a multiple of 4".to_string());
    }
    let ndims = dims_data.len() / 4;
    if ndims > MAX_DIMS {
        return Err(format!(
            "MATLAB: dimensions count {ndims} exceeds limit {MAX_DIMS}"
        ));
    }
    let mut dims = Vec::with_capacity(ndims);
    let mut dims_json = Vec::with_capacity(ndims);
    let mut element_count: u64 = 1;
    for index in 0..ndims {
        let dimension = read_i32(dims_data, index * 4, endian)?;
        if dimension < 0 {
            return Err("MATLAB: negative dimension".to_string());
        }
        let dimension = dimension as u64;
        element_count = element_count
            .checked_mul(dimension)
            .ok_or_else(|| "MATLAB: dimension product overflow".to_string())?;
        dims.push(dimension);
        dims_json.push(Value::from(dimension));
    }
    pos = dims_tag.next;

    let name_tag = read_tag(content, pos, end, endian, true, true)?;
    let name_data = tag_data(content, &name_tag)?;
    let name = {
        let trimmed = name_data
            .iter()
            .position(|byte| *byte == 0)
            .map(|null_at| name_data.get(..null_at).unwrap_or(name_data))
            .unwrap_or(name_data);
        String::from_utf8_lossy(trimmed).into_owned()
    };
    pos = name_tag.next;

    let mut object = Map::new();
    object.insert("name".to_string(), Value::String(name.clone()));
    object.insert(
        "class".to_string(),
        Value::String(class_name(class_code, logical)),
    );
    object.insert("dims".to_string(), Value::Array(dims_json));
    object.insert("element_count".to_string(), Value::from(element_count));
    if logical {
        object.insert("logical".to_string(), Value::Bool(true));
    }
    if global {
        object.insert("global".to_string(), Value::Bool(true));
    }
    if complex {
        object.insert("complex".to_string(), Value::Bool(true));
    }
    match class_code {
        MX_CELL_CLASS => parse_cell_data(
            content,
            pos,
            endian,
            budget,
            depth,
            element_count,
            &mut object,
        )?,
        MX_STRUCT_CLASS | MX_OBJECT_CLASS => parse_struct_data(
            content,
            pos,
            endian,
            budget,
            depth,
            element_count,
            &mut object,
        )?,
        MX_CHAR_CLASS => parse_char_data(content, pos, endian, &mut object)?,
        MX_SPARSE_CLASS => {
            if let Some(nzmax) = nzmax {
                object.insert("nzmax".to_string(), Value::from(nzmax));
            }
            parse_sparse_data(content, pos, endian, budget, &dims, complex, &mut object)?
        }
        MX_DOUBLE_CLASS | MX_SINGLE_CLASS | MX_INT8_CLASS | MX_UINT8_CLASS | MX_INT16_CLASS
        | MX_UINT16_CLASS | MX_INT32_CLASS | MX_UINT32_CLASS | MX_INT64_CLASS | MX_UINT64_CLASS => {
            parse_numeric_data(
                content,
                pos,
                element_count,
                complex,
                logical,
                endian,
                budget,
                &mut object,
            )?
        }
        _ => {
            return Err(format!("MATLAB: unsupported array class {class_code}"));
        }
    }
    Ok((name, Value::Object(object)))
}

fn parse_mat_elements(
    data: &[u8],
    start: usize,
    end: usize,
    endian: Endian,
    budget: &mut Budget,
    depth: usize,
    variables: &mut BTreeMap<String, Value>,
) -> Result<usize, String> {
    if depth > MAX_RECURSION_DEPTH {
        return Err(format!(
            "MATLAB: compressed nesting exceeds limit {MAX_RECURSION_DEPTH}"
        ));
    }
    let mut offset = start;
    let mut count = 0usize;
    while offset < end {
        if data
            .get(offset..end)
            .is_some_and(|tail| tail.iter().all(|byte| *byte == 0))
        {
            break;
        }
        let tag = read_tag(data, offset, end, endian, false, false)?;
        let next = tag.next;
        if next <= offset {
            return Err("MATLAB: element parser made no progress".to_string());
        }
        match tag.mdtype {
            MI_MATRIX => {
                let content = tag_data(data, &tag)?;
                let (name, value) = parse_matrix(content, endian, budget, depth)?;
                let key = if name.is_empty() {
                    if variables.contains_key("__function_workspace__") {
                        format!("__unnamed_{count}__")
                    } else {
                        "__function_workspace__".to_string()
                    }
                } else {
                    name
                };
                count = count
                    .checked_add(1)
                    .ok_or_else(|| "MATLAB: variable count overflow".to_string())?;
                if count > MAX_VARIABLES || variables.len() >= MAX_VARIABLES {
                    return Err(format!(
                        "MATLAB: variable count exceeds limit {MAX_VARIABLES}"
                    ));
                }
                variables.insert(key, value);
            }
            MI_COMPRESSED => {
                let compressed = tag_data(data, &tag)?;
                let decompressed = bounded_decompress(compressed, budget)?;
                let inner = parse_mat_elements(
                    &decompressed,
                    0,
                    decompressed.len(),
                    endian,
                    budget,
                    depth + 1,
                    variables,
                )?;
                count = count
                    .checked_add(inner)
                    .ok_or_else(|| "MATLAB: variable count overflow".to_string())?;
            }
            other => {
                return Err(format!("MATLAB: unexpected top-level element type {other}"));
            }
        }
        offset = next;
    }
    Ok(count)
}

fn header_description(bytes: &[u8]) -> String {
    let limited = bytes.get(..bytes.len().min(116)).unwrap_or(bytes);
    let trimmed = limited
        .iter()
        .position(|byte| *byte == 0)
        .map(|null_at| limited.get(..null_at).unwrap_or(limited))
        .unwrap_or(limited);
    String::from_utf8_lossy(trimmed).trim_end().to_string()
}

fn parse_mat_v5(bytes: &[u8], endian: Endian) -> Result<Value, String> {
    if bytes.len() < 128 {
        return Err("MATLAB: truncated v5 header".to_string());
    }
    let description = header_description(bytes);
    let subsystem_offset = read_u64(bytes, 116, endian)?;
    let header_version = read_u16(bytes, 124, endian)?;
    let mut budget = Budget::new();
    let mut variables = BTreeMap::new();
    parse_mat_elements(
        bytes,
        128,
        bytes.len(),
        endian,
        &mut budget,
        0,
        &mut variables,
    )?;
    let variable_count = variables.len();
    let variables_json = variables.into_iter().collect::<Map<String, Value>>();
    let mut header = Map::new();
    header.insert("description".to_string(), Value::String(description));
    header.insert(
        "subsystem_offset".to_string(),
        Value::from(subsystem_offset),
    );
    header.insert(
        "header_version".to_string(),
        Value::Array(vec![
            Value::from(header_version >> 8),
            Value::from(header_version & 0xFF),
        ]),
    );
    let mut output = Map::new();
    output.insert("format".to_string(), Value::String("mat".to_string()));
    output.insert("version".to_string(), Value::String("5".to_string()));
    output.insert(
        "endianness".to_string(),
        Value::String(match endian {
            Endian::Little => "little".to_string(),
            Endian::Big => "big".to_string(),
        }),
    );
    output.insert("header".to_string(), Value::Object(header));
    output.insert(
        "variable_count".to_string(),
        Value::from(variable_count as u64),
    );
    output.insert(
        "decompressed_bytes".to_string(),
        Value::from(budget.decompressed_bytes as u64),
    );
    output.insert("variables".to_string(), Value::Object(variables_json));
    output.insert("file_size".to_string(), Value::from(bytes.len() as u64));
    Ok(Value::Object(output))
}

struct V4Header {
    mrows: u32,
    ncols: u32,
    imagf: bool,
    class_code: u32,
    data_code: u32,
    name: String,
    data_start: usize,
    data_bytes: u64,
}

fn parse_v4_header_at(bytes: &[u8], offset: usize, endian: Endian) -> Result<V4Header, String> {
    if bytes.len().saturating_sub(offset) < 20 {
        return Err("MATLAB: truncated v4 matrix header".to_string());
    }
    let mopt = read_i32(bytes, offset, endian)?;
    if !(0..=5000).contains(&mopt) {
        return Err("MATLAB: invalid v4 mopt".to_string());
    }
    let order_code = mopt / 1000;
    let rest = mopt % 1000;
    let unused = rest / 100;
    let data_code = (rest % 100) / 10;
    let class_code = rest % 10;
    if order_code != if endian == Endian::Little { 0 } else { 1 } {
        return Err("MATLAB: v4 mopt endianness mismatch".to_string());
    }
    if unused != 0 || !(0..=5).contains(&data_code) || !(0..=2).contains(&class_code) {
        return Err("MATLAB: invalid v4 mopt fields".to_string());
    }
    let data_code = data_code as u32;
    let class_code = class_code as u32;
    let mrows = read_i32(bytes, offset + 4, endian)?;
    let ncols = read_i32(bytes, offset + 8, endian)?;
    let imagf = read_i32(bytes, offset + 12, endian)?;
    let namelen = read_i32(bytes, offset + 16, endian)?;
    if mrows < 0 || ncols < 0 || !(0..=1).contains(&imagf) {
        return Err("MATLAB: invalid v4 matrix dimensions or flags".to_string());
    }
    if !(1..=1024).contains(&namelen) {
        return Err("MATLAB: invalid v4 variable name length".to_string());
    }
    let name_start = offset
        .checked_add(20)
        .ok_or_else(|| "MATLAB: offset overflow".to_string())?;
    let name_end = name_start
        .checked_add(namelen as usize)
        .filter(|name_end| *name_end <= bytes.len())
        .ok_or_else(|| "MATLAB: truncated v4 variable name".to_string())?;
    let name_raw = bytes
        .get(name_start..name_end)
        .ok_or_else(|| "MATLAB: truncated v4 variable name".to_string())?;
    let trimmed = name_raw
        .iter()
        .position(|byte| *byte == 0)
        .map(|null_at| name_raw.get(..null_at).unwrap_or(name_raw))
        .unwrap_or(name_raw);
    if trimmed.is_empty()
        || !trimmed
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
    {
        return Err("MATLAB: invalid v4 variable name".to_string());
    }
    let name = String::from_utf8_lossy(trimmed).into_owned();
    let itemsize: u64 = match data_code {
        0 => 8,
        1 => 4,
        2 => 4,
        3 => 2,
        4 => 2,
        5 => 1,
        _ => return Err("MATLAB: invalid v4 data type".to_string()),
    };
    let elements = u64::from(mrows as u32)
        .checked_mul(u64::from(ncols as u32))
        .ok_or_else(|| "MATLAB: v4 matrix size overflow".to_string())?;
    let mut data_bytes = elements
        .checked_mul(itemsize)
        .ok_or_else(|| "MATLAB: v4 matrix size overflow".to_string())?;
    let is_sparse = class_code == 2;
    let complex = imagf == 1;
    if complex && !is_sparse {
        data_bytes = data_bytes
            .checked_mul(2)
            .ok_or_else(|| "MATLAB: v4 matrix size overflow".to_string())?;
    }
    let data_start = name_end;
    Ok(V4Header {
        mrows: mrows as u32,
        ncols: ncols as u32,
        imagf: complex,
        class_code,
        data_code,
        name,
        data_start,
        data_bytes,
    })
}

fn v4_scalar(data_code: u32) -> Option<(ScalarType, usize)> {
    match data_code {
        0 => Some((ScalarType::F64, 8)),
        1 => Some((ScalarType::F32, 4)),
        2 => Some((ScalarType::I32, 4)),
        3 => Some((ScalarType::I16, 2)),
        4 => Some((ScalarType::U16, 2)),
        5 => Some((ScalarType::U8, 1)),
        _ => None,
    }
}

fn parse_v4_matrix(
    bytes: &[u8],
    offset: usize,
    endian: Endian,
    budget: &mut Budget,
) -> Result<(String, Value, usize), String> {
    let header = parse_v4_header_at(bytes, offset, endian)?;
    let data_bytes_usize = usize::try_from(header.data_bytes)
        .map_err(|_| "MATLAB: v4 matrix data is too large".to_string())?;
    let data_end = header
        .data_start
        .checked_add(data_bytes_usize)
        .filter(|data_end| *data_end <= bytes.len())
        .ok_or_else(|| "MATLAB: truncated v4 matrix data".to_string())?;
    let data = bytes
        .get(header.data_start..data_end)
        .ok_or_else(|| "MATLAB: truncated v4 matrix data".to_string())?;
    let element_count = u64::from(header.mrows)
        .checked_mul(u64::from(header.ncols))
        .ok_or_else(|| "MATLAB: v4 matrix size overflow".to_string())?;
    let mut object = Map::new();
    object.insert("name".to_string(), Value::String(header.name.clone()));
    object.insert(
        "dims".to_string(),
        Value::Array(vec![Value::from(header.mrows), Value::from(header.ncols)]),
    );
    object.insert("element_count".to_string(), Value::from(element_count));
    if header.imagf {
        object.insert("complex".to_string(), Value::Bool(true));
    }
    object.insert("data_sha256".to_string(), Value::String(hex_digest(data)));
    let class_name = match header.class_code {
        0 => match header.data_code {
            0 => "double",
            1 => "single",
            2 => "int32",
            3 => "int16",
            4 => "uint16",
            5 => "uint8",
            _ => "full",
        },
        1 => "char",
        2 => "sparse",
        _ => "unknown",
    };
    object.insert("class".to_string(), Value::String(class_name.to_string()));
    match header.class_code {
        1 => {
            let decoded = if header.data_code == 5 && data.len() >= element_count as usize {
                let raw = data.get(..element_count as usize).unwrap_or(data);
                String::from_utf8_lossy(raw).into_owned()
            } else {
                let (scalar, width) = v4_scalar(header.data_code)
                    .ok_or_else(|| "MATLAB: invalid v4 char data type".to_string())?;
                let mut chars = String::new();
                for index in 0..element_count as usize {
                    if chars.chars().count() >= MAX_STRING_CHARS {
                        break;
                    }
                    let offset = index.saturating_mul(width);
                    let Some(value) = decode_scalar_json(data, offset, scalar, endian) else {
                        break;
                    };
                    let byte = match &value {
                        Value::Number(number) => number.as_u64().unwrap_or(0) as u8,
                        _ => 0,
                    };
                    if byte != 0 {
                        chars.push(char::from(byte));
                    }
                }
                chars
            };
            let mut text = String::new();
            let mut chars_written = 0usize;
            let mut truncated = false;
            for ch in decoded.chars() {
                if chars_written >= MAX_STRING_CHARS {
                    truncated = true;
                    break;
                }
                if ch != '\0' {
                    text.push(ch);
                    chars_written += 1;
                }
            }
            object.insert("value".to_string(), Value::String(text));
            if truncated {
                object.insert("string_truncated".to_string(), Value::Bool(true));
            }
        }
        0 | 2 => {
            let (scalar, width) = v4_scalar(header.data_code)
                .ok_or_else(|| "MATLAB: invalid v4 data type".to_string())?;
            let imag_offset = if header.imagf && header.class_code != 2 {
                Some(data.len() / 2)
            } else {
                None
            };
            let real_data = match imag_offset {
                Some(offset) => data.get(..offset).unwrap_or(&[]),
                None => data,
            };
            let imag_data = imag_offset.and_then(|offset| data.get(offset..));
            let data_matches = real_data.len() as u64 == element_count.saturating_mul(width as u64);
            let stats = summarize_raw(real_data, scalar, endian);
            let stats_sampled = stats
                .as_ref()
                .and_then(|value| value.get("sampled"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if let Some(stats) = stats {
                object.insert("stats".to_string(), stats);
            }
            if let Some(imag_data) = imag_data
                && let Some(stats) = summarize_raw(imag_data, scalar, endian)
            {
                object.insert("imag_stats".to_string(), stats);
            }
            let include = element_count <= MAX_INLINE_ELEMENTS as u64
                && budget.inline_values.saturating_add(element_count as usize)
                    <= MAX_INLINE_TOTAL_VALUES
                && data_matches;
            if include {
                budget.inline_values = budget.inline_values.saturating_add(element_count as usize);
                let mut values = Vec::with_capacity(element_count as usize);
                for index in 0..element_count as usize {
                    let offset = index.saturating_mul(width);
                    let Some(real_value) = decode_scalar_json(real_data, offset, scalar, endian)
                    else {
                        return Err("MATLAB: truncated v4 numeric value".to_string());
                    };
                    if let Some(imag_data) = imag_data {
                        let Some(imag_value) =
                            decode_scalar_json(imag_data, offset, scalar, endian)
                        else {
                            return Err("MATLAB: truncated v4 imaginary value".to_string());
                        };
                        let mut pair = Map::new();
                        pair.insert("real".to_string(), real_value);
                        pair.insert("imag".to_string(), imag_value);
                        values.push(Value::Object(pair));
                    } else {
                        values.push(real_value);
                    }
                }
                object.insert("values".to_string(), Value::Array(values));
            }
            object.insert("values_omitted".to_string(), Value::Bool(!include));
            object.insert(
                "sampled".to_string(),
                Value::Bool(!include || stats_sampled),
            );
            if header.class_code == 2 {
                object.insert(
                    "storage_dims".to_string(),
                    Value::Array(vec![Value::from(header.mrows), Value::from(header.ncols)]),
                );
                if include && header.ncols >= 3 && header.ncols <= 4 && header.mrows >= 1 {
                    let last_row_start =
                        (header.mrows as usize - 1).saturating_mul(header.ncols as usize);
                    let last_row = last_row_start.saturating_mul(width);
                    let rows_shape = decode_scalar_json(real_data, last_row, scalar, endian);
                    let cols_shape = decode_scalar_json(
                        real_data,
                        last_row.saturating_add(width),
                        scalar,
                        endian,
                    );
                    if let (Some(rows_shape), Some(cols_shape)) = (rows_shape, cols_shape) {
                        let rows_value = match &rows_shape {
                            Value::Number(number) => number.as_u64(),
                            _ => None,
                        };
                        let cols_value = match &cols_shape {
                            Value::Number(number) => number.as_u64(),
                            _ => None,
                        };
                        if let (Some(rows_value), Some(cols_value)) = (rows_value, cols_value) {
                            object.insert(
                                "shape".to_string(),
                                Value::Array(vec![
                                    Value::from(rows_value),
                                    Value::from(cols_value),
                                ]),
                            );
                        }
                    }
                }
            }
        }
        _ => {
            return Err(format!(
                "MATLAB: unsupported v4 matrix class {}",
                header.class_code
            ));
        }
    }
    Ok((header.name, Value::Object(object), data_end))
}

fn parse_mat_v4(bytes: &[u8]) -> Result<Value, String> {
    let endian = if parse_v4_header_at(bytes, 0, Endian::Little).is_ok() {
        Endian::Little
    } else if parse_v4_header_at(bytes, 0, Endian::Big).is_ok() {
        Endian::Big
    } else {
        return Err("MATLAB: not a v4 MAT-file".to_string());
    };
    let mut budget = Budget::new();
    let mut variables = BTreeMap::new();
    let mut offset = 0usize;
    while offset < bytes.len() {
        if bytes
            .get(offset..)
            .is_some_and(|tail| tail.iter().all(|byte| *byte == 0))
        {
            break;
        }
        if variables.len() >= MAX_VARIABLES {
            return Err(format!(
                "MATLAB: variable count exceeds limit {MAX_VARIABLES}"
            ));
        }
        let (name, value, next_offset) = parse_v4_matrix(bytes, offset, endian, &mut budget)?;
        variables.insert(name, value);
        if next_offset <= offset {
            return Err("MATLAB: v4 parser made no progress".to_string());
        }
        offset = next_offset;
    }
    let variable_count = variables.len();
    let variables_json = variables.into_iter().collect::<Map<String, Value>>();
    let mut output = Map::new();
    output.insert("format".to_string(), Value::String("mat".to_string()));
    output.insert("version".to_string(), Value::String("4".to_string()));
    output.insert(
        "endianness".to_string(),
        Value::String(match endian {
            Endian::Little => "little".to_string(),
            Endian::Big => "big".to_string(),
        }),
    );
    output.insert(
        "variable_count".to_string(),
        Value::from(variable_count as u64),
    );
    output.insert("variables".to_string(), Value::Object(variables_json));
    output.insert("file_size".to_string(), Value::from(bytes.len() as u64));
    Ok(Value::Object(output))
}

fn v73_header(bytes: &[u8]) -> bool {
    if bytes.len() < 520 {
        return false;
    }
    if bytes.get(512..520) != Some(HDF5_SIGNATURE.as_slice()) {
        return false;
    }
    let header = bytes.get(..bytes.len().min(256)).unwrap_or(&[]);
    header.windows(6).any(|window| window == b"MATLAB")
}

fn parse_mat_v73(bytes: &[u8]) -> Result<Value, String> {
    let description = header_description(bytes);
    let endianness = match bytes.get(126..128) {
        Some(b"IM") => "little",
        Some(b"MI") => "big",
        _ => "unknown",
    };
    let hdf5_bytes = bytes
        .get(512..)
        .ok_or_else(|| "MATLAB: truncated v7.3 HDF5 payload".to_string())?;
    // HDF5 base addresses in v7.3 files usually refer to the full file (user
    // block included), so try the full slice first and fall back to the payload
    // slice for files whose superblock addresses are payload-relative.
    let hdf5 = match parse_hdf5(bytes) {
        Ok(value) => value,
        Err(full_error) => parse_hdf5(hdf5_bytes).map_err(|payload_error| {
            format!("MATLAB: invalid v7.3 HDF5 payload ({full_error}; {payload_error})")
        })?,
    };
    let hdf5_sha256 = hex_digest(hdf5_bytes);
    let mut header = Map::new();
    header.insert("description".to_string(), Value::String(description));
    header.insert(
        "endianness".to_string(),
        Value::String(endianness.to_string()),
    );
    header.insert("hdf5_offset".to_string(), Value::from(512u64));
    header.insert("hdf5_sha256".to_string(), Value::String(hdf5_sha256));
    let mut output = Map::new();
    output.insert("format".to_string(), Value::String("mat".to_string()));
    output.insert("version".to_string(), Value::String("7.3".to_string()));
    output.insert("header".to_string(), Value::Object(header));
    output.insert("hdf5".to_string(), hdf5);
    output.insert("file_size".to_string(), Value::from(bytes.len() as u64));
    Ok(Value::Object(output))
}

fn detect_v5_endian(bytes: &[u8]) -> Option<Endian> {
    if bytes.len() < 128 || !bytes.starts_with(b"MATLAB 5.0 MAT-file") {
        return None;
    }
    match bytes.get(126..128) {
        Some(b"IM") => Some(Endian::Little),
        Some(b"MI") => Some(Endian::Big),
        _ => None,
    }
}

fn plausible_v4_header(bytes: &[u8]) -> bool {
    if bytes.len() < 20 {
        return false;
    }
    let raw = &bytes[..4];
    for endian in [Endian::Little, Endian::Big] {
        let mopt = match endian {
            Endian::Little => i32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]),
            Endian::Big => i32::from_be_bytes([raw[0], raw[1], raw[2], raw[3]]),
        };
        if !(0..=5000).contains(&mopt) {
            continue;
        }
        let order_code = mopt / 1000;
        let rest = mopt % 1000;
        let unused = rest / 100;
        let data_code = (rest % 100) / 10;
        let class_code = rest % 10;
        if order_code != if endian == Endian::Little { 0 } else { 1 }
            || unused != 0
            || !(0..=5).contains(&data_code)
            || !(0..=2).contains(&class_code)
        {
            continue;
        }
        if parse_v4_header_at(bytes, 0, endian).is_ok() {
            return true;
        }
    }
    false
}

/// Parse a MATLAB Level 4, Level 5 or Level 7.3 MAT-file.
pub fn parse_mat(bytes: &[u8]) -> Result<Value, String> {
    if bytes.is_empty() {
        return Err("MATLAB: empty file".to_string());
    }
    if v73_header(bytes) {
        return parse_mat_v73(bytes);
    }
    if let Some(endian) = detect_v5_endian(bytes) {
        return parse_mat_v5(bytes, endian);
    }
    if plausible_v4_header(bytes) {
        return parse_mat_v4(bytes);
    }
    Err(
        "MATLAB: not a recognized MAT-file (v4 header, v5 header or v7.3 HDF5 signature)"
            .to_string(),
    )
}

/// Detection helper for v5/v7.3 magic and structurally plausible v4 headers.
pub(crate) fn looks_like_mat(bytes: &[u8]) -> bool {
    detect_v5_endian(bytes).is_some() || v73_header(bytes) || plausible_v4_header(bytes)
}

/// Detection helper for the v5/v7.3 signatures without requiring an extension.
pub(crate) fn looks_like_mat_magic(bytes: &[u8]) -> bool {
    detect_v5_endian(bytes).is_some() || v73_header(bytes)
}

#[cfg(test)]
#[path = "../../tests/unit/diff/mat.rs"]
mod tests;
