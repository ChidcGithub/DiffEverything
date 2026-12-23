//! Bounded parser for Windows XML Event Log (EVTX) files.
//!
//! Parses the 4096-byte file header, 65536-byte chunks with their 512-byte
//! headers and CRC-32 checksums, and bounded event records. A bounded BinXML
//! decoder handles fragment headers, template instances (resident and reused),
//! name strings, common value/substitution types and the standard event
//! elements. Provider/EventID/Level/Task/Opcode/Keywords/TimeCreated/Computer/
//! Channel fields plus EventData and UserData name/value pairs are extracted
//! into deterministic JSON. Nested BinXML substitutions are decoded
//! recursively with explicit depth/token budgets, namespace declarations are
//! exposed as structured prefix mappings, and array substitutions keep their
//! flattened text alongside structured array values. Malformed or truncated
//! structural data returns an error so the engine can fall back to a binary
//! comparison.

use crate::diff::cfb::filetime_to_iso;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt::Write as _;

const FILE_HEADER_SIZE: usize = 4096;
const CHUNK_SIZE: usize = 65536;
const CHUNK_HEADER_SIZE: usize = 512;
const MAX_CHUNKS: usize = 4096;
const MAX_RECORDS: usize = 200_000;
const MAX_EVENT_DETAILS: usize = 20_000;
const MAX_SUBSTITUTIONS: usize = 4096;
const MAX_BINXML_TOKENS: usize = 100_000;
const MAX_XML_NODES: usize = 4096;
const MAX_XML_DEPTH: usize = 64;
const MAX_NAME_CHARS: usize = 1024;
const MAX_STRING_CHARS: usize = 8192;
const MAX_TEXT_CHARS: usize = 65_536;
const MAX_NESTED_BINXML_DEPTH: usize = 8;
const MAX_ARRAY_ELEMENTS: usize = 4096;

/// Detection helper: EVTX file header signature.
pub(crate) fn is_evtx_header(bytes: &[u8]) -> bool {
    bytes.starts_with(b"ElfFile\0")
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

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = if crc & 1 != 0 { 0xEDB8_8320 } else { 0 };
            crc = (crc >> 1) ^ mask;
        }
    }
    !crc
}

fn format_guid(bytes: &[u8]) -> Option<String> {
    if bytes.len() < 16 {
        return None;
    }
    let data1 = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    let data2 = u16::from_le_bytes([bytes[4], bytes[5]]);
    let data3 = u16::from_le_bytes([bytes[6], bytes[7]]);
    Some(format!(
        "{{{data1:08X}-{data2:04X}-{data3:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}}}",
        bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15]
    ))
}

fn truncate_string(value: String, max_chars: usize) -> (String, bool) {
    if value.chars().count() <= max_chars {
        (value, false)
    } else {
        (value.chars().take(max_chars).collect(), true)
    }
}

fn decode_utf16_units(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .collect();
    String::from_utf16_lossy(&units)
}

fn decode_wstring(bytes: &[u8]) -> String {
    let mut text = decode_utf16_units(bytes);
    while text.ends_with('\0') {
        text.pop();
    }
    text
}

fn decode_ansi(bytes: &[u8]) -> String {
    let mut text: String = bytes.iter().map(|&byte| char::from(byte)).collect();
    while text.ends_with('\0') {
        text.pop();
    }
    text
}

fn binary_display(bytes: &[u8]) -> String {
    if bytes.len() <= 64 {
        hex_lower(bytes)
    } else {
        format!("{} bytes sha256:{}", bytes.len(), sha256_hex(bytes))
    }
}

fn format_systemtime(slice: &[u8]) -> Option<String> {
    if slice.len() < 16 {
        return None;
    }
    let year = read_u16(slice, 0)?;
    let month = read_u16(slice, 2)?;
    let day_of_week = read_u16(slice, 4)?;
    let _ = day_of_week;
    let day = read_u16(slice, 6)?;
    let hour = read_u16(slice, 8)?;
    let minute = read_u16(slice, 10)?;
    let second = read_u16(slice, 12)?;
    let milliseconds = read_u16(slice, 14)?;
    Some(format!(
        "{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{milliseconds:03}Z"
    ))
}

fn format_sid(slice: &[u8]) -> Result<String, String> {
    if slice.len() < 8 {
        return Err("evtx: truncated SID value".to_string());
    }
    let version = slice[0];
    let count = usize::from(slice[1]);
    let needed = 8usize
        .checked_add(count.saturating_mul(4))
        .ok_or_else(|| "evtx: SID size overflow".to_string())?;
    if needed > slice.len() {
        return Err("evtx: truncated SID sub-authorities".to_string());
    }
    let mut authority = 0u64;
    for &byte in &slice[2..8] {
        authority = (authority << 8) | u64::from(byte);
    }
    let mut out = format!("S-{version}-{authority}");
    for index in 0..count {
        let offset = 8 + index * 4;
        let sub = read_u32(slice, offset).unwrap_or(0);
        let _ = write!(out, "-{sub}");
    }
    Ok(out)
}

fn format_float_32(bits: u32) -> String {
    let value = f32::from_bits(bits);
    if value.is_nan() {
        "NaN".to_string()
    } else if value == f32::INFINITY {
        "Infinity".to_string()
    } else if value == f32::NEG_INFINITY {
        "-Infinity".to_string()
    } else {
        value.to_string()
    }
}

fn format_float_64(bits: u64) -> String {
    let value = f64::from_bits(bits);
    if value.is_nan() {
        "NaN".to_string()
    } else if value == f64::INFINITY {
        "Infinity".to_string()
    } else if value == f64::NEG_INFINITY {
        "-Infinity".to_string()
    } else {
        value.to_string()
    }
}

fn fixed_width(type_id: u8) -> Option<usize> {
    match type_id {
        0x00 => Some(0),
        0x03 | 0x04 => Some(1),
        0x05 | 0x06 => Some(2),
        0x07 | 0x08 | 0x0b | 0x0d | 0x14 => Some(4),
        0x09 | 0x0a | 0x0c | 0x10 | 0x11 | 0x15 => Some(8),
        0x0f | 0x12 => Some(16),
        _ => None,
    }
}

fn array_element_width(type_id: u8) -> Option<usize> {
    match type_id {
        0x03 | 0x04 => Some(1),
        0x05 | 0x06 => Some(2),
        0x07 | 0x08 | 0x0b | 0x0d | 0x14 => Some(4),
        0x09 | 0x0a | 0x0c | 0x11 | 0x15 => Some(8),
        0x0f | 0x12 => Some(16),
        _ => None,
    }
}

fn split_wstring_array(slice: &[u8]) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = Vec::new();
    for pair in slice.as_chunks::<2>().0 {
        let unit = u16::from_le_bytes(*pair);
        if unit == 0 {
            if !current.is_empty() {
                parts.push(String::from_utf16_lossy(&current));
                current.clear();
            }
        } else {
            current.push(unit);
        }
    }
    if !current.is_empty() {
        parts.push(String::from_utf16_lossy(&current));
    }
    parts
}

fn split_ansi_array(slice: &[u8]) -> Vec<String> {
    slice
        .split(|&byte| byte == 0)
        .filter(|part| !part.is_empty())
        .map(|part| part.iter().map(|&byte| char::from(byte)).collect())
        .collect()
}

struct DecodedValue {
    display: String,
    is_null: bool,
    structured: Option<Value>,
    truncated: bool,
}

fn json_float32_value(bits: u32) -> Value {
    let value = f32::from_bits(bits);
    if value.is_finite() {
        serde_json::Number::from_f64(f64::from(value))
            .map(Value::Number)
            .unwrap_or_else(|| Value::String(format_float_32(bits)))
    } else {
        Value::String(format_float_32(bits))
    }
}

fn json_float64_value(bits: u64) -> Value {
    let value = f64::from_bits(bits);
    if value.is_finite() {
        serde_json::Number::from_f64(value)
            .map(Value::Number)
            .unwrap_or_else(|| Value::String(format_float_64(bits)))
    } else {
        Value::String(format_float_64(bits))
    }
}

fn decode_value_slice(slice: &[u8], type_id: u8) -> Result<DecodedValue, String> {
    if type_id & 0x80 != 0 {
        let element = type_id & 0x7F;
        if element == 0x01 {
            let mut parts = split_wstring_array(slice);
            let truncated = parts.len() > MAX_ARRAY_ELEMENTS;
            if truncated {
                parts.truncate(MAX_ARRAY_ELEMENTS);
            }
            let display = parts.join("\n");
            let structured = Value::Array(parts.into_iter().map(Value::String).collect());
            return Ok(DecodedValue {
                display,
                is_null: false,
                structured: Some(structured),
                truncated,
            });
        }
        if element == 0x02 {
            let mut parts = split_ansi_array(slice);
            let truncated = parts.len() > MAX_ARRAY_ELEMENTS;
            if truncated {
                parts.truncate(MAX_ARRAY_ELEMENTS);
            }
            let display = parts.join("\n");
            let structured = Value::Array(parts.into_iter().map(Value::String).collect());
            return Ok(DecodedValue {
                display,
                is_null: false,
                structured: Some(structured),
                truncated,
            });
        }
        let Some(width) = array_element_width(element) else {
            return Ok(DecodedValue {
                display: binary_display(slice),
                is_null: false,
                structured: None,
                truncated: false,
            });
        };
        let mut parts = Vec::new();
        let mut values = Vec::new();
        let mut truncated = false;
        for chunk in slice.chunks_exact(width) {
            if values.len() >= MAX_ARRAY_ELEMENTS {
                truncated = true;
                break;
            }
            let decoded = decode_value_slice(chunk, element)?;
            if decoded.truncated {
                truncated = true;
            }
            let structured = decoded
                .structured
                .unwrap_or_else(|| Value::String(decoded.display.clone()));
            values.push(structured);
            parts.push(decoded.display);
        }
        return Ok(DecodedValue {
            display: parts.join(";"),
            is_null: false,
            structured: Some(Value::Array(values)),
            truncated,
        });
    }
    match type_id {
        0x00 => Ok(DecodedValue {
            display: String::new(),
            is_null: true,
            structured: Some(Value::Null),
            truncated: false,
        }),
        0x01 => {
            let display = decode_wstring(slice);
            Ok(DecodedValue {
                display: display.clone(),
                is_null: false,
                structured: Some(Value::String(display)),
                truncated: false,
            })
        }
        0x02 => {
            let display = decode_ansi(slice);
            Ok(DecodedValue {
                display: display.clone(),
                is_null: false,
                structured: Some(Value::String(display)),
                truncated: false,
            })
        }
        0x03 => {
            let byte = *slice
                .first()
                .ok_or_else(|| "evtx: truncated Int8 value".to_string())?;
            let value = byte as i8;
            Ok(DecodedValue {
                display: value.to_string(),
                is_null: false,
                structured: Some(Value::from(i64::from(value))),
                truncated: false,
            })
        }
        0x04 => {
            let byte = *slice
                .first()
                .ok_or_else(|| "evtx: truncated UInt8 value".to_string())?;
            Ok(DecodedValue {
                display: byte.to_string(),
                is_null: false,
                structured: Some(Value::from(u64::from(byte))),
                truncated: false,
            })
        }
        0x05 => {
            let raw = slice
                .get(..2)
                .ok_or_else(|| "evtx: truncated Int16 value".to_string())?;
            let value = i16::from_le_bytes([raw[0], raw[1]]);
            Ok(DecodedValue {
                display: value.to_string(),
                is_null: false,
                structured: Some(Value::from(i64::from(value))),
                truncated: false,
            })
        }
        0x06 => {
            let raw = slice
                .get(..2)
                .ok_or_else(|| "evtx: truncated UInt16 value".to_string())?;
            let value = u16::from_le_bytes([raw[0], raw[1]]);
            Ok(DecodedValue {
                display: value.to_string(),
                is_null: false,
                structured: Some(Value::from(u64::from(value))),
                truncated: false,
            })
        }
        0x07 => {
            let raw = slice
                .get(..4)
                .ok_or_else(|| "evtx: truncated Int32 value".to_string())?;
            let value = i32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
            Ok(DecodedValue {
                display: value.to_string(),
                is_null: false,
                structured: Some(Value::from(i64::from(value))),
                truncated: false,
            })
        }
        0x08 => {
            let raw = slice
                .get(..4)
                .ok_or_else(|| "evtx: truncated UInt32 value".to_string())?;
            let value = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
            Ok(DecodedValue {
                display: value.to_string(),
                is_null: false,
                structured: Some(Value::from(u64::from(value))),
                truncated: false,
            })
        }
        0x09 => {
            let raw = slice
                .get(..8)
                .ok_or_else(|| "evtx: truncated Int64 value".to_string())?;
            let value = i64::from_le_bytes([
                raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
            ]);
            Ok(DecodedValue {
                display: value.to_string(),
                is_null: false,
                structured: Some(Value::from(value)),
                truncated: false,
            })
        }
        0x0a => {
            let raw = slice
                .get(..8)
                .ok_or_else(|| "evtx: truncated UInt64 value".to_string())?;
            let value = u64::from_le_bytes([
                raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
            ]);
            Ok(DecodedValue {
                display: value.to_string(),
                is_null: false,
                structured: Some(Value::from(value)),
                truncated: false,
            })
        }
        0x0b => {
            let raw = slice
                .get(..4)
                .ok_or_else(|| "evtx: truncated Real32 value".to_string())?;
            let bits = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
            Ok(DecodedValue {
                display: format_float_32(bits),
                is_null: false,
                structured: Some(json_float32_value(bits)),
                truncated: false,
            })
        }
        0x0c => {
            let raw = slice
                .get(..8)
                .ok_or_else(|| "evtx: truncated Real64 value".to_string())?;
            let bits = u64::from_le_bytes([
                raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
            ]);
            Ok(DecodedValue {
                display: format_float_64(bits),
                is_null: false,
                structured: Some(json_float64_value(bits)),
                truncated: false,
            })
        }
        0x0d => {
            let value = if let Some(raw) = slice.get(..4) {
                u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]) != 0
            } else if let Some(byte) = slice.first() {
                *byte != 0
            } else {
                return Err("evtx: truncated Boolean value".to_string());
            };
            Ok(DecodedValue {
                display: if value { "true" } else { "false" }.to_string(),
                is_null: false,
                structured: Some(Value::Bool(value)),
                truncated: false,
            })
        }
        0x0e => Ok(DecodedValue {
            display: binary_display(slice),
            is_null: false,
            structured: None,
            truncated: false,
        }),
        0x0f => {
            let display = format_guid(slice).unwrap_or_else(|| binary_display(slice));
            Ok(DecodedValue {
                display: display.clone(),
                is_null: false,
                structured: Some(Value::String(display)),
                truncated: false,
            })
        }
        0x10 => {
            if let Some(raw) = slice.get(..8) {
                let value = u64::from_le_bytes([
                    raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
                ]);
                Ok(DecodedValue {
                    display: value.to_string(),
                    is_null: false,
                    structured: Some(Value::from(value)),
                    truncated: false,
                })
            } else if let Some(raw) = slice.get(..4) {
                let value = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
                Ok(DecodedValue {
                    display: value.to_string(),
                    is_null: false,
                    structured: Some(Value::from(u64::from(value))),
                    truncated: false,
                })
            } else {
                Err("evtx: truncated Size value".to_string())
            }
        }
        0x11 => {
            let raw = slice
                .get(..8)
                .ok_or_else(|| "evtx: truncated FILETIME value".to_string())?;
            let filetime = u64::from_le_bytes([
                raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
            ]);
            let display = filetime_to_iso(filetime).unwrap_or_default();
            Ok(DecodedValue {
                display: display.clone(),
                is_null: false,
                structured: Some(Value::String(display)),
                truncated: false,
            })
        }
        0x12 => {
            let display = format_systemtime(slice).unwrap_or_default();
            Ok(DecodedValue {
                display: display.clone(),
                is_null: false,
                structured: Some(Value::String(display)),
                truncated: false,
            })
        }
        0x13 => {
            let display = format_sid(slice)?;
            Ok(DecodedValue {
                display: display.clone(),
                is_null: false,
                structured: Some(Value::String(display)),
                truncated: false,
            })
        }
        0x14 => {
            let raw = slice
                .get(..4)
                .ok_or_else(|| "evtx: truncated HexInt32 value".to_string())?;
            let value = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
            Ok(DecodedValue {
                display: format!("0x{value:08x}"),
                is_null: false,
                structured: Some(Value::from(u64::from(value))),
                truncated: false,
            })
        }
        0x15 => {
            let raw = slice
                .get(..8)
                .ok_or_else(|| "evtx: truncated HexInt64 value".to_string())?;
            let value = u64::from_le_bytes([
                raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7],
            ]);
            Ok(DecodedValue {
                display: format!("0x{value:016x}"),
                is_null: false,
                structured: Some(Value::from(value)),
                truncated: false,
            })
        }
        0x21 => Ok(DecodedValue {
            display: String::new(),
            is_null: false,
            structured: None,
            truncated: false,
        }),
        _ => Ok(DecodedValue {
            display: binary_display(slice),
            is_null: false,
            structured: None,
            truncated: false,
        }),
    }
}

fn decode_variant(
    data: &[u8],
    pos: usize,
    limit: usize,
    type_id: u8,
    size: Option<usize>,
) -> Result<(DecodedValue, usize), String> {
    if let Some(length) = size {
        let end = pos
            .checked_add(length)
            .ok_or_else(|| "evtx: variant size overflow".to_string())?;
        if end > limit || end > data.len() {
            return Err("evtx: variant exceeds buffer".to_string());
        }
        let slice = data
            .get(pos..end)
            .ok_or_else(|| "evtx: truncated variant".to_string())?;
        let decoded = decode_value_slice(slice, type_id)?;
        return Ok((decoded, length));
    }
    match type_id {
        0x01 => {
            let count = usize::from(
                read_u16(data, pos).ok_or_else(|| "evtx: truncated WSTRING length".to_string())?,
            );
            let byte_len = count
                .checked_mul(2)
                .ok_or_else(|| "evtx: WSTRING length overflow".to_string())?;
            let start = pos
                .checked_add(2)
                .ok_or_else(|| "evtx: WSTRING offset overflow".to_string())?;
            let end = start
                .checked_add(byte_len)
                .ok_or_else(|| "evtx: WSTRING end overflow".to_string())?;
            if end > limit || end > data.len() {
                return Err("evtx: truncated WSTRING value".to_string());
            }
            let slice = data
                .get(start..end)
                .ok_or_else(|| "evtx: truncated WSTRING value".to_string())?;
            let display = decode_wstring(slice);
            Ok((
                DecodedValue {
                    display: display.clone(),
                    is_null: false,
                    structured: Some(Value::String(display)),
                    truncated: false,
                },
                2 + byte_len,
            ))
        }
        0x02 => {
            let count = usize::from(
                read_u16(data, pos).ok_or_else(|| "evtx: truncated STRING length".to_string())?,
            );
            let start = pos
                .checked_add(2)
                .ok_or_else(|| "evtx: STRING offset overflow".to_string())?;
            let end = start
                .checked_add(count)
                .ok_or_else(|| "evtx: STRING end overflow".to_string())?;
            if end > limit || end > data.len() {
                return Err("evtx: truncated STRING value".to_string());
            }
            let slice = data
                .get(start..end)
                .ok_or_else(|| "evtx: truncated STRING value".to_string())?;
            let display = decode_ansi(slice);
            Ok((
                DecodedValue {
                    display: display.clone(),
                    is_null: false,
                    structured: Some(Value::String(display)),
                    truncated: false,
                },
                2 + count,
            ))
        }
        0x0e => {
            let count = read_u32(data, pos)
                .ok_or_else(|| "evtx: truncated BINARY length".to_string())?
                as usize;
            let start = pos
                .checked_add(4)
                .ok_or_else(|| "evtx: BINARY offset overflow".to_string())?;
            let end = start
                .checked_add(count)
                .ok_or_else(|| "evtx: BINARY end overflow".to_string())?;
            if end > limit || end > data.len() {
                return Err("evtx: truncated BINARY value".to_string());
            }
            let slice = data
                .get(start..end)
                .ok_or_else(|| "evtx: truncated BINARY value".to_string())?;
            Ok((
                DecodedValue {
                    display: binary_display(slice),
                    is_null: false,
                    structured: None,
                    truncated: false,
                },
                4 + count,
            ))
        }
        0x13 => {
            let header = data
                .get(pos..pos.saturating_add(8))
                .filter(|_| pos.saturating_add(8) <= limit)
                .ok_or_else(|| "evtx: truncated SID value".to_string())?;
            let count = usize::from(header[1]);
            let total = 8usize
                .checked_add(count.saturating_mul(4))
                .ok_or_else(|| "evtx: SID size overflow".to_string())?;
            let end = pos
                .checked_add(total)
                .ok_or_else(|| "evtx: SID end overflow".to_string())?;
            if end > limit || end > data.len() {
                return Err("evtx: truncated SID value".to_string());
            }
            let slice = data
                .get(pos..end)
                .ok_or_else(|| "evtx: truncated SID value".to_string())?;
            let display = format_sid(slice)?;
            Ok((
                DecodedValue {
                    display: display.clone(),
                    is_null: false,
                    structured: Some(Value::String(display)),
                    truncated: false,
                },
                total,
            ))
        }
        0x21 => Err("evtx: nested BinXML literal is not decoded".to_string()),
        other if other & 0x80 != 0 => Err("evtx: array literal requires a size".to_string()),
        other => {
            let width = fixed_width(other)
                .ok_or_else(|| format!("evtx: unsupported BinXML value type 0x{other:02x}"))?;
            let end = pos
                .checked_add(width)
                .ok_or_else(|| "evtx: variant width overflow".to_string())?;
            if end > limit || end > data.len() {
                return Err("evtx: truncated BinXML value".to_string());
            }
            let slice = data
                .get(pos..end)
                .ok_or_else(|| "evtx: truncated BinXML value".to_string())?;
            let decoded = decode_value_slice(slice, other)?;
            Ok((decoded, width))
        }
    }
}

#[derive(Debug)]
struct SubValue {
    display: String,
    is_null: bool,
    structured: Option<Value>,
    kind: Option<&'static str>,
}

#[derive(Clone)]
struct XmlNode {
    name: String,
    attrs: Vec<(String, String)>,
    text: String,
    children: Vec<XmlNode>,
    structured: Vec<(String, Value)>,
}

impl XmlNode {
    fn structured_value(&self, kind: &str) -> Option<&Value> {
        self.structured
            .iter()
            .find(|(name, _)| name == kind)
            .map(|(_, value)| value)
    }
}

#[derive(Default)]
struct BinXmlBudget {
    tokens: usize,
    nodes: usize,
    substitutions: usize,
}

fn parse_name_at(chunk: &[u8], offset: usize) -> Result<String, String> {
    let header_end = offset
        .checked_add(8)
        .filter(|&end| end <= chunk.len())
        .ok_or_else(|| "evtx: truncated BinXML name".to_string())?;
    let length = usize::from(
        read_u16(chunk, offset + 6).ok_or_else(|| "evtx: truncated BinXML name".to_string())?,
    );
    if length > MAX_NAME_CHARS {
        return Err("evtx: BinXML name exceeds limit".to_string());
    }
    let end = header_end
        .checked_add(length.saturating_mul(2))
        .ok_or_else(|| "evtx: BinXML name overflow".to_string())?;
    if end > chunk.len() {
        return Err("evtx: truncated BinXML name string".to_string());
    }
    let units: Vec<u16> = chunk
        .get(header_end..end)
        .ok_or_else(|| "evtx: truncated BinXML name string".to_string())?
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .collect();
    Ok(String::from_utf16_lossy(&units))
}

struct TokenDecoder<'a> {
    chunk: &'a [u8],
    subs: &'a [SubValue],
    pos: usize,
    end: usize,
    budget: &'a mut BinXmlBudget,
    strings_truncated: bool,
    stack: Vec<XmlNode>,
    roots: Vec<XmlNode>,
}

impl<'a> TokenDecoder<'a> {
    fn new(
        chunk: &'a [u8],
        start: usize,
        end: usize,
        subs: &'a [SubValue],
        budget: &'a mut BinXmlBudget,
    ) -> Self {
        Self {
            chunk,
            subs,
            pos: start,
            end,
            budget,
            strings_truncated: false,
            stack: Vec::new(),
            roots: Vec::new(),
        }
    }

    fn record_structured(&mut self, kind: &str, value: Value) {
        if let Some(node) = self.stack.last_mut()
            && !node.structured.iter().any(|(name, _)| name == kind)
        {
            node.structured.push((kind.to_string(), value));
        }
    }

    fn inline_name(&mut self, inline_start: usize) -> Result<(String, usize), String> {
        inline_start
            .checked_add(8)
            .filter(|&end| end <= self.end)
            .ok_or_else(|| "evtx: truncated inline BinXML name".to_string())?;
        let length = usize::from(
            read_u16(self.chunk, inline_start + 6)
                .ok_or_else(|| "evtx: truncated inline BinXML name".to_string())?,
        );
        if length > MAX_NAME_CHARS {
            return Err("evtx: BinXML name exceeds limit".to_string());
        }
        let consumed = 8usize
            .checked_add(length.saturating_mul(2))
            .and_then(|value| value.checked_add(2))
            .ok_or_else(|| "evtx: BinXML name overflow".to_string())?;
        let end = inline_start
            .checked_add(consumed)
            .ok_or_else(|| "evtx: BinXML name overflow".to_string())?;
        if end > self.end {
            return Err("evtx: truncated inline BinXML name".to_string());
        }
        let name = parse_name_at(self.chunk, inline_start)?;
        Ok((name, consumed))
    }

    fn consume_name(
        &mut self,
        token_pos: usize,
        name_offset: u32,
        inline_start: usize,
    ) -> Result<(String, usize), String> {
        if (name_offset as usize) > token_pos {
            self.inline_name(inline_start)
        } else {
            Ok((parse_name_at(self.chunk, name_offset as usize)?, 0))
        }
    }

    fn append_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        if let Some(node) = self.stack.last_mut() {
            let current = node.text.chars().count();
            if current >= MAX_TEXT_CHARS {
                self.strings_truncated = true;
                return;
            }
            let remaining = MAX_TEXT_CHARS - current;
            let mut added = 0usize;
            for ch in text.chars().take(remaining) {
                node.text.push(ch);
                added += 1;
            }
            if text.chars().count() > added {
                self.strings_truncated = true;
            }
        }
    }

    fn pop_node(&mut self) {
        if let Some(node) = self.stack.pop() {
            if let Some(parent) = self.stack.last_mut() {
                parent.children.push(node);
            } else {
                self.roots.push(node);
            }
        }
    }

    fn open_element(&mut self, token: u8) -> Result<(), String> {
        let token_pos = self.pos;
        let mut header_len = 11usize;
        if token & 0x40 != 0 {
            header_len = header_len
                .checked_add(4)
                .ok_or_else(|| "evtx: BinXML element header overflow".to_string())?;
        }
        let header_end = token_pos
            .checked_add(header_len)
            .filter(|&end| end <= self.end)
            .ok_or_else(|| "evtx: truncated BinXML element".to_string())?;
        let name_offset = read_u32(self.chunk, token_pos + 7)
            .ok_or_else(|| "evtx: truncated BinXML element name offset".to_string())?;
        let (name, consumed) = self.consume_name(token_pos, name_offset, header_end)?;
        let new_pos = header_end
            .checked_add(consumed)
            .filter(|&end| end <= self.end)
            .ok_or_else(|| "evtx: truncated inline BinXML name".to_string())?;
        if self.stack.len() >= MAX_XML_DEPTH {
            return Err("evtx: BinXML nesting exceeds limit".to_string());
        }
        if self.budget.nodes >= MAX_XML_NODES {
            return Err("evtx: BinXML node count exceeds limit".to_string());
        }
        self.budget.nodes += 1;
        self.pos = new_pos;
        self.stack.push(XmlNode {
            name,
            attrs: Vec::new(),
            text: String::new(),
            children: Vec::new(),
            structured: Vec::new(),
        });
        Ok(())
    }

    fn parse_value_expression(&mut self) -> Result<String, String> {
        let token_pos = self.pos;
        let token = *self
            .chunk
            .get(token_pos)
            .ok_or_else(|| "evtx: truncated BinXML value expression".to_string())?;
        let low = token & 0x0F;
        match low {
            0x05 => {
                let type_id = *self
                    .chunk
                    .get(token_pos + 1)
                    .ok_or_else(|| "evtx: truncated BinXML value type".to_string())?;
                let (decoded, consumed) =
                    decode_variant(self.chunk, token_pos + 2, self.end, type_id, None)?;
                self.pos = token_pos
                    .checked_add(2)
                    .and_then(|value| value.checked_add(consumed))
                    .ok_or_else(|| "evtx: BinXML value offset overflow".to_string())?;
                if decoded.truncated {
                    self.strings_truncated = true;
                }
                let (text, truncated) = truncate_string(decoded.display, MAX_STRING_CHARS);
                if truncated {
                    self.strings_truncated = true;
                }
                Ok(text)
            }
            0x0D | 0x0E => {
                if token_pos.checked_add(4).is_none_or(|end| end > self.end) {
                    return Err("evtx: truncated BinXML substitution".to_string());
                }
                let index = usize::from(read_u16(self.chunk, token_pos + 1).unwrap_or(0));
                let optional = low == 0x0E;
                self.pos = token_pos + 4;
                match self.subs.get(index) {
                    Some(sub) if optional && sub.is_null => Ok(String::new()),
                    Some(sub) => Ok(sub.display.clone()),
                    None => Ok(String::new()),
                }
            }
            0x08 => {
                if token_pos.checked_add(3).is_none_or(|end| end > self.end) {
                    return Err("evtx: truncated BinXML character reference".to_string());
                }
                let value = read_u16(self.chunk, token_pos + 1).unwrap_or(0);
                self.pos = token_pos + 3;
                Ok(char::from_u32(u32::from(value))
                    .unwrap_or('\u{FFFD}')
                    .to_string())
            }
            0x07 => self.parse_cdata(),
            0x09 => {
                let header_end = token_pos
                    .checked_add(5)
                    .filter(|&end| end <= self.end)
                    .ok_or_else(|| "evtx: truncated BinXML entity reference".to_string())?;
                let name_offset = read_u32(self.chunk, token_pos + 1).unwrap_or(0);
                let (name, consumed) = self.consume_name(token_pos, name_offset, header_end)?;
                self.pos = header_end
                    .checked_add(consumed)
                    .filter(|&end| end <= self.end)
                    .ok_or_else(|| "evtx: truncated BinXML entity name".to_string())?;
                Ok(entity_text(&name).to_string())
            }
            _ => Err(format!(
                "evtx: unsupported BinXML attribute value token 0x{token:02x}"
            )),
        }
    }

    fn parse_attribute(&mut self) -> Result<(), String> {
        let token_pos = self.pos;
        let header_end = token_pos
            .checked_add(5)
            .filter(|&end| end <= self.end)
            .ok_or_else(|| "evtx: truncated BinXML attribute".to_string())?;
        let name_offset = read_u32(self.chunk, token_pos + 1)
            .ok_or_else(|| "evtx: truncated BinXML attribute name offset".to_string())?;
        let (name, consumed) = self.consume_name(token_pos, name_offset, header_end)?;
        self.pos = header_end
            .checked_add(consumed)
            .filter(|&end| end <= self.end)
            .ok_or_else(|| "evtx: truncated BinXML attribute name".to_string())?;
        let value = self.parse_value_expression()?;
        if let Some(node) = self.stack.last_mut() {
            node.attrs.push((name, value));
        }
        Ok(())
    }

    fn parse_cdata(&mut self) -> Result<String, String> {
        let token_pos = self.pos;
        let header_end = token_pos
            .checked_add(3)
            .filter(|&end| end <= self.end)
            .ok_or_else(|| "evtx: truncated BinXML CDATA".to_string())?;
        let count = usize::from(read_u16(self.chunk, token_pos + 1).unwrap_or(0));
        let end = header_end
            .checked_add(count.saturating_mul(2))
            .filter(|&end| end <= self.end)
            .ok_or_else(|| "evtx: truncated BinXML CDATA text".to_string())?;
        let text = decode_utf16_units(
            self.chunk
                .get(header_end..end)
                .ok_or_else(|| "evtx: truncated BinXML CDATA text".to_string())?,
        );
        self.pos = end;
        Ok(text)
    }

    fn parse_entity_or_pi_name(&mut self) -> Result<String, String> {
        let token_pos = self.pos;
        let header_end = token_pos
            .checked_add(5)
            .filter(|&end| end <= self.end)
            .ok_or_else(|| "evtx: truncated BinXML reference".to_string())?;
        let name_offset = read_u32(self.chunk, token_pos + 1).unwrap_or(0);
        let (name, consumed) = self.consume_name(token_pos, name_offset, header_end)?;
        self.pos = header_end
            .checked_add(consumed)
            .filter(|&end| end <= self.end)
            .ok_or_else(|| "evtx: truncated BinXML reference name".to_string())?;
        Ok(name)
    }

    fn decode(mut self) -> Result<(Option<XmlNode>, bool), String> {
        while self.pos < self.end {
            self.budget.tokens += 1;
            if self.budget.tokens > MAX_BINXML_TOKENS {
                return Err("evtx: BinXML token count exceeds limit".to_string());
            }
            let token = *self
                .chunk
                .get(self.pos)
                .ok_or_else(|| "evtx: truncated BinXML token".to_string())?;
            let low = token & 0x0F;
            match low {
                0x0F => {
                    self.pos = self
                        .pos
                        .checked_add(4)
                        .filter(|&end| end <= self.end)
                        .ok_or_else(|| "evtx: truncated BinXML fragment header".to_string())?;
                }
                0x00 => {
                    self.pos += 1;
                    break;
                }
                0x01 => self.open_element(token)?,
                0x02 => {
                    self.pos += 1;
                }
                0x03 | 0x04 => {
                    self.pos += 1;
                    self.pop_node();
                }
                0x05 => {
                    let type_id = *self
                        .chunk
                        .get(self.pos + 1)
                        .ok_or_else(|| "evtx: truncated BinXML value type".to_string())?;
                    let (decoded, consumed) =
                        decode_variant(self.chunk, self.pos + 2, self.end, type_id, None)?;
                    self.pos = self
                        .pos
                        .checked_add(2)
                        .and_then(|value| value.checked_add(consumed))
                        .filter(|&end| end <= self.end)
                        .ok_or_else(|| "evtx: BinXML value exceeds template".to_string())?;
                    if decoded.truncated {
                        self.strings_truncated = true;
                    }
                    if type_id & 0x80 != 0
                        && let Some(structured) = decoded.structured.clone()
                    {
                        self.record_structured("array", structured);
                    }
                    let (text, truncated) = truncate_string(decoded.display, MAX_STRING_CHARS);
                    if truncated {
                        self.strings_truncated = true;
                    }
                    self.append_text(&text);
                }
                0x06 => self.parse_attribute()?,
                0x07 => {
                    let text = self.parse_cdata()?;
                    let (text, truncated) = truncate_string(text, MAX_STRING_CHARS);
                    if truncated {
                        self.strings_truncated = true;
                    }
                    self.append_text(&text);
                }
                0x08 => {
                    if self.pos.checked_add(3).is_none_or(|end| end > self.end) {
                        return Err("evtx: truncated BinXML character reference".to_string());
                    }
                    let value = read_u16(self.chunk, self.pos + 1).unwrap_or(0);
                    self.pos += 3;
                    let text = char::from_u32(u32::from(value))
                        .unwrap_or('\u{FFFD}')
                        .to_string();
                    self.append_text(&text);
                }
                0x09 => {
                    let name = self.parse_entity_or_pi_name()?;
                    let text = entity_text(&name).to_string();
                    self.append_text(&text);
                }
                0x0A => {
                    let _ = self.parse_entity_or_pi_name()?;
                }
                0x0B => {
                    if self.pos.checked_add(3).is_none_or(|end| end > self.end) {
                        return Err("evtx: truncated BinXML PI data".to_string());
                    }
                    let count = usize::from(read_u16(self.chunk, self.pos + 1).unwrap_or(0));
                    let end = self
                        .pos
                        .checked_add(3)
                        .and_then(|value| value.checked_add(count.saturating_mul(2)))
                        .filter(|&end| end <= self.end)
                        .ok_or_else(|| "evtx: truncated BinXML PI data".to_string())?;
                    self.pos = end;
                }
                0x0D | 0x0E => {
                    if self.pos.checked_add(4).is_none_or(|end| end > self.end) {
                        return Err("evtx: truncated BinXML substitution".to_string());
                    }
                    let index = usize::from(read_u16(self.chunk, self.pos + 1).unwrap_or(0));
                    let optional = low == 0x0E;
                    self.pos += 4;
                    if let Some(sub) = self.subs.get(index)
                        && !(optional && sub.is_null)
                    {
                        let display = sub.display.clone();
                        self.append_text(&display);
                        if let Some(kind) = sub.kind
                            && let Some(structured) = sub.structured.clone()
                        {
                            self.record_structured(kind, structured);
                        }
                    }
                }
                _ => {
                    return Err(format!("evtx: unsupported BinXML token 0x{token:02x}"));
                }
            }
        }
        if !self.stack.is_empty() {
            return Err("evtx: unclosed BinXML element".to_string());
        }
        let root = match self.roots.len() {
            0 => return Err("evtx: empty BinXML document".to_string()),
            1 => self.roots.pop(),
            _ => Some(XmlNode {
                name: "#document".to_string(),
                attrs: Vec::new(),
                text: String::new(),
                children: std::mem::take(&mut self.roots),
                structured: Vec::new(),
            }),
        };
        Ok((root, self.strings_truncated))
    }
}

fn entity_text(name: &str) -> &'static str {
    match name {
        "amp" => "&",
        "lt" => "<",
        "gt" => ">",
        "quot" => "\"",
        "apos" => "'",
        _ => "",
    }
}

fn collect_namespaces(node: &XmlNode, out: &mut BTreeMap<String, String>) {
    let mut stack = vec![node];
    while let Some(current) = stack.pop() {
        for (key, value) in &current.attrs {
            if key.eq_ignore_ascii_case("xmlns") {
                out.entry(String::new()).or_insert_with(|| value.clone());
            } else if key
                .get(..6)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("xmlns:"))
                && key.len() > 6
            {
                let prefix = &key[6..];
                out.entry(prefix.to_string())
                    .or_insert_with(|| value.clone());
            }
        }
        for child in &current.children {
            stack.push(child);
        }
    }
}

fn namespace_json(root: &XmlNode) -> (Value, Value) {
    let mut declarations = BTreeMap::new();
    collect_namespaces(root, &mut declarations);
    let mut namespaces = Map::new();
    let mut declaration_list = Vec::new();
    for (prefix, uri) in &declarations {
        let attribute = if prefix.is_empty() {
            "xmlns".to_string()
        } else {
            format!("xmlns:{prefix}")
        };
        namespaces.insert(attribute, Value::String(uri.clone()));
        declaration_list.push(json!({
            "prefix": prefix,
            "uri": uri,
        }));
    }
    (Value::Object(namespaces), Value::Array(declaration_list))
}

fn push_xml_limited(out: &mut String, text: &str, remaining: &mut usize, truncated: &mut bool) {
    for ch in text.chars() {
        if *remaining == 0 {
            *truncated = true;
            break;
        }
        out.push(ch);
        *remaining -= 1;
    }
}

fn push_xml_escaped(
    out: &mut String,
    text: &str,
    remaining: &mut usize,
    truncated: &mut bool,
    attribute: bool,
) {
    for ch in text.chars() {
        if *remaining == 0 {
            *truncated = true;
            break;
        }
        match ch {
            '&' => push_xml_limited(out, "&amp;", remaining, truncated),
            '<' => push_xml_limited(out, "&lt;", remaining, truncated),
            '>' => push_xml_limited(out, "&gt;", remaining, truncated),
            '"' if attribute => push_xml_limited(out, "&quot;", remaining, truncated),
            '\'' if attribute => push_xml_limited(out, "&apos;", remaining, truncated),
            other => push_xml_limited(out, &other.to_string(), remaining, truncated),
        }
        if *remaining == 0 {
            *truncated = true;
            break;
        }
    }
}

fn render_xml_into(node: &XmlNode, out: &mut String, remaining: &mut usize, truncated: &mut bool) {
    if node.name == "#document" {
        for child in &node.children {
            render_xml_into(child, out, remaining, truncated);
            if *remaining == 0 {
                *truncated = true;
                break;
            }
        }
        return;
    }
    push_xml_limited(out, "<", remaining, truncated);
    push_xml_limited(out, &node.name, remaining, truncated);
    for (key, value) in &node.attrs {
        push_xml_limited(out, " ", remaining, truncated);
        push_xml_limited(out, key, remaining, truncated);
        push_xml_limited(out, "=\"", remaining, truncated);
        push_xml_escaped(out, value, remaining, truncated, true);
        push_xml_limited(out, "\"", remaining, truncated);
    }
    if node.children.is_empty() && node.text.is_empty() {
        push_xml_limited(out, "/>", remaining, truncated);
        return;
    }
    push_xml_limited(out, ">", remaining, truncated);
    push_xml_escaped(out, &node.text, remaining, truncated, false);
    for child in &node.children {
        render_xml_into(child, out, remaining, truncated);
    }
    push_xml_limited(out, "</", remaining, truncated);
    push_xml_limited(out, &node.name, remaining, truncated);
    push_xml_limited(out, ">", remaining, truncated);
}

fn render_xml_node(node: &XmlNode, max_chars: usize) -> (String, bool) {
    let mut out = String::new();
    let mut remaining = max_chars;
    let mut truncated = false;
    render_xml_into(node, &mut out, &mut remaining, &mut truncated);
    (out, truncated)
}

fn parse_substitutions(
    chunk: &[u8],
    start: usize,
    end: usize,
    depth: usize,
    budget: &mut BinXmlBudget,
    strings_truncated: &mut bool,
) -> Result<Vec<SubValue>, String> {
    if depth > MAX_NESTED_BINXML_DEPTH {
        return Err("evtx: nested BinXML depth exceeds limit".to_string());
    }
    let header_end = start
        .checked_add(4)
        .filter(|&value| value <= end)
        .ok_or_else(|| "evtx: truncated substitution header".to_string())?;
    let count = read_u32(chunk, start)
        .ok_or_else(|| "evtx: truncated substitution count".to_string())? as usize;
    if count > MAX_SUBSTITUTIONS {
        return Err("evtx: substitution count exceeds limit".to_string());
    }
    budget.substitutions = budget
        .substitutions
        .checked_add(count)
        .ok_or_else(|| "evtx: substitution count overflow".to_string())?;
    if budget.substitutions > MAX_SUBSTITUTIONS {
        return Err("evtx: substitution count exceeds limit".to_string());
    }
    let descriptors_end = header_end
        .checked_add(count.saturating_mul(4))
        .filter(|&value| value <= end)
        .ok_or_else(|| "evtx: truncated substitution descriptors".to_string())?;
    let mut descriptors = Vec::with_capacity(count);
    for index in 0..count {
        let offset = header_end + index * 4;
        let size = usize::from(
            read_u16(chunk, offset).ok_or_else(|| "evtx: truncated descriptor".to_string())?,
        );
        let type_id = *chunk
            .get(offset + 2)
            .ok_or_else(|| "evtx: truncated descriptor type".to_string())?;
        descriptors.push((size, type_id));
    }
    let mut position = descriptors_end;
    let mut substitutions = Vec::with_capacity(count);
    for (size, type_id) in descriptors {
        let value_end = position
            .checked_add(size)
            .filter(|&value| value <= end)
            .ok_or_else(|| "evtx: substitution value exceeds record".to_string())?;
        if type_id == 0x21 {
            let (nested_root, nested_template_guid) = decode_binxml_fragment(
                chunk,
                position,
                value_end,
                depth + 1,
                budget,
                strings_truncated,
            )?;
            let (xml, render_truncated) = render_xml_node(&nested_root, MAX_STRING_CHARS);
            if render_truncated {
                *strings_truncated = true;
            }
            let (namespaces, declarations) = namespace_json(&nested_root);
            let structured = json!({
                "kind": "binxml",
                "xml": xml.clone(),
                "namespaces": namespaces,
                "namespace_declarations": declarations,
                "template_guid": nested_template_guid.map(Value::String).unwrap_or(Value::Null),
            });
            substitutions.push(SubValue {
                display: xml,
                is_null: false,
                structured: Some(structured),
                kind: Some("binxml"),
            });
        } else {
            let slice = chunk
                .get(position..value_end)
                .ok_or_else(|| "evtx: truncated substitution value".to_string())?;
            let decoded = decode_value_slice(slice, type_id)?;
            if decoded.truncated {
                *strings_truncated = true;
            }
            let (display, truncated) = truncate_string(decoded.display, MAX_STRING_CHARS);
            if truncated {
                *strings_truncated = true;
            }
            let is_array = type_id & 0x80 != 0;
            let structured = if is_array { decoded.structured } else { None };
            let kind = if is_array { Some("array") } else { None };
            substitutions.push(SubValue {
                display,
                is_null: decoded.is_null,
                structured,
                kind,
            });
        }
        position = value_end;
    }
    Ok(substitutions)
}

fn child_ci<'a>(node: &'a XmlNode, name: &str) -> Option<&'a XmlNode> {
    node.children
        .iter()
        .find(|child| child.name.eq_ignore_ascii_case(name))
}

fn attr_ci<'a>(node: &'a XmlNode, name: &str) -> Option<&'a str> {
    node.attrs
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

fn find_event(root: &XmlNode) -> Option<&XmlNode> {
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if node.name.eq_ignore_ascii_case("Event") {
            return Some(node);
        }
        for child in node.children.iter().rev() {
            stack.push(child);
        }
    }
    None
}

fn number_or_string(text: &str) -> Value {
    let trimmed = text.trim();
    if let Ok(value) = trimmed.parse::<u64>() {
        Value::from(value)
    } else if let Ok(value) = trimmed.parse::<i64>() {
        if value >= 0 {
            Value::from(value as u64)
        } else {
            Value::from(value)
        }
    } else {
        Value::String(trimmed.to_string())
    }
}

fn level_name(level: u64) -> Option<&'static str> {
    match level {
        0 => Some("LogAlways"),
        1 => Some("Critical"),
        2 => Some("Error"),
        3 => Some("Warning"),
        4 => Some("Information"),
        5 => Some("Verbose"),
        _ => None,
    }
}

fn put_string(map: &mut Map<String, Value>, key: &str, value: &str, truncated: &mut bool) {
    let (value, was_truncated) = truncate_string(value.to_string(), MAX_STRING_CHARS);
    if was_truncated {
        *truncated = true;
    }
    map.insert(key.to_string(), Value::String(value));
}

fn extract_system(event: &XmlNode, strings_truncated: &mut bool) -> Map<String, Value> {
    let mut system = Map::new();
    let Some(sys) = child_ci(event, "System") else {
        return system;
    };
    if let Some(provider) = child_ci(sys, "Provider") {
        for (attr, key) in [
            ("Name", "provider_name"),
            ("Guid", "provider_guid"),
            ("EventSourceName", "event_source_name"),
        ] {
            if let Some(value) = attr_ci(provider, attr) {
                put_string(&mut system, key, value, strings_truncated);
            }
        }
    }
    if let Some(node) = child_ci(sys, "EventID") {
        if let Some(qualifiers) = attr_ci(node, "Qualifiers") {
            put_string(
                &mut system,
                "event_id_qualifiers",
                qualifiers,
                strings_truncated,
            );
        }
        let value = node.text.trim();
        if !value.is_empty() {
            system.insert("event_id".to_string(), number_or_string(value));
        }
    }
    for (tag, key, numeric) in [
        ("Version", "version", true),
        ("Level", "level", true),
        ("Task", "task", true),
        ("Opcode", "opcode", true),
        ("EventRecordID", "record_id", true),
    ] {
        if let Some(node) = child_ci(sys, tag) {
            let value = node.text.trim();
            if !value.is_empty() {
                system.insert(
                    key.to_string(),
                    if numeric {
                        number_or_string(value)
                    } else {
                        Value::String(value.to_string())
                    },
                );
            }
        }
    }
    if let Some(level) = system.get("level").and_then(Value::as_u64)
        && let Some(name) = level_name(level)
    {
        system.insert("level_name".to_string(), Value::String(name.to_string()));
    }
    if let Some(node) = child_ci(sys, "Keywords") {
        let value = node.text.trim();
        if !value.is_empty() {
            put_string(&mut system, "keywords", value, strings_truncated);
        }
    }
    if let Some(node) = child_ci(sys, "TimeCreated")
        && let Some(value) = attr_ci(node, "SystemTime")
    {
        put_string(&mut system, "time_created", value, strings_truncated);
    }
    if let Some(node) = child_ci(sys, "Correlation") {
        for (attr, key) in [
            ("ActivityID", "activity_id"),
            ("RelatedActivityID", "related_activity_id"),
        ] {
            if let Some(value) = attr_ci(node, attr) {
                put_string(&mut system, key, value, strings_truncated);
            }
        }
    }
    if let Some(node) = child_ci(sys, "Execution") {
        for (attr, key) in [("ProcessID", "process_id"), ("ThreadID", "thread_id")] {
            if let Some(value) = attr_ci(node, attr) {
                system.insert(key.to_string(), number_or_string(value));
            }
        }
    }
    if let Some(node) = child_ci(sys, "Channel")
        && !node.text.trim().is_empty()
    {
        put_string(&mut system, "channel", node.text.trim(), strings_truncated);
    }
    if let Some(node) = child_ci(sys, "Computer")
        && !node.text.trim().is_empty()
    {
        put_string(&mut system, "computer", node.text.trim(), strings_truncated);
    }
    if let Some(node) = child_ci(sys, "Security")
        && let Some(value) = attr_ci(node, "UserID")
    {
        put_string(&mut system, "user_id", value, strings_truncated);
    }
    system
}

fn extra_attributes(node: &XmlNode, exclude: &str) -> Option<Map<String, Value>> {
    let mut attrs = Map::new();
    for (key, value) in &node.attrs {
        if key.eq_ignore_ascii_case(exclude) {
            continue;
        }
        attrs.insert(key.clone(), Value::String(value.clone()));
    }
    if attrs.is_empty() { None } else { Some(attrs) }
}

fn insert_structured_node_fields(item: &mut Map<String, Value>, node: &XmlNode) {
    if let Some(array) = node.structured_value("array") {
        item.insert("value_array".to_string(), array.clone());
        item.insert("is_array".to_string(), Value::Bool(true));
    }
    if let Some(binxml) = node.structured_value("binxml") {
        item.insert("nested_binxml".to_string(), binxml.clone());
    }
}

fn extract_event_data(event: &XmlNode, strings_truncated: &mut bool) -> Vec<Value> {
    let mut items = Vec::new();
    let Some(container) = child_ci(event, "EventData") else {
        return items;
    };
    for child in &container.children {
        if items.len() >= MAX_XML_NODES {
            *strings_truncated = true;
            break;
        }
        let (name, truncated) = truncate_string(
            attr_ci(child, "Name")
                .map(str::to_string)
                .unwrap_or_else(|| child.name.clone()),
            MAX_STRING_CHARS,
        );
        if truncated {
            *strings_truncated = true;
        }
        let (value, truncated) = truncate_string(child.text.clone(), MAX_STRING_CHARS);
        if truncated {
            *strings_truncated = true;
        }
        let mut item = Map::new();
        item.insert("name".to_string(), Value::String(name));
        item.insert("value".to_string(), Value::String(value));
        insert_structured_node_fields(&mut item, child);
        if let Some(attrs) = extra_attributes(child, "Name") {
            item.insert("attributes".to_string(), Value::Object(attrs));
        }
        items.push(Value::Object(item));
    }
    items
}

fn extract_user_data(event: &XmlNode, strings_truncated: &mut bool) -> Vec<Value> {
    let mut items = Vec::new();
    let Some(container) = child_ci(event, "UserData") else {
        return items;
    };
    let mut stack: Vec<(&XmlNode, String)> = container
        .children
        .iter()
        .rev()
        .map(|child| (child, child.name.clone()))
        .collect();
    while let Some((node, path)) = stack.pop() {
        if items.len() >= MAX_XML_NODES {
            *strings_truncated = true;
            break;
        }
        if node.children.is_empty() {
            let (name, truncated) = truncate_string(path, MAX_STRING_CHARS);
            if truncated {
                *strings_truncated = true;
            }
            let (value, truncated) = truncate_string(node.text.clone(), MAX_STRING_CHARS);
            if truncated {
                *strings_truncated = true;
            }
            let mut item = Map::new();
            item.insert("name".to_string(), Value::String(name));
            item.insert("value".to_string(), Value::String(value));
            insert_structured_node_fields(&mut item, node);
            if let Some(attrs) = extra_attributes(node, "") {
                item.insert("attributes".to_string(), Value::Object(attrs));
            }
            items.push(Value::Object(item));
        } else {
            for child in node.children.iter().rev() {
                let child_path = format!("{path}/{}", child.name);
                stack.push((child, child_path));
            }
        }
    }
    items
}

struct RecordExtract {
    system: Map<String, Value>,
    event_data: Vec<Value>,
    user_data: Vec<Value>,
    template_guid: Option<String>,
    namespaces: Map<String, Value>,
    namespace_declarations: Vec<Value>,
    strings_truncated: bool,
}

fn decode_binxml_fragment(
    chunk: &[u8],
    start: usize,
    end: usize,
    depth: usize,
    budget: &mut BinXmlBudget,
    strings_truncated: &mut bool,
) -> Result<(XmlNode, Option<String>), String> {
    if depth > MAX_NESTED_BINXML_DEPTH {
        return Err("evtx: nested BinXML depth exceeds limit".to_string());
    }
    if start >= end || end > chunk.len() {
        return Err("evtx: empty or truncated BinXML payload".to_string());
    }
    let mut template_guid = None;
    let mut substitutions = Vec::new();
    let mut token_start = start;
    let mut token_end = end;
    let mut header_pos = start;
    if chunk.get(header_pos).map(|byte| byte & 0x0F) == Some(0x0F) {
        header_pos = header_pos
            .checked_add(4)
            .filter(|&value| value <= end)
            .ok_or_else(|| "evtx: truncated BinXML fragment header".to_string())?;
    }
    if header_pos >= end {
        return Err("evtx: truncated BinXML token".to_string());
    }
    let first_token = *chunk
        .get(header_pos)
        .ok_or_else(|| "evtx: truncated BinXML token".to_string())?;
    if first_token & 0x0F == 0x0C {
        let instance_pos = header_pos;
        if instance_pos.checked_add(10).is_none_or(|value| value > end) {
            return Err("evtx: truncated template instance".to_string());
        }
        let template_offset = read_u32(chunk, instance_pos + 6)
            .ok_or_else(|| "evtx: truncated template offset".to_string())?
            as usize;
        let template_header_end = template_offset
            .checked_add(24)
            .filter(|&value| value <= chunk.len())
            .ok_or_else(|| "evtx: template offset out of range".to_string())?;
        let data_length = read_u32(chunk, template_offset + 20)
            .ok_or_else(|| "evtx: truncated template data length".to_string())?
            as usize;
        let template_start = template_header_end;
        let template_end = template_start
            .checked_add(data_length)
            .filter(|&value| value <= chunk.len())
            .ok_or_else(|| "evtx: template data out of range".to_string())?;
        template_guid = chunk
            .get(template_offset + 4..template_offset + 20)
            .and_then(format_guid);
        let resident = template_offset > instance_pos;
        let substitutions_pos = if resident {
            if template_offset != instance_pos.saturating_add(10) {
                return Err("evtx: non-contiguous resident template".to_string());
            }
            instance_pos
                .checked_add(10)
                .and_then(|value| value.checked_add(24))
                .and_then(|value| value.checked_add(data_length))
                .filter(|&value| value <= end)
                .ok_or_else(|| "evtx: resident template exceeds record".to_string())?
        } else {
            instance_pos
                .checked_add(10)
                .ok_or_else(|| "evtx: template instance offset overflow".to_string())?
        };
        substitutions = parse_substitutions(
            chunk,
            substitutions_pos,
            end,
            depth,
            budget,
            strings_truncated,
        )?;
        token_start = template_start;
        token_end = template_end;
    }
    let (root, decoded_truncated) = {
        let decoder = TokenDecoder::new(chunk, token_start, token_end, &substitutions, budget);
        decoder.decode()?
    };
    if decoded_truncated {
        *strings_truncated = true;
    }
    let root = root.ok_or_else(|| "evtx: empty BinXML document".to_string())?;
    Ok((root, template_guid))
}

fn extract_record(
    chunk: &[u8],
    record_offset: usize,
    record_size: usize,
) -> Result<RecordExtract, String> {
    let binxml_start = record_offset
        .checked_add(24)
        .ok_or_else(|| "evtx: record offset overflow".to_string())?;
    let binxml_end = record_offset
        .checked_add(record_size)
        .and_then(|value| value.checked_sub(4))
        .ok_or_else(|| "evtx: record size overflow".to_string())?;
    if binxml_start >= binxml_end || binxml_end > chunk.len() {
        return Err("evtx: empty or truncated BinXML payload".to_string());
    }
    let mut strings_truncated = false;
    let mut budget = BinXmlBudget::default();
    let (root, template_guid) = decode_binxml_fragment(
        chunk,
        binxml_start,
        binxml_end,
        0,
        &mut budget,
        &mut strings_truncated,
    )?;
    let event = find_event(&root).unwrap_or(&root);
    let system = extract_system(event, &mut strings_truncated);
    let event_data = extract_event_data(event, &mut strings_truncated);
    let user_data = extract_user_data(event, &mut strings_truncated);
    let (namespaces_value, declarations_value) = namespace_json(&root);
    let namespaces = match namespaces_value {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    let namespace_declarations = match declarations_value {
        Value::Array(list) => list,
        _ => Vec::new(),
    };
    Ok(RecordExtract {
        system,
        event_data,
        user_data,
        template_guid,
        namespaces,
        namespace_declarations,
        strings_truncated,
    })
}

fn parse_evtx(bytes: &[u8]) -> Result<Value, String> {
    if bytes.len() < FILE_HEADER_SIZE {
        return Err("evtx: truncated file header".to_string());
    }
    if !is_evtx_header(bytes) {
        return Err("evtx: invalid file header signature".to_string());
    }
    let first_chunk_number =
        read_u64(bytes, 8).ok_or_else(|| "evtx: truncated file header".to_string())?;
    let last_chunk_number =
        read_u64(bytes, 16).ok_or_else(|| "evtx: truncated file header".to_string())?;
    let next_record_identifier =
        read_u64(bytes, 24).ok_or_else(|| "evtx: truncated file header".to_string())?;
    let header_size =
        read_u32(bytes, 32).ok_or_else(|| "evtx: truncated file header".to_string())?;
    let minor_version =
        read_u16(bytes, 36).ok_or_else(|| "evtx: truncated file header".to_string())?;
    let major_version =
        read_u16(bytes, 38).ok_or_else(|| "evtx: truncated file header".to_string())?;
    if major_version != 3 {
        return Err(format!(
            "evtx: unsupported EVTX version {major_version}.{minor_version}"
        ));
    }
    let header_block_size =
        read_u16(bytes, 40).ok_or_else(|| "evtx: truncated file header".to_string())? as usize;
    if header_size < 128 || header_block_size < 128 || header_block_size > bytes.len() {
        return Err("evtx: invalid file header size fields".to_string());
    }
    let chunk_count =
        usize::from(read_u16(bytes, 42).ok_or_else(|| "evtx: truncated file header".to_string())?);
    if chunk_count > MAX_CHUNKS {
        return Err("evtx: chunk count exceeds limit".to_string());
    }
    let flags = read_u32(bytes, 120).ok_or_else(|| "evtx: truncated file header".to_string())?;
    let stored_checksum =
        read_u32(bytes, 124).ok_or_else(|| "evtx: truncated file header".to_string())?;
    let computed_checksum = crc32(&bytes[..120]);
    let mut chunks = Vec::with_capacity(chunk_count);
    let mut events = Vec::new();
    let mut total_records = 0usize;
    let mut decode_errors = 0usize;
    let mut events_truncated = false;
    let mut truncated = false;
    let mut strings_truncated = false;
    let mut first_record_id: Option<u64> = None;
    let mut last_record_id: Option<u64> = None;
    for chunk_index in 0..chunk_count {
        if chunk_index >= MAX_CHUNKS {
            truncated = true;
            break;
        }
        let chunk_start = header_block_size
            .checked_add(
                chunk_index
                    .checked_mul(CHUNK_SIZE)
                    .ok_or_else(|| "evtx: chunk offset overflow".to_string())?,
            )
            .ok_or_else(|| "evtx: chunk offset overflow".to_string())?;
        let chunk_end = chunk_start
            .checked_add(CHUNK_SIZE)
            .ok_or_else(|| "evtx: chunk end overflow".to_string())?;
        if chunk_end > bytes.len() {
            return Err("evtx: truncated chunk".to_string());
        }
        let chunk = bytes
            .get(chunk_start..chunk_end)
            .ok_or_else(|| "evtx: truncated chunk".to_string())?;
        if chunk.get(0..8) != Some(b"ElfChnk\0") {
            return Err(format!(
                "evtx: invalid chunk signature at index {chunk_index}"
            ));
        }
        let first_record_number = read_u64(chunk, 8).unwrap_or(0);
        let last_record_number = read_u64(chunk, 16).unwrap_or(0);
        let first_record_offset = read_u64(chunk, 24).unwrap_or(0);
        let last_record_offset = read_u64(chunk, 32).unwrap_or(0);
        let chunk_header_size = read_u32(chunk, 40).unwrap_or(0);
        let last_record_data_offset = read_u32(chunk, 44).unwrap_or(0);
        let free_space_offset = read_u32(chunk, 48).unwrap_or(0) as usize;
        let stored_data_checksum = read_u32(chunk, 52).unwrap_or(0);
        let stored_header_checksum = read_u32(chunk, 124).unwrap_or(0);
        if chunk_header_size < 128 || chunk_header_size as usize > CHUNK_HEADER_SIZE {
            return Err(format!(
                "evtx: invalid chunk header size at index {chunk_index}"
            ));
        }
        if !(CHUNK_HEADER_SIZE..=CHUNK_SIZE).contains(&free_space_offset) {
            return Err(format!(
                "evtx: invalid chunk free space offset at index {chunk_index}"
            ));
        }
        let mut header_crc_data = Vec::with_capacity(504);
        header_crc_data.extend_from_slice(&chunk[..120]);
        header_crc_data.extend_from_slice(&chunk[128..CHUNK_HEADER_SIZE]);
        let computed_header_checksum = crc32(&header_crc_data);
        let computed_data_checksum = crc32(&chunk[CHUNK_HEADER_SIZE..free_space_offset]);
        let mut record_position = CHUNK_HEADER_SIZE;
        let mut chunk_record_count = 0usize;
        while record_position < free_space_offset {
            if total_records >= MAX_RECORDS {
                truncated = true;
                break;
            }
            let remaining = free_space_offset.saturating_sub(record_position);
            if remaining < 28 {
                if chunk[record_position..free_space_offset]
                    .iter()
                    .all(|&byte| byte == 0)
                {
                    break;
                }
                return Err("evtx: truncated event record".to_string());
            }
            let signature = read_u32(chunk, record_position)
                .ok_or_else(|| "evtx: truncated event record".to_string())?;
            if signature == 0 {
                if chunk[record_position..free_space_offset]
                    .iter()
                    .all(|&byte| byte == 0)
                {
                    break;
                }
                return Err("evtx: invalid event record signature".to_string());
            }
            if signature != 0x0000_2A2A {
                return Err(format!(
                    "evtx: invalid event record signature 0x{signature:08x}"
                ));
            }
            let record_size = read_u32(chunk, record_position + 4)
                .ok_or_else(|| "evtx: truncated event record size".to_string())?
                as usize;
            if record_size < 28 || !record_size.is_multiple_of(4) {
                return Err("evtx: invalid event record size".to_string());
            }
            let record_end = record_position
                .checked_add(record_size)
                .ok_or_else(|| "evtx: event record size overflow".to_string())?;
            if record_end > free_space_offset {
                return Err("evtx: event record exceeds chunk data".to_string());
            }
            let trailing_size = read_u32(chunk, record_end - 4)
                .ok_or_else(|| "evtx: truncated event record trailing size".to_string())?;
            if trailing_size as usize != record_size {
                return Err("evtx: event record size copy mismatch".to_string());
            }
            let record_id = read_u64(chunk, record_position + 8)
                .ok_or_else(|| "evtx: truncated event record id".to_string())?;
            let written_time = read_u64(chunk, record_position + 16)
                .ok_or_else(|| "evtx: truncated event record timestamp".to_string())?;
            total_records += 1;
            chunk_record_count += 1;
            if first_record_id.is_none() {
                first_record_id = Some(record_id);
            }
            last_record_id = Some(record_id);
            if events.len() < MAX_EVENT_DETAILS {
                let binxml_slice = chunk
                    .get(record_position + 24..record_end - 4)
                    .ok_or_else(|| "evtx: truncated BinXML payload".to_string())?;
                let digest = sha256_hex(binxml_slice);
                match extract_record(chunk, record_position, record_size) {
                    Ok(extracted) => {
                        if extracted.strings_truncated {
                            strings_truncated = true;
                        }
                        let mut event = Map::new();
                        event.insert("record_id".to_string(), Value::from(record_id));
                        event.insert(
                            "written_time".to_string(),
                            filetime_to_iso(written_time)
                                .map(Value::String)
                                .unwrap_or(Value::Null),
                        );
                        event.insert("system".to_string(), Value::Object(extracted.system));
                        event.insert("event_data".to_string(), Value::Array(extracted.event_data));
                        event.insert("user_data".to_string(), Value::Array(extracted.user_data));
                        event.insert(
                            "namespaces".to_string(),
                            Value::Object(extracted.namespaces),
                        );
                        event.insert(
                            "namespace_declarations".to_string(),
                            Value::Array(extracted.namespace_declarations),
                        );
                        event.insert(
                            "template_guid".to_string(),
                            extracted
                                .template_guid
                                .map(Value::String)
                                .unwrap_or(Value::Null),
                        );
                        event.insert("binxml_sha256".to_string(), Value::String(digest));
                        events.push(Value::Object(event));
                    }
                    Err(error) => {
                        decode_errors += 1;
                        let mut event = Map::new();
                        event.insert("record_id".to_string(), Value::from(record_id));
                        event.insert(
                            "written_time".to_string(),
                            filetime_to_iso(written_time)
                                .map(Value::String)
                                .unwrap_or(Value::Null),
                        );
                        event.insert("system".to_string(), Value::Object(Map::new()));
                        event.insert("event_data".to_string(), Value::Array(Vec::new()));
                        event.insert("user_data".to_string(), Value::Array(Vec::new()));
                        event.insert("namespaces".to_string(), Value::Object(Map::new()));
                        event.insert(
                            "namespace_declarations".to_string(),
                            Value::Array(Vec::new()),
                        );
                        event.insert("template_guid".to_string(), Value::Null);
                        event.insert("binxml_sha256".to_string(), Value::String(digest));
                        event.insert("decode_error".to_string(), Value::String(error));
                        events.push(Value::Object(event));
                    }
                }
            } else {
                events_truncated = true;
            }
            record_position = record_end;
        }
        chunks.push(json!({
            "index": chunk_index as u64,
            "first_record_number": first_record_number,
            "last_record_number": last_record_number,
            "first_record_offset": first_record_offset,
            "last_record_offset": last_record_offset,
            "header_size": chunk_header_size,
            "last_record_data_offset": last_record_data_offset,
            "free_space_offset": free_space_offset as u64,
            "record_count": chunk_record_count as u64,
            "data_checksum_stored": stored_data_checksum,
            "data_checksum_computed": computed_data_checksum,
            "data_checksum_valid": stored_data_checksum == computed_data_checksum,
            "header_checksum_stored": stored_header_checksum,
            "header_checksum_computed": computed_header_checksum,
            "header_checksum_valid": stored_header_checksum == computed_header_checksum,
        }));
        if truncated {
            break;
        }
    }
    let header = json!({
        "signature": "ElfFile",
        "first_chunk_number": first_chunk_number,
        "last_chunk_number": last_chunk_number,
        "next_record_identifier": next_record_identifier,
        "header_size": header_size,
        "minor_version": minor_version,
        "major_version": major_version,
        "version": format!("{major_version}.{minor_version}"),
        "header_block_size": header_block_size as u64,
        "chunk_count": chunk_count as u64,
        "flags": flags,
        "dirty": flags & 0x1 != 0,
        "full": flags & 0x2 != 0,
        "checksum_stored": stored_checksum,
        "checksum_computed": computed_checksum,
        "checksum_valid": stored_checksum == computed_checksum,
    });
    Ok(json!({
        "format": "evtx",
        "header": header,
        "chunks": chunks,
        "events": events,
        "summary": {
            "chunk_count": chunks.len(),
            "record_count": total_records,
            "event_count": total_records,
            "event_detail_count": events.len(),
            "decode_errors": decode_errors,
            "first_record_id": first_record_id,
            "last_record_id": last_record_id,
            "events_truncated": events_truncated,
            "strings_truncated": strings_truncated,
            "truncated": truncated || events_truncated,
        },
        "limitations": {
            "binxml": "common template/fragment BinXML tokens, nested BinXML substitutions and namespace declarations are decoded with bounded depth/token caps",
            "arrays": "array substitutions keep flattened text and expose structured value_array fields",
            "property_rendering": "message/provider metadata are not decoded; only event record fields are compared",
        },
    }))
}

/// Parse a Windows Event Log (EVTX) file into a deterministic JSON model.
pub fn parse_evtx_file(bytes: &[u8]) -> Result<Value, String> {
    parse_evtx(bytes)
}

#[cfg(test)]
#[path = "../../tests/unit/diff/evtx.rs"]
mod tests;
