//! Bounded, panic-safe parser for DICOM Part 10 files and raw datasets.
//!
//! Supports explicit VR little/big endian and implicit VR little endian
//! datasets, bounded sequence/item traversal (defined and undefined lengths),
//! key metadata extraction, a bounded tag digest and uncompressed 8/16-bit
//! pixel statistics/histogram summaries.

use crate::diff::tensor_stats::{Endian, MAX_SAMPLED_ELEMENTS, ScalarType, summarize_raw};
use serde_json::{Map, Number, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt::Write as _;

const DICOM_MAGIC: &[u8; 4] = b"DICM";
const UNDEFINED_LEN: u32 = 0xFFFF_FFFF;
const MAX_DEPTH: usize = 16;
const MAX_ELEMENTS: usize = 200_000;
const MAX_SEQUENCE_ITEMS: usize = 10_000;
const MAX_TOTAL_SEQUENCE_ITEMS: usize = 100_000;
const MAX_PIXEL_FRAGMENTS: usize = 10_000;
const MAX_STORED_ELEMENTS: usize = 1024;
const MAX_STORED_SEQUENCE_ITEMS: usize = 64;
const MAX_DIGEST_BYTES: usize = 8 * 1024 * 1024;
const MAX_SEQUENCE_HASH_BYTES: usize = 4 * 1024 * 1024;
const MAX_KEY_STRING_BYTES: usize = 1024;
const MAX_ELEMENT_STRING_BYTES: usize = 256;
const MAX_INLINE_NUMERIC_VALUES: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Delimiter {
    None,
    Item,
    Sequence,
}

struct ElementHeader {
    vr: &'static str,
    header_len: usize,
    value_len: usize,
    undefined: bool,
}

struct DicomCtx {
    endian: Endian,
    explicit: bool,
    uncompressed: bool,
    element_count: usize,
    sequence_item_count: usize,
    stored_elements: usize,
    elements_truncated: bool,
    metadata: BTreeMap<String, Value>,
    pixel_data: Option<Value>,
    hasher: Sha256,
    digest_bytes_fed: usize,
}

impl DicomCtx {
    fn new() -> Self {
        Self {
            endian: Endian::Little,
            explicit: true,
            uncompressed: true,
            element_count: 0,
            sequence_item_count: 0,
            stored_elements: 0,
            elements_truncated: false,
            metadata: BTreeMap::new(),
            pixel_data: None,
            hasher: Sha256::new(),
            digest_bytes_fed: 0,
        }
    }

    fn feed_header(&mut self, group: u16, element: u16, vr: &str, length: u32) {
        self.hasher.update(group.to_be_bytes());
        self.hasher.update(element.to_be_bytes());
        let mut vr_bytes = [0u8; 2];
        let v = vr.as_bytes();
        if let Some(first) = v.first() {
            vr_bytes[0] = *first;
        }
        if let Some(second) = v.get(1) {
            vr_bytes[1] = *second;
        }
        self.hasher.update(vr_bytes);
        self.hasher.update(length.to_be_bytes());
    }

    fn feed_digest_bytes(&mut self, bytes: &[u8]) {
        if self.digest_bytes_fed >= MAX_DIGEST_BYTES {
            return;
        }
        let remaining = MAX_DIGEST_BYTES - self.digest_bytes_fed;
        let take = bytes.len().min(remaining);
        if let Some(slice) = bytes.get(..take) {
            self.hasher.update(slice);
            self.digest_bytes_fed += take;
        }
    }
}

fn is_known_vr(vr: &str) -> bool {
    matches!(
        vr,
        "AE" | "AS"
            | "AT"
            | "CS"
            | "DA"
            | "DS"
            | "DT"
            | "FL"
            | "FD"
            | "IS"
            | "LO"
            | "LT"
            | "OB"
            | "OD"
            | "OF"
            | "OL"
            | "OV"
            | "OW"
            | "PN"
            | "SH"
            | "SL"
            | "SQ"
            | "SS"
            | "ST"
            | "SV"
            | "TM"
            | "UC"
            | "UI"
            | "UL"
            | "UN"
            | "UR"
            | "US"
            | "UT"
            | "UV"
    )
}

fn parse_vr(bytes: [u8; 2]) -> Option<&'static str> {
    let vr = match &bytes {
        b"AE" => "AE",
        b"AS" => "AS",
        b"AT" => "AT",
        b"CS" => "CS",
        b"DA" => "DA",
        b"DS" => "DS",
        b"DT" => "DT",
        b"FL" => "FL",
        b"FD" => "FD",
        b"IS" => "IS",
        b"LO" => "LO",
        b"LT" => "LT",
        b"OB" => "OB",
        b"OD" => "OD",
        b"OF" => "OF",
        b"OL" => "OL",
        b"OV" => "OV",
        b"OW" => "OW",
        b"PN" => "PN",
        b"SH" => "SH",
        b"SL" => "SL",
        b"SQ" => "SQ",
        b"SS" => "SS",
        b"ST" => "ST",
        b"SV" => "SV",
        b"TM" => "TM",
        b"UC" => "UC",
        b"UI" => "UI",
        b"UL" => "UL",
        b"UN" => "UN",
        b"UR" => "UR",
        b"US" => "US",
        b"UT" => "UT",
        b"UV" => "UV",
        _ => return None,
    };
    is_known_vr(vr).then_some(vr)
}

fn needs_long_length(vr: &str) -> bool {
    matches!(
        vr,
        "OB" | "OD" | "OF" | "OL" | "OV" | "OW" | "SQ" | "SV" | "UC" | "UN" | "UR" | "UT" | "UV"
    )
}

fn is_string_vr(vr: &str) -> bool {
    matches!(
        vr,
        "AE" | "AS"
            | "CS"
            | "DA"
            | "DS"
            | "DT"
            | "IS"
            | "LO"
            | "LT"
            | "PN"
            | "SH"
            | "ST"
            | "TM"
            | "UC"
            | "UI"
            | "UR"
            | "UT"
    )
}

fn is_numeric_vr(vr: &str) -> bool {
    matches!(vr, "US" | "SS" | "UL" | "SL" | "UV" | "SV" | "FL" | "FD")
}

fn numeric_width(vr: &str) -> Option<usize> {
    match vr {
        "US" | "SS" => Some(2),
        "UL" | "SL" | "FL" => Some(4),
        "UV" | "SV" | "FD" => Some(8),
        _ => None,
    }
}

fn read_u16(data: &[u8], pos: usize, endian: Endian) -> Result<u16, String> {
    let end = pos
        .checked_add(2)
        .ok_or_else(|| "DICOM: offset overflow".to_string())?;
    let bytes = data
        .get(pos..end)
        .ok_or_else(|| "DICOM: truncated 16-bit field".to_string())?;
    Ok(match endian {
        Endian::Little => u16::from_le_bytes([bytes[0], bytes[1]]),
        Endian::Big => u16::from_be_bytes([bytes[0], bytes[1]]),
    })
}

fn read_u32(data: &[u8], pos: usize, endian: Endian) -> Result<u32, String> {
    let end = pos
        .checked_add(4)
        .ok_or_else(|| "DICOM: offset overflow".to_string())?;
    let bytes = data
        .get(pos..end)
        .ok_or_else(|| "DICOM: truncated 32-bit field".to_string())?;
    Ok(match endian {
        Endian::Little => u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
        Endian::Big => u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
    })
}

fn hex_digest(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn bounded_digest(data: &[u8], start: usize, end: usize, cap: usize) -> (String, bool) {
    let slice = data.get(start..end).unwrap_or(&[]);
    let take = slice.len().min(cap);
    let digest = Sha256::digest(slice.get(..take).unwrap_or(&[]));
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    (out, slice.len() > take)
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

fn implicit_vr(group: u16, element: u16) -> Option<&'static str> {
    let vr = match (group, element) {
        (0x0010, 0x0010) => "PN",
        (0x0010, 0x0020) => "LO",
        (0x0010, 0x0030) => "DA",
        (0x0010, 0x0040) => "CS",
        (0x0020, 0x000D) => "UI",
        (0x0020, 0x000E) => "UI",
        (0x0020, 0x0010) => "SH",
        (0x0020, 0x0013) => "IS",
        (0x0020, 0x0032) => "DS",
        (0x0020, 0x0037) => "DS",
        (0x0020, 0x9222) => "SQ",
        (0x0008, 0x0016) => "UI",
        (0x0008, 0x0018) => "UI",
        (0x0008, 0x0020) => "DA",
        (0x0008, 0x0021) => "DA",
        (0x0008, 0x0030) => "TM",
        (0x0008, 0x0031) => "TM",
        (0x0008, 0x0060) => "CS",
        (0x0008, 0x0070) => "LO",
        (0x0008, 0x1030) => "LO",
        (0x0008, 0x103E) => "LO",
        (0x0008, 0x1090) => "LO",
        (0x0008, 0x1110) => "SQ",
        (0x0008, 0x1111) => "SQ",
        (0x0008, 0x1115) => "SQ",
        (0x0008, 0x1120) => "SQ",
        (0x0008, 0x1140) => "SQ",
        (0x0008, 0x2112) => "SQ",
        (0x0008, 0x2218) => "SQ",
        (0x0008, 0x2228) => "SQ",
        (0x0010, 0x1002) => "SQ",
        (0x0018, 0x0050) => "DS",
        (0x0018, 0x0088) => "DS",
        (0x0028, 0x0002) => "US",
        (0x0028, 0x0004) => "CS",
        (0x0028, 0x0010) => "US",
        (0x0028, 0x0011) => "US",
        (0x0028, 0x0030) => "DS",
        (0x0028, 0x0100) => "US",
        (0x0028, 0x0101) => "US",
        (0x0028, 0x0102) => "US",
        (0x0028, 0x0103) => "US",
        (0x0040, 0x0008) => "SQ",
        (0x0040, 0x0100) => "SQ",
        (0x0040, 0x0260) => "SQ",
        (0x0040, 0x0275) => "SQ",
        (0x5200, 0x9229) => "SQ",
        (0x5200, 0x9230) => "SQ",
        (0x7FE0, 0x0010) => "OW",
        _ => return None,
    };
    Some(vr)
}

fn plausible_tag_group(group: u16) -> bool {
    group != 0x0000 && group != 0xFFFE && group != 0xFFFF && group <= 0x7FE0
}

fn metadata_key(group: u16, element: u16) -> Option<&'static str> {
    match (group, element) {
        (0x0010, 0x0010) => Some("patient_name"),
        (0x0010, 0x0020) => Some("patient_id"),
        (0x0010, 0x0030) => Some("patient_birth_date"),
        (0x0010, 0x0040) => Some("patient_sex"),
        (0x0020, 0x000D) => Some("study_instance_uid"),
        (0x0020, 0x000E) => Some("series_instance_uid"),
        (0x0020, 0x0013) => Some("instance_number"),
        (0x0020, 0x0032) => Some("image_position"),
        (0x0020, 0x0037) => Some("image_orientation"),
        (0x0008, 0x0016) => Some("sop_class_uid"),
        (0x0008, 0x0018) => Some("sop_instance_uid"),
        (0x0008, 0x0020) => Some("study_date"),
        (0x0008, 0x0021) => Some("series_date"),
        (0x0008, 0x0030) => Some("study_time"),
        (0x0008, 0x0031) => Some("series_time"),
        (0x0008, 0x0060) => Some("modality"),
        (0x0008, 0x0070) => Some("manufacturer"),
        (0x0008, 0x1030) => Some("study_description"),
        (0x0008, 0x103E) => Some("series_description"),
        (0x0008, 0x1090) => Some("manufacturer_model"),
        (0x0002, 0x0002) => Some("media_storage_sop_class_uid"),
        (0x0002, 0x0003) => Some("media_storage_sop_instance_uid"),
        (0x0002, 0x0010) => Some("transfer_syntax_uid"),
        (0x0018, 0x0050) => Some("slice_thickness"),
        (0x0018, 0x0088) => Some("spacing_between_slices"),
        (0x0028, 0x0002) => Some("samples_per_pixel"),
        (0x0028, 0x0004) => Some("photometric_interpretation"),
        (0x0028, 0x0010) => Some("rows"),
        (0x0028, 0x0011) => Some("columns"),
        (0x0028, 0x0030) => Some("pixel_spacing"),
        (0x0028, 0x0100) => Some("bits_allocated"),
        (0x0028, 0x0101) => Some("bits_stored"),
        (0x0028, 0x0102) => Some("high_bit"),
        (0x0028, 0x0103) => Some("pixel_representation"),
        _ => None,
    }
}

fn decode_dicom_string(bytes: &[u8], max_bytes: usize) -> (String, bool) {
    let trimmed = bytes
        .iter()
        .position(|byte| *byte == 0)
        .map(|index| bytes.get(..index).unwrap_or(bytes))
        .unwrap_or(bytes);
    let truncated = trimmed.len() > max_bytes;
    let limited = trimmed.get(..trimmed.len().min(max_bytes)).unwrap_or(&[]);
    let text = String::from_utf8_lossy(limited);
    let cleaned = text
        .trim_matches(|ch: char| ch == '\0' || ch == ' ' || ch == '\t' || ch == '\r' || ch == '\n');
    (cleaned.to_string(), truncated)
}

fn parse_f64_text(raw: &str) -> Option<f64> {
    let normalized = raw.replace(['D', 'd'], "E");
    normalized
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
}

fn decode_numeric_values(vr: &str, bytes: &[u8], endian: Endian) -> Vec<Value> {
    let Some(width) = numeric_width(vr) else {
        return Vec::new();
    };
    let count = bytes.len() / width;
    let mut values = Vec::with_capacity(count.min(MAX_INLINE_NUMERIC_VALUES));
    for index in 0..count {
        let offset = index * width;
        let Some(slice) = bytes.get(offset..offset + width) else {
            break;
        };
        let value = match vr {
            "US" => Value::from(match endian {
                Endian::Little => u16::from_le_bytes([slice[0], slice[1]]) as u64,
                Endian::Big => u16::from_be_bytes([slice[0], slice[1]]) as u64,
            }),
            "SS" => Value::from(match endian {
                Endian::Little => i16::from_le_bytes([slice[0], slice[1]]) as i64,
                Endian::Big => i16::from_be_bytes([slice[0], slice[1]]) as i64,
            }),
            "UL" => Value::from(match endian {
                Endian::Little => {
                    u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]) as u64
                }
                Endian::Big => u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]) as u64,
            }),
            "SL" => Value::from(match endian {
                Endian::Little => {
                    i32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]) as i64
                }
                Endian::Big => i32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]) as i64,
            }),
            "FL" => {
                let bits = match endian {
                    Endian::Little => u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]),
                    Endian::Big => u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]),
                };
                json_f64(f64::from(f32::from_bits(bits)))
            }
            "FD" => {
                let bits = match endian {
                    Endian::Little => u64::from_le_bytes([
                        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6],
                        slice[7],
                    ]),
                    Endian::Big => u64::from_be_bytes([
                        slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6],
                        slice[7],
                    ]),
                };
                json_f64(f64::from_bits(bits))
            }
            "UV" => {
                let mut array = [0u8; 8];
                array.copy_from_slice(slice);
                let value = match endian {
                    Endian::Little => u64::from_le_bytes(array),
                    Endian::Big => u64::from_be_bytes(array),
                };
                Value::from(value)
            }
            "SV" => {
                let mut array = [0u8; 8];
                array.copy_from_slice(slice);
                let value = match endian {
                    Endian::Little => i64::from_le_bytes(array),
                    Endian::Big => i64::from_be_bytes(array),
                };
                Value::from(value)
            }
            _ => Value::Null,
        };
        values.push(value);
    }
    values
}

fn decode_key_value(vr: &str, bytes: &[u8], endian: Endian) -> Option<Value> {
    if is_string_vr(vr) {
        let (text, truncated) = decode_dicom_string(bytes, MAX_KEY_STRING_BYTES);
        if vr == "DS" || vr == "IS" {
            if text.is_empty() {
                return Some(Value::String(String::new()));
            }
            let parts: Vec<&str> = text.split('\\').collect();
            let mut numbers = Vec::with_capacity(parts.len());
            let mut all_ok = true;
            for part in &parts {
                let part = part.trim();
                if vr == "IS" {
                    match part.parse::<i64>() {
                        Ok(value) => numbers.push(Value::from(value)),
                        Err(_) => {
                            all_ok = false;
                            break;
                        }
                    }
                } else {
                    match parse_f64_text(part) {
                        Some(value) => numbers.push(json_f64(value)),
                        None => {
                            all_ok = false;
                            break;
                        }
                    }
                }
            }
            if all_ok && !numbers.is_empty() {
                return Some(if numbers.len() == 1 {
                    numbers.remove(0)
                } else {
                    Value::Array(numbers)
                });
            }
        }
        if truncated {
            return Some(Value::String(text));
        }
        return Some(Value::String(text));
    }
    if is_numeric_vr(vr) {
        let values = decode_numeric_values(vr, bytes, endian);
        if values.is_empty() {
            return Some(Value::Null);
        }
        return Some(if values.len() == 1 {
            values.into_iter().next().unwrap_or(Value::Null)
        } else {
            Value::Array(values)
        });
    }
    None
}

fn scalar_summary(vr: &str, bytes: &[u8], endian: Endian) -> Value {
    if is_string_vr(vr) {
        let (text, truncated) = decode_dicom_string(bytes, MAX_ELEMENT_STRING_BYTES);
        if truncated || bytes.len() > MAX_ELEMENT_STRING_BYTES {
            let mut object = Map::new();
            object.insert("prefix".to_string(), Value::String(text));
            object.insert("bytes".to_string(), Value::from(bytes.len() as u64));
            object.insert("sha256".to_string(), Value::String(hex_digest(bytes)));
            object.insert("truncated".to_string(), Value::Bool(true));
            return Value::Object(object);
        }
        return Value::String(text);
    }
    if is_numeric_vr(vr) {
        let Some(width) = numeric_width(vr) else {
            return Value::Null;
        };
        let count = bytes.len() / width;
        if count == 0 {
            return Value::Null;
        }
        let remainder = bytes.len() % width;
        if count > MAX_INLINE_NUMERIC_VALUES || remainder != 0 {
            let mut object = Map::new();
            object.insert("count".to_string(), Value::from(count as u64));
            object.insert("bytes".to_string(), Value::from(bytes.len() as u64));
            object.insert("sha256".to_string(), Value::String(hex_digest(bytes)));
            if remainder != 0 {
                object.insert("trailing_bytes".to_string(), Value::from(remainder as u64));
            }
            return Value::Object(object);
        }
        let values = decode_numeric_values(vr, bytes, endian);
        return if values.len() == 1 {
            values.into_iter().next().unwrap_or(Value::Null)
        } else {
            Value::Array(values)
        };
    }
    if vr == "AT" {
        let count = bytes.len() / 4;
        let mut tags = Vec::with_capacity(count.min(16));
        for index in 0..count.min(16) {
            let offset = index * 4;
            if let Some(slice) = bytes.get(offset..offset + 4) {
                let group = read_u16(slice, 0, endian).unwrap_or(0);
                let element = read_u16(slice, 2, endian).unwrap_or(0);
                tags.push(Value::String(format!("{group:04X},{element:04X}")));
            }
        }
        return Value::Array(tags);
    }
    let mut object = Map::new();
    object.insert("bytes".to_string(), Value::from(bytes.len() as u64));
    object.insert("sha256".to_string(), Value::String(hex_digest(bytes)));
    if bytes.len() <= 16 {
        let mut hex = String::with_capacity(bytes.len() * 2);
        for byte in bytes {
            let _ = write!(hex, "{byte:02x}");
        }
        object.insert("hex".to_string(), Value::String(hex));
    }
    Value::Object(object)
}

fn read_element_header(
    data: &[u8],
    pos: usize,
    end: usize,
    ctx: &DicomCtx,
) -> Result<ElementHeader, String> {
    let remaining = end
        .checked_sub(pos)
        .ok_or_else(|| "DICOM: invalid element offset".to_string())?;
    if remaining < 8 {
        return Err(format!("DICOM: truncated element header at offset {pos}"));
    }
    let group = read_u16(data, pos, ctx.endian)?;
    let element = read_u16(data, pos + 2, ctx.endian)?;
    if ctx.explicit {
        let vr_bytes = [
            *data.get(pos + 4).unwrap_or(&0),
            *data.get(pos + 5).unwrap_or(&0),
        ];
        let vr = parse_vr(vr_bytes).ok_or_else(|| {
            format!(
                "DICOM: invalid VR {:02X}{:02X} at offset {pos}",
                vr_bytes[0], vr_bytes[1]
            )
        })?;
        if needs_long_length(vr) {
            if remaining < 12 {
                return Err(format!(
                    "DICOM: truncated long element header at offset {pos}"
                ));
            }
            let raw_len = read_u32(data, pos + 8, ctx.endian)?;
            if raw_len == UNDEFINED_LEN {
                Ok(ElementHeader {
                    vr,
                    header_len: 12,
                    value_len: 0,
                    undefined: true,
                })
            } else {
                let value_len = usize::try_from(raw_len)
                    .map_err(|_| "DICOM: element length is too large".to_string())?;
                Ok(ElementHeader {
                    vr,
                    header_len: 12,
                    value_len,
                    undefined: false,
                })
            }
        } else {
            let raw_len = u32::from(read_u16(data, pos + 6, ctx.endian)?);
            let value_len = usize::try_from(raw_len)
                .map_err(|_| "DICOM: element length is too large".to_string())?;
            Ok(ElementHeader {
                vr,
                header_len: 8,
                value_len,
                undefined: false,
            })
        }
    } else {
        let raw_len = read_u32(data, pos + 4, ctx.endian)?;
        let value_start = pos
            .checked_add(8)
            .ok_or_else(|| "DICOM: offset overflow".to_string())?;
        let undefined = raw_len == UNDEFINED_LEN;
        let value_len = if undefined {
            0
        } else {
            usize::try_from(raw_len)
                .map_err(|_| "DICOM: element length is too large".to_string())?
        };
        let known = implicit_vr(group, element);
        let vr = if let Some(vr) = known {
            if vr == "OW" && (group, element) == (0x7FE0, 0x0010) && undefined {
                "OB"
            } else {
                vr
            }
        } else if undefined {
            "SQ"
        } else {
            let value_end = value_start.checked_add(value_len);
            if value_end.is_some_and(|value_end| value_end <= end)
                && value_len >= 8
                && read_u16(data, value_start, ctx.endian).ok() == Some(0xFFFE)
                && read_u16(data, value_start + 2, ctx.endian).ok() == Some(0xE000)
            {
                "SQ"
            } else {
                "UN"
            }
        };
        Ok(ElementHeader {
            vr,
            header_len: 8,
            value_len,
            undefined,
        })
    }
}

fn pixel_scalar_from_ctx(ctx: &DicomCtx) -> Option<(ScalarType, usize)> {
    let bits = ctx.metadata.get("bits_allocated").and_then(Value::as_u64)?;
    let signed = ctx
        .metadata
        .get("pixel_representation")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        == 1;
    match (bits, signed) {
        (8, false) => Some((ScalarType::U8, 1)),
        (8, true) => Some((ScalarType::I8, 1)),
        (16, false) => Some((ScalarType::U16, 2)),
        (16, true) => Some((ScalarType::I16, 2)),
        _ => None,
    }
}

fn histogram_summary(raw: &[u8], width: usize, endian: Endian) -> Value {
    let total = raw.len().checked_div(width).unwrap_or(0) as u64;
    let stride = if total == 0 {
        1
    } else {
        total.div_ceil(MAX_SAMPLED_ELEMENTS).max(1)
    };
    let sampled = stride > 1;
    let mut counts = vec![0u64; 256];
    let mut index = 0u64;
    while index < total {
        let Some(offset) = index
            .checked_mul(width as u64)
            .and_then(|value| usize::try_from(value).ok())
        else {
            break;
        };
        let Some(chunk) = raw.get(offset..offset + width) else {
            break;
        };
        let bin = if width == 1 {
            usize::from(chunk[0])
        } else {
            let value = match endian {
                Endian::Little => u16::from_le_bytes([chunk[0], chunk[1]]),
                Endian::Big => u16::from_be_bytes([chunk[0], chunk[1]]),
            };
            usize::from(value >> 8)
        };
        counts[bin] = counts[bin].saturating_add(1);
        index = index.saturating_add(stride);
    }
    let mut object = Map::new();
    object.insert("bins".to_string(), Value::from(256u64));
    object.insert(
        "kind".to_string(),
        Value::String(if width == 1 {
            "u8_exact".to_string()
        } else {
            "u16_high_byte".to_string()
        }),
    );
    object.insert("sampled".to_string(), Value::Bool(sampled));
    object.insert(
        "counts".to_string(),
        Value::Array(counts.into_iter().map(Value::from).collect()),
    );
    Value::Object(object)
}

fn build_pixel_object(raw: &[u8], ctx: &DicomCtx) -> Map<String, Value> {
    let mut object = Map::new();
    object.insert("length".to_string(), Value::from(raw.len() as u64));
    object.insert("sha256".to_string(), Value::String(hex_digest(raw)));
    object.insert("encapsulated".to_string(), Value::Bool(false));
    object.insert("uncompressed".to_string(), Value::Bool(ctx.uncompressed));
    if ctx.uncompressed
        && let Some((scalar, width)) = pixel_scalar_from_ctx(ctx)
        && width > 0
        && raw.len().is_multiple_of(width)
    {
        if let Some(stats) = summarize_raw(raw, scalar, ctx.endian) {
            object.insert(
                "scalar_type".to_string(),
                Value::String(scalar.label().to_string()),
            );
            object.insert("stats".to_string(), stats);
        }
        object.insert(
            "histogram".to_string(),
            histogram_summary(raw, width, ctx.endian),
        );
    }
    object
}

fn parse_pixel_data(
    data: &[u8],
    value_start: usize,
    end: usize,
    header: &ElementHeader,
    ctx: &mut DicomCtx,
) -> Result<(Value, Value, usize), String> {
    if !header.undefined {
        let value_end = value_start
            .checked_add(header.value_len)
            .filter(|value_end| *value_end <= end)
            .ok_or_else(|| {
                format!(
                    "DICOM: pixel data length {} exceeds remaining data",
                    header.value_len
                )
            })?;
        let raw = data
            .get(value_start..value_end)
            .ok_or_else(|| "DICOM: truncated pixel data".to_string())?;
        let pixel_object = Value::Object(build_pixel_object(raw, ctx));
        let mut summary = Map::new();
        summary.insert("length".to_string(), Value::from(raw.len() as u64));
        summary.insert("sha256".to_string(), Value::String(hex_digest(raw)));
        summary.insert("encapsulated".to_string(), Value::Bool(false));
        ctx.pixel_data = Some(pixel_object);
        Ok((
            summary.into(),
            ctx.pixel_data.clone().unwrap_or(Value::Null),
            value_end,
        ))
    } else {
        let mut pos = value_start;
        let mut hasher = Sha256::new();
        let mut payload_bytes: u64 = 0;
        let mut encoded_bytes: u64 = 0;
        let mut fragments: usize = 0;
        let mut offset_table_bytes: Option<u64> = None;
        loop {
            if pos == end {
                return Err("DICOM: unterminated encapsulated pixel data".to_string());
            }
            if end.saturating_sub(pos) < 8 {
                return Err("DICOM: truncated pixel fragment header".to_string());
            }
            let group = read_u16(data, pos, ctx.endian)?;
            let element = read_u16(data, pos + 2, ctx.endian)?;
            let length = read_u32(data, pos + 4, ctx.endian)?;
            pos += 8;
            if group != 0xFFFE {
                return Err("DICOM: expected fragment item in encapsulated pixel data".to_string());
            }
            if element == 0xE0DD {
                if length != 0 {
                    return Err("DICOM: invalid sequence delimiter length".to_string());
                }
                break;
            }
            if element != 0xE000 {
                return Err("DICOM: expected fragment item in encapsulated pixel data".to_string());
            }
            if length == UNDEFINED_LEN {
                return Err("DICOM: undefined-length pixel fragment".to_string());
            }
            let fragment_len = usize::try_from(length)
                .map_err(|_| "DICOM: pixel fragment length is too large".to_string())?;
            let fragment_end = pos
                .checked_add(fragment_len)
                .filter(|fragment_end| *fragment_end <= end)
                .ok_or_else(|| "DICOM: truncated pixel fragment".to_string())?;
            let fragment = data
                .get(pos..fragment_end)
                .ok_or_else(|| "DICOM: truncated pixel fragment".to_string())?;
            if fragments == 0 {
                offset_table_bytes = Some(fragment_len as u64);
            }
            hasher.update(fragment);
            payload_bytes = payload_bytes.saturating_add(fragment_len as u64);
            encoded_bytes = encoded_bytes.saturating_add((fragment_len as u64).saturating_add(8));
            fragments += 1;
            if fragments > MAX_PIXEL_FRAGMENTS {
                return Err(format!(
                    "DICOM: encapsulated pixel fragments exceed limit {MAX_PIXEL_FRAGMENTS}"
                ));
            }
            pos = fragment_end;
        }
        let digest = hasher.finalize();
        let mut hex = String::with_capacity(digest.len() * 2);
        for byte in digest {
            let _ = write!(hex, "{byte:02x}");
        }
        let mut pixel_object = Map::new();
        pixel_object.insert("length".to_string(), Value::from(payload_bytes));
        pixel_object.insert("encoded_length".to_string(), Value::from(encoded_bytes));
        pixel_object.insert("sha256".to_string(), Value::String(hex.clone()));
        pixel_object.insert("encapsulated".to_string(), Value::Bool(true));
        pixel_object.insert("uncompressed".to_string(), Value::Bool(false));
        pixel_object.insert("fragment_count".to_string(), Value::from(fragments as u64));
        if let Some(bytes) = offset_table_bytes {
            pixel_object.insert("offset_table_bytes".to_string(), Value::from(bytes));
        }
        let mut summary = Map::new();
        summary.insert("length".to_string(), Value::from(payload_bytes));
        summary.insert("sha256".to_string(), Value::String(hex));
        summary.insert("encapsulated".to_string(), Value::Bool(true));
        summary.insert("fragment_count".to_string(), Value::from(fragments as u64));
        let pixel_value = Value::Object(pixel_object);
        ctx.pixel_data = Some(pixel_value.clone());
        Ok((summary.into(), pixel_value, pos))
    }
}

#[allow(clippy::too_many_arguments)]
fn parse_sequence(
    data: &[u8],
    value_start: usize,
    outer_end: usize,
    value_len: usize,
    undefined: bool,
    ctx: &mut DicomCtx,
    depth: usize,
    collect: bool,
) -> Result<(Value, usize), String> {
    let seq_end = if undefined {
        outer_end
    } else {
        value_start
            .checked_add(value_len)
            .filter(|seq_end| *seq_end <= outer_end)
            .ok_or_else(|| format!("DICOM: sequence length {value_len} exceeds remaining data"))?
    };
    let mut pos = value_start;
    let mut items: Vec<Value> = Vec::new();
    let mut item_count: usize = 0;
    let mut items_truncated = false;

    loop {
        if undefined {
            if pos >= seq_end {
                return Err("DICOM: unterminated sequence".to_string());
            }
        } else if pos >= seq_end {
            break;
        }
        if seq_end.saturating_sub(pos) < 8 {
            return Err("DICOM: truncated sequence item header".to_string());
        }
        let group = read_u16(data, pos, ctx.endian)?;
        let element = read_u16(data, pos + 2, ctx.endian)?;
        let raw_len = read_u32(data, pos + 4, ctx.endian)?;
        if group != 0xFFFE {
            return Err("DICOM: expected item tag in sequence".to_string());
        }
        if element == 0xE0DD {
            pos += 8;
            if raw_len != 0 {
                return Err("DICOM: invalid sequence delimiter length".to_string());
            }
            if undefined {
                break;
            }
            break;
        }
        if element != 0xE000 {
            return Err("DICOM: expected item tag in sequence".to_string());
        }
        pos += 8;
        item_count += 1;
        ctx.sequence_item_count += 1;
        if item_count > MAX_SEQUENCE_ITEMS || ctx.sequence_item_count > MAX_TOTAL_SEQUENCE_ITEMS {
            return Err(format!(
                "DICOM: sequence item count exceeds limit {MAX_SEQUENCE_ITEMS}"
            ));
        }
        ctx.hasher.update([0xFF, 0xFE, 0xE0, 0x00]);
        ctx.hasher.update(raw_len.to_be_bytes());
        let store_item = collect && items.len() < MAX_STORED_SEQUENCE_ITEMS;
        let mut item_elements = Vec::new();
        if raw_len == UNDEFINED_LEN {
            let delimiter = parse_region(
                data,
                &mut pos,
                seq_end,
                ctx,
                depth + 1,
                false,
                store_item,
                &mut item_elements,
            )?;
            if delimiter != Delimiter::Item {
                return Err("DICOM: unterminated sequence item".to_string());
            }
        } else {
            let item_len = usize::try_from(raw_len)
                .map_err(|_| "DICOM: item length is too large".to_string())?;
            let item_end = pos
                .checked_add(item_len)
                .filter(|item_end| *item_end <= seq_end)
                .ok_or_else(|| "DICOM: item length exceeds sequence bounds".to_string())?;
            let delimiter = parse_region(
                data,
                &mut pos,
                item_end,
                ctx,
                depth + 1,
                false,
                store_item,
                &mut item_elements,
            )?;
            if delimiter != Delimiter::None {
                return Err("DICOM: unexpected delimiter in defined-length item".to_string());
            }
            if pos != item_end {
                return Err("DICOM: item length mismatch".to_string());
            }
            pos = item_end;
        }
        if store_item {
            let mut item = Map::new();
            item.insert("elements".to_string(), Value::Array(item_elements));
            items.push(Value::Object(item));
        } else if collect {
            items_truncated = true;
        }
    }

    let (digest, hash_truncated) = bounded_digest(data, value_start, pos, MAX_SEQUENCE_HASH_BYTES);
    let mut object = Map::new();
    object.insert("item_count".to_string(), Value::from(item_count as u64));
    object.insert("sha256".to_string(), Value::String(digest));
    if hash_truncated {
        object.insert("sha256_truncated".to_string(), Value::Bool(true));
    }
    if collect {
        object.insert("items".to_string(), Value::Array(items));
        if items_truncated {
            object.insert("items_truncated".to_string(), Value::Bool(true));
        }
    }
    Ok((Value::Object(object), pos))
}

#[allow(clippy::too_many_arguments)]
fn parse_element(
    data: &[u8],
    pos: &mut usize,
    end: usize,
    ctx: &mut DicomCtx,
    depth: usize,
    record_metadata: bool,
    collect: bool,
    out: &mut Vec<Value>,
) -> Result<(), String> {
    let elem_start = *pos;
    if end.saturating_sub(elem_start) < 8 {
        return Err(format!(
            "DICOM: truncated element header at offset {elem_start}"
        ));
    }
    let group = read_u16(data, elem_start, ctx.endian)?;
    let element = read_u16(data, elem_start + 2, ctx.endian)?;
    if group == 0xFFFE {
        return Err("DICOM: unexpected delimiter inside element stream".to_string());
    }
    let header = read_element_header(data, elem_start, end, ctx)?;
    let value_start = elem_start
        .checked_add(header.header_len)
        .ok_or_else(|| "DICOM: offset overflow".to_string())?;
    if value_start > end {
        return Err(format!(
            "DICOM: truncated element value at offset {elem_start}"
        ));
    }
    ctx.element_count = ctx
        .element_count
        .checked_add(1)
        .ok_or_else(|| "DICOM: element count overflow".to_string())?;
    if ctx.element_count > MAX_ELEMENTS {
        return Err(format!("DICOM: element count exceeds limit {MAX_ELEMENTS}"));
    }
    let digest_len = if header.undefined {
        UNDEFINED_LEN
    } else {
        u32::try_from(header.value_len).unwrap_or(UNDEFINED_LEN)
    };
    ctx.feed_header(group, element, header.vr, digest_len);
    let is_pixel = group == 0x7FE0 && element == 0x0010;
    let store = collect && ctx.stored_elements < MAX_STORED_ELEMENTS;
    let mut object = Map::new();
    if store {
        object.insert(
            "tag".to_string(),
            Value::String(format!("{group:04X},{element:04X}")),
        );
        object.insert("vr".to_string(), Value::String(header.vr.to_string()));
        if header.undefined {
            object.insert("length".to_string(), Value::Null);
            object.insert("undefined_length".to_string(), Value::Bool(true));
        } else {
            object.insert("length".to_string(), Value::from(header.value_len as u64));
        }
    }
    let sequence_like = !is_pixel
        && (header.vr == "SQ" || (header.undefined && matches!(header.vr, "UN" | "OB" | "OW")));
    if sequence_like {
        if depth + 1 > MAX_DEPTH {
            return Err(format!("DICOM: sequence nesting exceeds limit {MAX_DEPTH}"));
        }
        let (value, next_pos) = parse_sequence(
            data,
            value_start,
            end,
            header.value_len,
            header.undefined,
            ctx,
            depth,
            store,
        )?;
        *pos = next_pos;
        if store {
            object.insert("value".to_string(), value);
        }
    } else if is_pixel {
        let (summary, _pixel_value, next_pos) =
            parse_pixel_data(data, value_start, end, &header, ctx)?;
        *pos = next_pos;
        if store {
            object.insert("value".to_string(), summary);
        }
    } else {
        if header.undefined {
            return Err("DICOM: undefined length on non-sequence element".to_string());
        }
        let value_end = value_start
            .checked_add(header.value_len)
            .filter(|value_end| *value_end <= end)
            .ok_or_else(|| {
                format!(
                    "DICOM: element ({group:04X},{element:04X}) length {} exceeds remaining data",
                    header.value_len
                )
            })?;
        let value_bytes = data
            .get(value_start..value_end)
            .ok_or_else(|| "DICOM: truncated element value".to_string())?;
        ctx.feed_digest_bytes(value_bytes);
        if record_metadata
            && let Some(key) = metadata_key(group, element)
            && !ctx.metadata.contains_key(key)
            && let Some(value) = decode_key_value(header.vr, value_bytes, ctx.endian)
        {
            ctx.metadata.insert(key.to_string(), value);
        }
        if store {
            object.insert(
                "value".to_string(),
                scalar_summary(header.vr, value_bytes, ctx.endian),
            );
        }
        *pos = value_end;
    }
    if store {
        ctx.stored_elements += 1;
        out.push(Value::Object(object));
    } else if collect {
        ctx.elements_truncated = true;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn parse_region(
    data: &[u8],
    pos: &mut usize,
    end: usize,
    ctx: &mut DicomCtx,
    depth: usize,
    record_metadata: bool,
    collect: bool,
    out: &mut Vec<Value>,
) -> Result<Delimiter, String> {
    while *pos < end {
        if end.saturating_sub(*pos) < 8 {
            return Err(format!("DICOM: truncated element tag at offset {}", *pos));
        }
        let group = read_u16(data, *pos, ctx.endian)?;
        let element = read_u16(data, *pos + 2, ctx.endian)?;
        if group == 0xFFFE {
            let length = read_u32(data, *pos + 4, ctx.endian)?;
            *pos += 8;
            if length != 0 {
                return Err(format!(
                    "DICOM: invalid delimiter length at offset {}",
                    *pos - 8
                ));
            }
            return match element {
                0xE00D => Ok(Delimiter::Item),
                0xE0DD => Ok(Delimiter::Sequence),
                0xE000 => Err("DICOM: unexpected item tag outside sequence".to_string()),
                other => Err(format!("DICOM: invalid delimiter element {other:04X}")),
            };
        }
        parse_element(data, pos, end, ctx, depth, record_metadata, collect, out)?;
    }
    Ok(Delimiter::None)
}

fn transfer_syntax_name(uid: &str) -> Option<&'static str> {
    match uid {
        "1.2.840.10008.1.2" => Some("Implicit VR Little Endian"),
        "1.2.840.10008.1.2.1" => Some("Explicit VR Little Endian"),
        "1.2.840.10008.1.2.2" => Some("Explicit VR Big Endian"),
        "1.2.840.10008.1.2.1.99" => Some("Deflated Explicit VR Little Endian"),
        "1.2.840.10008.1.2.4.50" => Some("JPEG Baseline (Process 1)"),
        "1.2.840.10008.1.2.4.51" => Some("JPEG Extended (Process 2 & 4)"),
        "1.2.840.10008.1.2.4.57" => Some("JPEG Lossless, Non-Hierarchical (Process 14)"),
        "1.2.840.10008.1.2.4.70" => Some("JPEG Lossless, Non-Hierarchical, First-Order Prediction"),
        "1.2.840.10008.1.2.4.80" => Some("JPEG-LS Lossless"),
        "1.2.840.10008.1.2.4.81" => Some("JPEG-LS Lossy (Near-Lossless)"),
        "1.2.840.10008.1.2.4.90" => Some("JPEG 2000 Image Compression (Lossless Only)"),
        "1.2.840.10008.1.2.4.91" => Some("JPEG 2000 Image Compression"),
        "1.2.840.10008.1.2.5" => Some("RLE Lossless"),
        _ => None,
    }
}

/// Parse a DICOM Part 10 file or a structurally valid raw dataset.
pub fn parse_dicom(bytes: &[u8]) -> Result<Value, String> {
    if bytes.is_empty() {
        return Err("DICOM: empty file".to_string());
    }
    let has_preamble = bytes.len() >= 132 && bytes.get(128..132) == Some(DICOM_MAGIC.as_slice());
    let mut ctx = DicomCtx::new();
    let mut meta_elements = Vec::new();
    let mut dataset_elements = Vec::new();
    let part10 = has_preamble;
    let dataset_start;

    if has_preamble {
        ctx.endian = Endian::Little;
        ctx.explicit = true;
        ctx.uncompressed = true;
        let mut pos = 132usize;
        while pos < bytes.len() {
            if bytes.len().saturating_sub(pos) < 8 {
                return Err("DICOM: truncated file meta information".to_string());
            }
            let group = read_u16(bytes, pos, Endian::Little)?;
            if group != 0x0002 {
                break;
            }
            parse_element(
                bytes,
                &mut pos,
                bytes.len(),
                &mut ctx,
                0,
                true,
                true,
                &mut meta_elements,
            )?;
        }
        dataset_start = pos;
        let transfer_syntax = ctx
            .metadata
            .get("transfer_syntax_uid")
            .and_then(Value::as_str)
            .map(str::to_string);
        match transfer_syntax.as_deref() {
            Some("1.2.840.10008.1.2") => {
                ctx.explicit = false;
                ctx.endian = Endian::Little;
                ctx.uncompressed = true;
            }
            Some("1.2.840.10008.1.2.2") => {
                ctx.explicit = true;
                ctx.endian = Endian::Big;
                ctx.uncompressed = true;
            }
            Some("1.2.840.10008.1.2.1") | None => {
                ctx.explicit = true;
                ctx.endian = Endian::Little;
                ctx.uncompressed = true;
            }
            Some("1.2.840.10008.1.2.1.99") => {
                return Err(
                    "DICOM: deflated explicit VR transfer syntax is not supported".to_string(),
                );
            }
            Some(_) => {
                ctx.explicit = true;
                ctx.endian = Endian::Little;
                ctx.uncompressed = false;
            }
        }
    } else {
        if !looks_like_raw_dicom(bytes) {
            return Err("DICOM: missing DICM preamble and invalid raw dataset".to_string());
        }
        let explicit = looks_like_explicit_le(bytes);
        ctx.endian = Endian::Little;
        ctx.explicit = explicit;
        ctx.uncompressed = true;
        dataset_start = 0;
    }

    if dataset_start < bytes.len() {
        let mut pos = dataset_start;
        let delimiter = parse_region(
            bytes,
            &mut pos,
            bytes.len(),
            &mut ctx,
            0,
            true,
            true,
            &mut dataset_elements,
        )?;
        if delimiter != Delimiter::None {
            return Err("DICOM: unexpected delimiter in dataset".to_string());
        }
        if pos != bytes.len() {
            return Err("DICOM: trailing data after dataset".to_string());
        }
    }

    if !ctx.metadata.contains_key("sop_class_uid")
        && let Some(value) = ctx.metadata.get("media_storage_sop_class_uid").cloned()
    {
        ctx.metadata.insert("sop_class_uid".to_string(), value);
    }
    if !ctx.metadata.contains_key("sop_instance_uid")
        && let Some(value) = ctx.metadata.get("media_storage_sop_instance_uid").cloned()
    {
        ctx.metadata.insert("sop_instance_uid".to_string(), value);
    }

    let mut output = Map::new();
    output.insert("format".to_string(), Value::String("dicom".to_string()));
    output.insert("part10".to_string(), Value::Bool(part10));
    output.insert("explicit_vr".to_string(), Value::Bool(ctx.explicit));
    output.insert(
        "endianness".to_string(),
        Value::String(if ctx.endian == Endian::Little {
            "little".to_string()
        } else {
            "big".to_string()
        }),
    );
    if let Some(ts) = ctx.metadata.get("transfer_syntax_uid").cloned() {
        output.insert("transfer_syntax_uid".to_string(), ts);
        if let Some(name) = ctx
            .metadata
            .get("transfer_syntax_uid")
            .and_then(Value::as_str)
            .and_then(transfer_syntax_name)
        {
            output.insert(
                "transfer_syntax_name".to_string(),
                Value::String(name.to_string()),
            );
        }
    }
    let metadata = ctx
        .metadata
        .iter()
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect::<Map<String, Value>>();
    output.insert("metadata".to_string(), Value::Object(metadata));
    output.insert("elements".to_string(), Value::Array(dataset_elements));
    output.insert("meta_elements".to_string(), Value::Array(meta_elements));
    output.insert(
        "pixel_data".to_string(),
        ctx.pixel_data.clone().unwrap_or(Value::Null),
    );
    output.insert(
        "tag_count".to_string(),
        Value::from(ctx.element_count as u64),
    );
    let digest = ctx.hasher.finalize();
    let mut digest_hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(digest_hex, "{byte:02x}");
    }
    output.insert("tag_sha256".to_string(), Value::String(digest_hex));
    output.insert(
        "elements_truncated".to_string(),
        Value::Bool(ctx.elements_truncated),
    );
    output.insert("file_size".to_string(), Value::from(bytes.len() as u64));
    Ok(Value::Object(output))
}

fn structurally_valid_chain(bytes: &[u8], explicit: bool, endian: Endian) -> bool {
    if bytes.len() < 16 {
        return false;
    }
    let mut pos = 0usize;
    let mut complete = 0usize;
    for index in 0..4 {
        if pos == bytes.len() {
            break;
        }
        if bytes.len().saturating_sub(pos) < 8 {
            return complete > 0;
        }
        let Ok(group) = read_u16(bytes, pos, endian) else {
            return false;
        };
        let Ok(element) = read_u16(bytes, pos + 2, endian) else {
            return false;
        };
        if index == 0 {
            if !(0x0002..=0x7FE0).contains(&group) || !group.is_multiple_of(2) {
                return false;
            }
        } else if !plausible_tag_group(group) {
            return false;
        }
        if element == 0xFFFF || element == 0xFFFE {
            return false;
        }
        let (header_len, length, undefined) = if explicit {
            let Some(vr_bytes) = bytes.get(pos + 4..pos + 6) else {
                return complete > 0;
            };
            let vr = [vr_bytes[0], vr_bytes[1]];
            let Some(vr_name) = parse_vr(vr) else {
                return false;
            };
            if needs_long_length(vr_name) {
                if bytes.len().saturating_sub(pos) < 12 {
                    return complete > 0;
                }
                let Ok(raw_len) = read_u32(bytes, pos + 8, endian) else {
                    return false;
                };
                (12usize, raw_len, raw_len == UNDEFINED_LEN)
            } else {
                let Ok(raw_len) = read_u16(bytes, pos + 6, endian) else {
                    return false;
                };
                (8usize, u32::from(raw_len), false)
            }
        } else {
            let Ok(raw_len) = read_u32(bytes, pos + 4, endian) else {
                return false;
            };
            (8usize, raw_len, raw_len == UNDEFINED_LEN)
        };
        if undefined {
            if complete == 0 {
                let is_pixel = group == 0x7FE0 && element == 0x0010;
                let is_sq = explicit && bytes.get(pos + 4..pos + 6).is_some_and(|vr| vr == b"SQ");
                if !(is_pixel || is_sq || implicit_vr(group, element) == Some("SQ")) {
                    return false;
                }
            }
            return true;
        }
        let value_start = match pos.checked_add(header_len) {
            Some(value_start) => value_start,
            None => return false,
        };
        let value_end = match usize::try_from(length)
            .ok()
            .and_then(|length| value_start.checked_add(length))
        {
            Some(value_end) => value_end,
            None => return complete > 0,
        };
        if value_end > bytes.len() {
            return complete > 0;
        }
        pos = value_end;
        complete += 1;
        if complete >= 4 {
            break;
        }
    }
    complete >= 1
}

fn looks_like_explicit_le(bytes: &[u8]) -> bool {
    structurally_valid_chain(bytes, true, Endian::Little)
}

fn looks_like_raw_dicom(bytes: &[u8]) -> bool {
    if bytes.len() < 16 {
        return false;
    }
    structurally_valid_chain(bytes, true, Endian::Little)
        || structurally_valid_chain(bytes, false, Endian::Little)
}

/// Detection helper for Part 10 magic and structurally valid raw datasets.
pub(crate) fn looks_like_dicom(bytes: &[u8]) -> bool {
    if bytes.len() >= 132 && bytes.get(128..132) == Some(DICOM_MAGIC.as_slice()) {
        return true;
    }
    looks_like_raw_dicom(bytes)
}

#[cfg(test)]
#[path = "../../tests/unit/diff/dicom.rs"]
mod tests;
