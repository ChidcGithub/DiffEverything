//! Parser for GGUF (GPT-Generated Unified Format) model files.

use crate::diff::tensor_stats::{
    DeltaAccumulator, Endian, MAX_SAMPLED_ELEMENTS, RawComparison, StatsAccumulator, compare_raw,
    element_count, f16_to_f32, gguf_scalar_type, summarize_raw,
};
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
    let mut total_parameters: u64 = 0;
    let mut total_tensor_bytes: u64 = 0;
    let mut total_region_bytes: u64 = 0;
    let mut type_counts: BTreeMap<String, u64> = BTreeMap::new();
    let mut stats_sampled = false;
    let mut zero_parameters: u64 = 0;
    let mut nonfinite_parameters: u64 = 0;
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
        let type_name = gguf_type_name(info.tensor_type);
        let elements = element_count(&info.dimensions);
        if let Some(elements) = elements {
            total_parameters = total_parameters.saturating_add(elements);
        }
        let region_bytes = end_u64 - start_u64;
        total_region_bytes = total_region_bytes.saturating_add(region_bytes);
        *type_counts.entry(type_name.clone()).or_default() += 1;

        let mut tensor = Map::new();
        tensor.insert("name".to_string(), Value::String(info.name.clone()));
        tensor.insert("dimensions".to_string(), Value::Array(dimensions));
        tensor.insert("type".to_string(), Value::from(info.tensor_type));
        tensor.insert("type_name".to_string(), Value::String(type_name));
        if let Some(elements) = elements {
            tensor.insert("element_count".to_string(), Value::from(elements));
        }
        tensor.insert("offset".to_string(), Value::from(info.offset));
        tensor.insert("data_bytes".to_string(), Value::from(region_bytes));
        tensor.insert("data_sha256".to_string(), Value::String(hex_digest(region)));
        if let Some(elements) = elements
            && let Some(expected_bytes) = gguf_tensor_bytes(info.tensor_type, elements)
            && expected_bytes <= region_bytes
            && let Ok(expected_usize) = usize::try_from(expected_bytes)
            && let Some(tensor_slice) = region.get(..expected_usize)
        {
            total_tensor_bytes = total_tensor_bytes.saturating_add(expected_bytes);
            tensor.insert("tensor_bytes".to_string(), Value::from(expected_bytes));
            tensor.insert(
                "tensor_sha256".to_string(),
                Value::String(hex_digest(tensor_slice)),
            );
            if region_bytes > expected_bytes {
                tensor.insert(
                    "padding_bytes".to_string(),
                    Value::from(region_bytes - expected_bytes),
                );
            }
            if let Some(stats) = summarize_gguf_tensor(info.tensor_type, tensor_slice, elements) {
                if stats["sampled"] == Value::Bool(true) {
                    stats_sampled = true;
                }
                zero_parameters =
                    zero_parameters.saturating_add(stats["zero_count"].as_u64().unwrap_or(0));
                nonfinite_parameters = nonfinite_parameters.saturating_add(
                    stats["nan_count"].as_u64().unwrap_or(0)
                        + stats["pos_inf_count"].as_u64().unwrap_or(0)
                        + stats["neg_inf_count"].as_u64().unwrap_or(0),
                );
                tensor.insert("stats".to_string(), stats);
            }
        }
        tensors.push(Value::Object(tensor));
    }

    let mut metadata_json = Map::new();
    for (key, value) in metadata {
        metadata_json.insert(key, value);
    }

    let mut summary = Map::new();
    summary.insert("tensor_count".to_string(), Value::from(tensor_count));
    summary.insert(
        "total_parameters".to_string(),
        Value::from(total_parameters),
    );
    summary.insert(
        "total_tensor_bytes".to_string(),
        Value::from(total_tensor_bytes),
    );
    summary.insert(
        "total_region_bytes".to_string(),
        Value::from(total_region_bytes),
    );
    summary.insert(
        "type_counts".to_string(),
        Value::Object(
            type_counts
                .into_iter()
                .map(|(name, count)| (name, Value::from(count)))
                .collect(),
        ),
    );
    summary.insert("zero_parameters".to_string(), Value::from(zero_parameters));
    summary.insert(
        "nonfinite_parameters".to_string(),
        Value::from(nonfinite_parameters),
    );
    if stats_sampled {
        summary.insert("stats_sampled".to_string(), Value::Bool(true));
    }

    let mut out = Map::new();
    out.insert("format".to_string(), Value::String("gguf".to_string()));
    out.insert("data_offset".to_string(), Value::from(data_start as u64));
    out.insert("version".to_string(), Value::from(version));
    out.insert("tensor_count".to_string(), Value::from(tensor_count));
    out.insert("metadata_count".to_string(), Value::from(metadata_count));
    out.insert("alignment".to_string(), Value::from(alignment));
    out.insert("summary".to_string(), Value::Object(summary));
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

fn gguf_type_name(tensor_type: u32) -> String {
    let name = match tensor_type {
        0 => "F32",
        1 => "F16",
        2 => "Q4_0",
        3 => "Q4_1",
        6 => "Q5_0",
        7 => "Q5_1",
        8 => "Q8_0",
        9 => "Q8_1",
        10 => "Q2_K",
        11 => "Q3_K",
        12 => "Q4_K",
        13 => "Q5_K",
        14 => "Q6_K",
        15 => "Q8_K",
        16 => "IQ2_XXS",
        17 => "IQ2_XS",
        18 => "IQ3_XXS",
        19 => "IQ1_S",
        20 => "IQ4_NL",
        21 => "IQ3_S",
        22 => "IQ2_S",
        23 => "IQ4_XS",
        24 => "I8",
        25 => "I16",
        26 => "I32",
        27 => "I64",
        28 => "F64",
        29 => "IQ1_M",
        30 => "BF16",
        31 => "TQ1_0",
        32 => "TQ2_0",
        other => return format!("UNKNOWN({other})"),
    };
    name.to_string()
}

fn gguf_tensor_bytes(tensor_type: u32, elements: u64) -> Option<u64> {
    if let Some(scalar) = gguf_scalar_type(tensor_type) {
        return elements.checked_mul(scalar.bytes() as u64);
    }
    let (block_elements, block_bytes) = gguf_quant_layout(tensor_type)?;
    if !elements.is_multiple_of(block_elements) {
        return None;
    }
    (elements / block_elements).checked_mul(block_bytes as u64)
}

fn summarize_gguf_tensor(tensor_type: u32, bytes: &[u8], elements: u64) -> Option<Value> {
    if let Some(scalar) = gguf_scalar_type(tensor_type) {
        return summarize_raw(bytes, scalar, Endian::Little);
    }
    let (block_elements, block_bytes) = gguf_quant_layout(tensor_type)?;
    if !elements.is_multiple_of(block_elements) {
        return None;
    }
    let blocks = elements / block_elements;
    let expected_bytes = blocks.checked_mul(block_bytes as u64)?;
    if expected_bytes != bytes.len() as u64 {
        return None;
    }
    let max_blocks = (MAX_SAMPLED_ELEMENTS / block_elements).max(1);
    let stride = blocks.div_ceil(max_blocks).max(1);
    let sampled = stride > 1;
    let mut accumulator = StatsAccumulator::new();
    let mut block_index = 0u64;
    while block_index < blocks {
        let offset = usize::try_from(block_index.checked_mul(block_bytes as u64)?).ok()?;
        let block = bytes.get(offset..offset + block_bytes)?;
        decode_gguf_block(tensor_type, block, |value| accumulator.push(value))?;
        block_index = block_index.saturating_add(stride);
    }
    Some(accumulator.finish(elements, sampled))
}

fn decode_gguf_block(tensor_type: u32, block: &[u8], mut emit: impl FnMut(f64)) -> Option<()> {
    let half = |offset: usize| -> f64 {
        f64::from(f16_to_f32(u16::from_le_bytes([
            block[offset],
            block[offset + 1],
        ])))
    };
    match tensor_type {
        2 => {
            let scale = half(0);
            for &byte in block.get(2..18)? {
                let low = f64::from(byte & 0x0f) - 8.0;
                let high = f64::from(byte >> 4) - 8.0;
                emit(low * scale);
                emit(high * scale);
            }
        }
        3 => {
            let scale = half(0);
            let min = half(2);
            for &byte in block.get(4..20)? {
                let low = f64::from(byte & 0x0f);
                let high = f64::from(byte >> 4);
                emit(low * scale + min);
                emit(high * scale + min);
            }
        }
        6 | 7 => {
            let is_q5_1 = tensor_type == 7;
            let scale = half(0);
            let min = if is_q5_1 { half(2) } else { 0.0 };
            let high_offset = if is_q5_1 { 4 } else { 2 };
            let qh = u32::from_le_bytes(block.get(high_offset..high_offset + 4)?.try_into().ok()?);
            let qs_offset = high_offset + 4;
            let bias = if is_q5_1 { 0.0 } else { 16.0 };
            for (index, &byte) in block.get(qs_offset..qs_offset + 16)?.iter().enumerate() {
                let low_bit = ((qh >> index) & 1) as u8;
                let high_bit = ((qh >> (index + 16)) & 1) as u8;
                let low = f64::from((byte & 0x0f) | (low_bit << 4)) - bias;
                let high = f64::from((byte >> 4) | (high_bit << 4)) - bias;
                emit(low * scale + min);
                emit(high * scale + min);
            }
        }
        8 => {
            let scale = half(0);
            for &byte in block.get(2..34)? {
                emit((byte as i8) as f64 * scale);
            }
        }
        _ => return None,
    }
    Some(())
}

fn gguf_quant_layout(tensor_type: u32) -> Option<(u64, usize)> {
    match tensor_type {
        2 => Some((32, 18)),
        3 => Some((32, 20)),
        6 => Some((32, 22)),
        7 => Some((32, 24)),
        8 => Some((32, 34)),
        _ => None,
    }
}

fn decode_gguf_block_array(tensor_type: u32, block: &[u8]) -> Option<([f64; 32], usize)> {
    let mut values = [0.0f64; 32];
    let mut len = 0usize;
    decode_gguf_block(tensor_type, block, |value| {
        if let Some(slot) = values.get_mut(len) {
            *slot = value;
        }
        len += 1;
    })?;
    (len <= values.len() && len > 0).then_some((values, len))
}

/// Compare two GGUF tensor payloads, dequantizing supported block formats.
/// Returns `None` for unsupported tensor types or mismatched payload sizes.
pub fn compare_gguf_payload(
    tensor_type: u32,
    left: &[u8],
    right: &[u8],
    elements: u64,
) -> Option<RawComparison> {
    if let Some(scalar) = gguf_scalar_type(tensor_type) {
        return compare_raw(left, right, scalar, Endian::Little, Endian::Little);
    }
    let (block_elements, block_bytes) = gguf_quant_layout(tensor_type)?;
    if !elements.is_multiple_of(block_elements) {
        return None;
    }
    let blocks = elements / block_elements;
    let expected_bytes = blocks.checked_mul(block_bytes as u64)?;
    if left.len() as u64 != expected_bytes || right.len() as u64 != expected_bytes {
        return None;
    }
    let max_blocks = (MAX_SAMPLED_ELEMENTS / block_elements).max(1);
    let stride = blocks.div_ceil(max_blocks).max(1);
    let sampled = stride > 1;
    let mut accumulator = DeltaAccumulator::new();
    let mut block_index = 0u64;
    while block_index < blocks {
        let offset = usize::try_from(block_index.checked_mul(block_bytes as u64)?).ok()?;
        let left_block = left.get(offset..offset + block_bytes)?;
        let right_block = right.get(offset..offset + block_bytes)?;
        let (left_values, left_len) = decode_gguf_block_array(tensor_type, left_block)?;
        let (right_values, right_len) = decode_gguf_block_array(tensor_type, right_block)?;
        if left_len != right_len {
            return None;
        }
        for index in 0..left_len {
            accumulator.push(left_values[index], right_values[index]);
        }
        block_index = block_index.saturating_add(stride);
    }
    Some(accumulator.finish(elements, sampled))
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
