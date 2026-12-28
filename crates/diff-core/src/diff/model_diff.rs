//! Pairwise numeric comparison for AI model tensor payloads.
//!
//! Parsers produce side-local summaries; this module pairs tensors that have
//! the same name, dtype and shape across both sides and computes numerical
//! delta metrics directly from their raw bytes.

use crate::diff::tensor_stats::{
    Endian, RawComparison, compare_raw, numpy_scalar_type, onnx_scalar_type,
    safetensors_scalar_type,
};
use crate::model::{FileKind, NumericComparison};
use serde_json::Value;
use std::collections::BTreeMap;

pub fn compare_model_numeric(
    left_kind: FileKind,
    right_kind: FileKind,
    left_bytes: &[u8],
    right_bytes: &[u8],
    left_value: &Value,
    right_value: &Value,
) -> Vec<NumericComparison> {
    if left_kind != right_kind {
        return Vec::new();
    }
    let mut comparisons = Vec::new();
    match left_kind {
        FileKind::Numpy => compare_numpy(
            left_bytes,
            right_bytes,
            left_value,
            right_value,
            &mut comparisons,
        ),
        FileKind::Safetensors => compare_safetensors(
            left_bytes,
            right_bytes,
            left_value,
            right_value,
            &mut comparisons,
        ),
        FileKind::Gguf => compare_gguf(
            left_bytes,
            right_bytes,
            left_value,
            right_value,
            &mut comparisons,
        ),
        FileKind::Onnx => compare_onnx(
            left_bytes,
            right_bytes,
            left_value,
            right_value,
            &mut comparisons,
        ),
        FileKind::PyTorch => crate::diff::pytorch::compare_pytorch(
            left_bytes,
            right_bytes,
            left_value,
            right_value,
            &mut comparisons,
        ),
        _ => {}
    }
    comparisons
}

fn compare_numpy(
    left_bytes: &[u8],
    right_bytes: &[u8],
    left_value: &Value,
    right_value: &Value,
    out: &mut Vec<NumericComparison>,
) {
    let (Some(left_dtype), Some(right_dtype)) = (
        left_value.get("dtype").and_then(Value::as_str),
        right_value.get("dtype").and_then(Value::as_str),
    ) else {
        return;
    };
    if left_dtype != right_dtype
        || left_value.get("shape") != right_value.get("shape")
        || left_value.get("fortran_order") != right_value.get("fortran_order")
    {
        return;
    }
    let (Some((scalar, endian)), Some(left_offset), Some(right_offset)) = (
        numpy_scalar_type(left_dtype),
        left_value.get("data_offset").and_then(Value::as_u64),
        right_value.get("data_offset").and_then(Value::as_u64),
    ) else {
        return;
    };
    let (Some(left), Some(right)) = (
        slice_from(left_bytes, left_offset, usize::MAX),
        slice_from(right_bytes, right_offset, usize::MAX),
    ) else {
        return;
    };
    let Some(comparison) = compare_raw(left, right, scalar, endian, endian) else {
        return;
    };
    out.push(to_comparison("$.data", left_dtype, comparison));
}

fn compare_safetensors(
    left_bytes: &[u8],
    right_bytes: &[u8],
    left_value: &Value,
    right_value: &Value,
    out: &mut Vec<NumericComparison>,
) {
    let (Some(left_header_len), Some(right_header_len)) = (
        left_value.get("header_len").and_then(Value::as_u64),
        right_value.get("header_len").and_then(Value::as_u64),
    ) else {
        return;
    };
    let (Some(left_data_start), Some(right_data_start)) = (
        left_header_len.checked_add(8),
        right_header_len.checked_add(8),
    ) else {
        return;
    };
    let (Some(left_tensors), Some(right_tensors)) = (
        left_value.get("tensors").and_then(Value::as_object),
        right_value.get("tensors").and_then(Value::as_object),
    ) else {
        return;
    };
    for (name, left_tensor) in left_tensors {
        let Some(right_tensor) = right_tensors.get(name) else {
            continue;
        };
        let (Some(dtype), Some(right_dtype)) = (
            left_tensor.get("dtype").and_then(Value::as_str),
            right_tensor.get("dtype").and_then(Value::as_str),
        ) else {
            continue;
        };
        if dtype != right_dtype
            || left_tensor.get("shape") != right_tensor.get("shape")
            || left_tensor.get("shape").is_none()
        {
            continue;
        }
        let Some(scalar) = safetensors_scalar_type(dtype) else {
            continue;
        };
        let (Some(left_range), Some(right_range)) = (offsets(left_tensor), offsets(right_tensor))
        else {
            continue;
        };
        let (Some(left_offset), Some(left_len)) = (
            left_data_start.checked_add(left_range.0),
            left_range.1.checked_sub(left_range.0),
        ) else {
            continue;
        };
        let (Some(right_offset), Some(right_len)) = (
            right_data_start.checked_add(right_range.0),
            right_range.1.checked_sub(right_range.0),
        ) else {
            continue;
        };
        if left_len != right_len {
            continue;
        }
        let (Some(left), Some(right)) = (
            slice_from(left_bytes, left_offset, left_len as usize),
            slice_from(right_bytes, right_offset, right_len as usize),
        ) else {
            continue;
        };
        if let Some(comparison) = compare_raw(left, right, scalar, Endian::Little, Endian::Little) {
            out.push(to_comparison(
                &format!("$.tensors.{name}"),
                dtype,
                comparison,
            ));
        }
    }
}

fn compare_gguf(
    left_bytes: &[u8],
    right_bytes: &[u8],
    left_value: &Value,
    right_value: &Value,
    out: &mut Vec<NumericComparison>,
) {
    let (Some(left_data_offset), Some(right_data_offset)) = (
        left_value.get("data_offset").and_then(Value::as_u64),
        right_value.get("data_offset").and_then(Value::as_u64),
    ) else {
        return;
    };
    let (Some(left_tensors), Some(right_tensors)) = (
        left_value.get("tensors").and_then(Value::as_array),
        right_value.get("tensors").and_then(Value::as_array),
    ) else {
        return;
    };
    let mut right_by_name: BTreeMap<&str, &Value> = BTreeMap::new();
    for tensor in right_tensors {
        if let Some(name) = tensor.get("name").and_then(Value::as_str) {
            right_by_name.entry(name).or_insert(tensor);
        }
    }
    for left_tensor in left_tensors {
        let Some(name) = left_tensor.get("name").and_then(Value::as_str) else {
            continue;
        };
        let Some(right_tensor) = right_by_name.get(name).copied() else {
            continue;
        };
        if left_tensor.get("type") != right_tensor.get("type")
            || left_tensor.get("dimensions") != right_tensor.get("dimensions")
        {
            continue;
        }
        let (Some(tensor_type), Some(left_offset), Some(right_offset)) = (
            left_tensor
                .get("type")
                .and_then(Value::as_u64)
                .and_then(|value| u32::try_from(value).ok()),
            left_tensor.get("offset").and_then(Value::as_u64),
            right_tensor.get("offset").and_then(Value::as_u64),
        ) else {
            continue;
        };
        let Some(elements) = left_tensor.get("element_count").and_then(Value::as_u64) else {
            continue;
        };
        let (Some(left_len), Some(right_len)) = (
            left_tensor.get("tensor_bytes").and_then(Value::as_u64),
            right_tensor.get("tensor_bytes").and_then(Value::as_u64),
        ) else {
            continue;
        };
        if left_len != right_len {
            continue;
        }
        let (Some(left_abs), Some(right_abs)) = (
            left_data_offset.checked_add(left_offset),
            right_data_offset.checked_add(right_offset),
        ) else {
            continue;
        };
        let (Some(left), Some(right)) = (
            slice_from(left_bytes, left_abs, left_len as usize),
            slice_from(right_bytes, right_abs, right_len as usize),
        ) else {
            continue;
        };
        if let Some(comparison) =
            crate::diff::gguf::compare_gguf_payload(tensor_type, left, right, elements)
        {
            let dtype = left_tensor
                .get("type_name")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            out.push(to_comparison(
                &format!("$.tensors.{name}"),
                dtype,
                comparison,
            ));
        }
    }
}

fn compare_onnx(
    left_bytes: &[u8],
    right_bytes: &[u8],
    left_value: &Value,
    right_value: &Value,
    out: &mut Vec<NumericComparison>,
) {
    let (Some(left_initializers), Some(right_initializers)) = (
        left_value
            .get("graph")
            .and_then(|graph| graph.get("initializers"))
            .and_then(Value::as_array),
        right_value
            .get("graph")
            .and_then(|graph| graph.get("initializers"))
            .and_then(Value::as_array),
    ) else {
        return;
    };
    let mut right_by_name: BTreeMap<&str, &Value> = BTreeMap::new();
    for tensor in right_initializers {
        if let Some(name) = tensor.get("name").and_then(Value::as_str) {
            right_by_name.entry(name).or_insert(tensor);
        }
    }
    for left_tensor in left_initializers {
        let Some(name) = left_tensor.get("name").and_then(Value::as_str) else {
            continue;
        };
        let Some(right_tensor) = right_by_name.get(name).copied() else {
            continue;
        };
        if left_tensor.get("data_type") != right_tensor.get("data_type")
            || left_tensor.get("dims") != right_tensor.get("dims")
        {
            continue;
        }
        let (Some(data_type), Some(left_offset), Some(right_offset)) = (
            left_tensor.get("data_type").and_then(Value::as_i64),
            left_tensor.get("raw_data_offset").and_then(Value::as_u64),
            right_tensor.get("raw_data_offset").and_then(Value::as_u64),
        ) else {
            continue;
        };
        let Some(scalar) = onnx_scalar_type(data_type) else {
            continue;
        };
        let (Some(left_len), Some(right_len)) = (
            left_tensor.get("raw_bytes").and_then(Value::as_u64),
            right_tensor.get("raw_bytes").and_then(Value::as_u64),
        ) else {
            continue;
        };
        if left_len != right_len {
            continue;
        }
        let (Some(left), Some(right)) = (
            slice_from(left_bytes, left_offset, left_len as usize),
            slice_from(right_bytes, right_offset, right_len as usize),
        ) else {
            continue;
        };
        if let Some(comparison) = compare_raw(left, right, scalar, Endian::Little, Endian::Little) {
            out.push(to_comparison(
                &format!("$.graph.initializers.{name}"),
                scalar.label(),
                comparison,
            ));
        }
    }
}

/// Remove layout offsets that are only needed for numeric comparison so they
/// do not appear as spurious structural changes when surrounding fields move.
pub fn strip_model_layout_fields(kind: FileKind, value: &mut Value) {
    match kind {
        FileKind::Numpy | FileKind::Gguf => {
            strip_object_key(value, "data_offset");
        }
        FileKind::Onnx => {
            strip_object_key(value, "raw_data_offset");
        }
        FileKind::Lmdb | FileKind::BerkeleyDb => {
            strip_object_key(value, "physical");
        }
        FileKind::RocksDbSstable => {
            strip_object_key(value, "physical");
            strip_object_key(value, "block_counts");
            strip_object_key(value, "compression_histogram");
        }
        _ => {}
    }
}

fn strip_object_key(value: &mut Value, key: &str) {
    match value {
        Value::Object(map) => {
            map.remove(key);
            for child in map.values_mut() {
                strip_object_key(child, key);
            }
        }
        Value::Array(items) => {
            for child in items {
                strip_object_key(child, key);
            }
        }
        _ => {}
    }
}

fn offsets(tensor: &Value) -> Option<(u64, u64)> {
    let offsets = tensor.get("data_offsets")?.as_array()?;
    if offsets.len() != 2 {
        return None;
    }
    Some((offsets[0].as_u64()?, offsets[1].as_u64()?))
}

fn slice_from(bytes: &[u8], offset: u64, length: usize) -> Option<&[u8]> {
    let start = usize::try_from(offset).ok()?;
    if length == usize::MAX {
        return bytes.get(start..);
    }
    let end = start.checked_add(length)?;
    bytes.get(start..end)
}

fn to_comparison(path: &str, dtype: &str, raw: RawComparison) -> NumericComparison {
    NumericComparison {
        path: path.to_string(),
        dtype: dtype.to_string(),
        elements: raw.elements,
        compared_elements: raw.compared_elements,
        sampled: raw.sampled,
        changed_values: raw.changed_values,
        max_abs_delta: raw.max_abs_delta,
        mean_abs_delta: raw.mean_abs_delta,
        relative_l2: raw.relative_l2,
        cosine_similarity: raw.cosine_similarity,
    }
}

#[cfg(test)]
#[path = "../../tests/unit/diff/model_diff.rs"]
mod tests;
