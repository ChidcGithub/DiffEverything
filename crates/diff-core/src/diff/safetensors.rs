//! Parser for Hugging Face `safetensors` model files.

use crate::diff::tensor_stats::{Endian, element_count, safetensors_scalar_type, summarize_raw};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt::Write as _;

const MAX_HEADER_LEN: u64 = 100 * 1024 * 1024;
const MAX_TENSORS: usize = 1_000_000;

/// Parse a `safetensors` file into a JSON summary with per-tensor digests.
pub fn parse_safetensors(bytes: &[u8]) -> Result<Value, String> {
    if bytes.len() < 8 {
        return Err("truncated safetensors header length".to_string());
    }
    let header_len = u64::from_le_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ]);
    if header_len == 0 {
        return Err("empty safetensors header".to_string());
    }
    if header_len > MAX_HEADER_LEN {
        return Err(format!(
            "safetensors header length {header_len} exceeds limit of {MAX_HEADER_LEN} bytes"
        ));
    }
    let header_len_usize = usize::try_from(header_len)
        .map_err(|_| "safetensors header length is too large".to_string())?;
    let data_start = 8usize
        .checked_add(header_len_usize)
        .filter(|&end| end <= bytes.len())
        .ok_or_else(|| {
            format!(
                "truncated safetensors header: declared {header_len} bytes, only {} remain",
                bytes.len().saturating_sub(8)
            )
        })?;

    let header: Value = serde_json::from_slice(&bytes[8..data_start])
        .map_err(|error| format!("invalid safetensors JSON header: {error}"))?;
    let root = header
        .as_object()
        .ok_or_else(|| "safetensors header must be a JSON object".to_string())?;

    if root.len() > MAX_TENSORS.saturating_add(1) {
        return Err(format!(
            "safetensors header has too many entries (limit {MAX_TENSORS} tensors)"
        ));
    }

    let data = &bytes[data_start..];
    let data_len = u64::try_from(data.len())
        .map_err(|_| "safetensors data buffer length exceeds u64".to_string())?;

    let metadata = match root.get("__metadata__") {
        Some(value) => {
            if !value.is_object() {
                return Err("safetensors '__metadata__' must be a JSON object".to_string());
            }
            Some(value.clone())
        }
        None => None,
    };

    let mut tensors: BTreeMap<String, Value> = BTreeMap::new();
    let mut ranges: Vec<(u64, u64, String)> = Vec::new();
    let mut total_parameters: u64 = 0;
    let mut total_bytes: u64 = 0;
    let mut dtype_counts: BTreeMap<String, u64> = BTreeMap::new();
    let mut zero_parameters: u64 = 0;
    let mut nonfinite_parameters: u64 = 0;
    let mut stats_sampled = false;
    for (name, entry) in root {
        if name == "__metadata__" {
            continue;
        }
        let object = entry
            .as_object()
            .ok_or_else(|| format!("tensor '{name}' must be a JSON object"))?;
        let dtype = object
            .get("dtype")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("tensor '{name}' is missing a string 'dtype'"))?;
        if dtype.is_empty() {
            return Err(format!("tensor '{name}' has an empty 'dtype'"));
        }
        let shape_array = object
            .get("shape")
            .and_then(Value::as_array)
            .ok_or_else(|| format!("tensor '{name}' is missing a 'shape' array"))?;
        let mut shape = Vec::with_capacity(shape_array.len());
        let mut dimensions = Vec::with_capacity(shape_array.len());
        for dim in shape_array {
            let dimension = dim.as_u64().ok_or_else(|| {
                format!("tensor '{name}' 'shape' must contain non-negative integers")
            })?;
            dimensions.push(dimension);
            shape.push(Value::from(dimension));
        }
        let elements = element_count(&dimensions)
            .ok_or_else(|| format!("tensor '{name}' shape element count overflows"))?;
        total_parameters = total_parameters.saturating_add(elements);
        *dtype_counts.entry(dtype.to_string()).or_default() += 1;
        let offsets = object
            .get("data_offsets")
            .and_then(Value::as_array)
            .ok_or_else(|| format!("tensor '{name}' is missing a 'data_offsets' array"))?;
        if offsets.len() != 2 {
            return Err(format!(
                "tensor '{name}' 'data_offsets' must contain exactly two integers"
            ));
        }
        let start = offsets.first().and_then(Value::as_u64).ok_or_else(|| {
            format!("tensor '{name}' 'data_offsets' start must be a non-negative integer")
        })?;
        let end = offsets.get(1).and_then(Value::as_u64).ok_or_else(|| {
            format!("tensor '{name}' 'data_offsets' end must be a non-negative integer")
        })?;
        if start > end {
            return Err(format!(
                "tensor '{name}' has data_offsets start {start} greater than end {end}"
            ));
        }
        if end > data_len {
            return Err(format!(
                "tensor '{name}' data range {start}..{end} exceeds data buffer of {data_len} bytes"
            ));
        }
        let start_usize = usize::try_from(start)
            .map_err(|_| format!("tensor '{name}' start offset too large"))?;
        let end_usize =
            usize::try_from(end).map_err(|_| format!("tensor '{name}' end offset too large"))?;
        let slice = data
            .get(start_usize..end_usize)
            .ok_or_else(|| format!("tensor '{name}' data range {start}..{end} is out of bounds"))?;
        let byte_len = end - start;
        total_bytes = total_bytes.saturating_add(byte_len);
        let digest = hex_digest(slice);

        let mut tensor = Map::new();
        tensor.insert("dtype".to_string(), Value::String(dtype.to_string()));
        tensor.insert("shape".to_string(), Value::Array(shape));
        tensor.insert("element_count".to_string(), Value::from(elements));
        tensor.insert(
            "data_offsets".to_string(),
            Value::Array(vec![Value::from(start), Value::from(end)]),
        );
        tensor.insert("bytes".to_string(), Value::from(byte_len));
        tensor.insert("sha256".to_string(), Value::String(digest));
        if let Some(stats) = safetensors_scalar_type(dtype)
            .and_then(|scalar| summarize_raw(slice, scalar, Endian::Little))
        {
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
        tensors.insert(name.clone(), Value::Object(tensor));
        ranges.push((start, end, name.clone()));
    }

    ranges.sort_by(|left, right| {
        left.0
            .cmp(&right.0)
            .then(left.1.cmp(&right.1))
            .then(left.2.cmp(&right.2))
    });
    for pair in ranges.windows(2) {
        let (left_start, left_end, left_name) = &pair[0];
        let (right_start, _, right_name) = &pair[1];
        if right_start < left_end {
            return Err(format!(
                "tensors '{left_name}' [{left_start}..{left_end}] and '{right_name}' have overlapping data_offsets"
            ));
        }
    }

    let mut sorted_tensors = Map::new();
    for (name, tensor) in tensors {
        sorted_tensors.insert(name, tensor);
    }

    let mut out = Map::new();
    out.insert(
        "format".to_string(),
        Value::String("safetensors".to_string()),
    );
    out.insert("header_len".to_string(), Value::from(header_len));
    out.insert("metadata".to_string(), metadata.unwrap_or(Value::Null));
    let mut summary = Map::new();
    summary.insert(
        "tensor_count".to_string(),
        Value::from(sorted_tensors.len() as u64),
    );
    summary.insert(
        "total_parameters".to_string(),
        Value::from(total_parameters),
    );
    summary.insert("total_bytes".to_string(), Value::from(total_bytes));
    summary.insert(
        "dtype_counts".to_string(),
        Value::Object(
            dtype_counts
                .into_iter()
                .map(|(dtype, count)| (dtype, Value::from(count)))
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
    out.insert("summary".to_string(), Value::Object(summary));
    out.insert("tensors".to_string(), Value::Object(sorted_tensors));
    Ok(Value::Object(out))
}

fn hex_digest(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

#[cfg(test)]
#[path = "../../tests/unit/diff/safetensors.rs"]
mod tests;
