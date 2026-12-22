//! Unit tests for pairwise AI model tensor comparison.
use super::*;
use serde_json::json;

fn f32_bytes(values: &[f32]) -> Vec<u8> {
    values
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect()
}

#[test]
fn compares_numpy_payload_deltas() {
    let left = f32_bytes(&[1.0, 2.0]);
    let right = f32_bytes(&[1.0, 2.5]);
    let left_value = json!({
        "dtype": "<f4",
        "shape": [2],
        "fortran_order": false,
        "data_offset": 0,
    });
    let right_value = left_value.clone();
    let comparisons = compare_model_numeric(
        FileKind::Numpy,
        FileKind::Numpy,
        &left,
        &right,
        &left_value,
        &right_value,
    );
    assert_eq!(comparisons.len(), 1);
    let comparison = &comparisons[0];
    assert_eq!(comparison.path, "$.data");
    assert_eq!(comparison.elements, 2);
    assert_eq!(comparison.changed_values, 1);
    assert!((comparison.max_abs_delta - 0.5).abs() < 1e-6);
    assert!((comparison.mean_abs_delta - 0.25).abs() < 1e-6);
    assert!(comparison.cosine_similarity.unwrap() > 0.99);
}

#[test]
fn compares_safetensors_and_gguf_named_tensors() {
    let mut left_bytes = vec![0u8; 8];
    left_bytes.extend_from_slice(&f32_bytes(&[1.0, 2.0]));
    let mut right_bytes = vec![0u8; 8];
    right_bytes.extend_from_slice(&f32_bytes(&[1.0, 3.0]));
    let left_value = json!({
        "header_len": 0,
        "tensors": {
            "weight": {
                "dtype": "F32",
                "shape": [2],
                "data_offsets": [0, 8],
            }
        }
    });
    let right_value = left_value.clone();
    let comparisons = compare_model_numeric(
        FileKind::Safetensors,
        FileKind::Safetensors,
        &left_bytes,
        &right_bytes,
        &left_value,
        &right_value,
    );
    assert_eq!(comparisons.len(), 1);
    assert_eq!(comparisons[0].path, "$.tensors.weight");
    assert_eq!(comparisons[0].changed_values, 1);
    assert!((comparisons[0].max_abs_delta - 1.0).abs() < 1e-6);

    let left_gguf = f32_bytes(&[1.0, 2.0]);
    let right_gguf = f32_bytes(&[1.0, 3.0]);
    let left_value = json!({
        "data_offset": 0,
        "tensors": [{
            "name": "blk.0.weight",
            "type": 0,
            "type_name": "F32",
            "dimensions": [2],
            "element_count": 2,
            "offset": 0,
            "tensor_bytes": 8,
        }]
    });
    let right_value = left_value.clone();
    let comparisons = compare_model_numeric(
        FileKind::Gguf,
        FileKind::Gguf,
        &left_gguf,
        &right_gguf,
        &left_value,
        &right_value,
    );
    assert_eq!(comparisons.len(), 1);
    assert_eq!(comparisons[0].path, "$.tensors.blk.0.weight");
    assert_eq!(comparisons[0].dtype, "F32");
    assert_eq!(comparisons[0].changed_values, 1);
    assert!((comparisons[0].mean_abs_delta - 0.5).abs() < 1e-6);
}

#[test]
fn compares_dequantized_gguf_quantized_tensors() {
    // fp16 1.0 = 0x3c00
    let mut left_block = 0x3c00u16.to_le_bytes().to_vec();
    for index in 0..16u8 {
        left_block.push(index | (index << 4));
    }
    let mut right_block = left_block.clone();
    right_block[2] = 0x01; // one low nibble changes from 0 to 1 (-8 -> -7)
    let left_value = json!({
        "data_offset": 0,
        "tensors": [{
            "name": "q",
            "type": 2,
            "type_name": "Q4_0",
            "dimensions": [32],
            "element_count": 32,
            "offset": 0,
            "tensor_bytes": 18,
        }]
    });
    let right_value = left_value.clone();
    let comparisons = compare_model_numeric(
        FileKind::Gguf,
        FileKind::Gguf,
        &left_block,
        &right_block,
        &left_value,
        &right_value,
    );
    assert_eq!(comparisons.len(), 1);
    let comparison = &comparisons[0];
    assert_eq!(comparison.dtype, "Q4_0");
    assert_eq!(comparison.elements, 32);
    assert_eq!(comparison.compared_elements, 32);
    assert!(!comparison.sampled);
    assert_eq!(comparison.changed_values, 1);
    assert!((comparison.max_abs_delta - 1.0).abs() < 1e-12);
    assert!((comparison.mean_abs_delta - 1.0 / 32.0).abs() < 1e-12);
}

#[test]
fn compares_onnx_raw_initializers_and_strips_layout_offsets() {
    let mut left_bytes = vec![0xAA, 0xBB];
    left_bytes.extend_from_slice(&f32_bytes(&[1.0, 2.0]));
    let mut right_bytes = vec![0xAA, 0xBB, 0xCC];
    right_bytes.extend_from_slice(&f32_bytes(&[1.0, 3.0]));
    let left_value = json!({
        "graph": {
            "initializers": [{
                "name": "W",
                "data_type": 1,
                "dims": [2],
                "raw_data_offset": 2,
                "raw_bytes": 8,
                "raw_data_placeholder": {
                    "raw_data_offset": 99
                }
            }]
        },
        "raw_data_offset": 7,
    });
    let mut right_value = left_value.clone();
    right_value["graph"]["initializers"][0]["raw_data_offset"] = json!(3);
    let comparisons = compare_model_numeric(
        FileKind::Onnx,
        FileKind::Onnx,
        &left_bytes,
        &right_bytes,
        &left_value,
        &right_value,
    );
    assert_eq!(comparisons.len(), 1);
    assert_eq!(comparisons[0].path, "$.graph.initializers.W");
    assert_eq!(comparisons[0].changed_values, 1);
    assert!((comparisons[0].max_abs_delta - 1.0).abs() < 1e-6);

    let mut stripped = left_value.clone();
    strip_model_layout_fields(FileKind::Onnx, &mut stripped);
    assert!(stripped.get("raw_data_offset").is_none());
    assert!(
        stripped["graph"]["initializers"][0]
            .get("raw_data_offset")
            .is_none()
    );
    assert!(
        stripped["graph"]["initializers"][0]["raw_data_placeholder"]
            .get("raw_data_offset")
            .is_none()
    );
}

#[test]
fn skips_incompatible_dtype_or_shape() {
    let left = f32_bytes(&[1.0, 2.0]);
    let right = f32_bytes(&[1.0, 2.0]);
    let left_value = json!({
        "dtype": "<f4",
        "shape": [2],
        "fortran_order": false,
        "data_offset": 0,
    });
    let mut right_value = left_value.clone();
    right_value["shape"] = json!([1, 2]);
    assert!(
        compare_model_numeric(
            FileKind::Numpy,
            FileKind::Numpy,
            &left,
            &right,
            &left_value,
            &right_value,
        )
        .is_empty()
    );
}
