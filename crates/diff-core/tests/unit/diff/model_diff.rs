//! Unit tests for pairwise AI model tensor comparison.
use super::*;
use serde_json::json;
use std::io::Write as _;

fn f32_bytes(values: &[f32]) -> Vec<u8> {
    values
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect()
}

fn f32_be_bytes(values: &[f32]) -> Vec<u8> {
    values
        .iter()
        .flat_map(|value| value.to_be_bytes())
        .collect()
}

fn zip_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut buffer = Vec::new();
    {
        let mut writer = zip::ZipWriter::new(std::io::Cursor::new(&mut buffer));
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        for (name, data) in entries {
            writer.start_file(*name, options).expect("start zip entry");
            writer.write_all(data).expect("write zip entry");
        }
        writer.finish().expect("finish zip");
    }
    buffer
}

fn pytorch_zip(storage: &[u8]) -> Vec<u8> {
    zip_bytes(&[("archive/data.pkl", b"."), ("archive/data/0", storage)])
}

fn pytorch_value(
    dtype: &str,
    width: u64,
    shape: &[u64],
    stride: &[i64],
    offset: u64,
    storage_numel: u64,
) -> serde_json::Value {
    let numel: u64 = shape.iter().product();
    json!({
        "byteorder": "little",
        "archive": {"prefix": "archive"},
        "pickle": {
            "tensors": {
                "w": {
                    "dtype": dtype,
                    "shape": shape,
                    "numel": numel,
                    "stride": stride,
                    "storage_offset": offset,
                    "storage_key": "0",
                }
            },
            "storages": {
                "0": {
                    "dtype": dtype,
                    "zip_entry": "archive/data/0",
                    "present": true,
                    "numel": storage_numel,
                    "expected_bytes": storage_numel * width,
                }
            }
        }
    })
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
fn compares_pytorch_tensor_payloads_with_offsets_strides_and_byteorder() {
    let left_value = pytorch_value("F32", 4, &[2], &[1], 0, 2);
    let right_value = left_value.clone();
    let left_bytes = pytorch_zip(&f32_bytes(&[1.0, 2.0]));
    let right_bytes = pytorch_zip(&f32_bytes(&[1.0, 2.5]));
    let comparisons = compare_model_numeric(
        FileKind::PyTorch,
        FileKind::PyTorch,
        &left_bytes,
        &right_bytes,
        &left_value,
        &right_value,
    );
    assert_eq!(comparisons.len(), 1);
    let comparison = &comparisons[0];
    assert_eq!(comparison.path, "$.pickle.tensors.w");
    assert_eq!(comparison.dtype, "F32");
    assert_eq!(comparison.elements, 2);
    assert_eq!(comparison.compared_elements, 2);
    assert!(!comparison.sampled);
    assert_eq!(comparison.changed_values, 1);
    assert!((comparison.max_abs_delta - 0.5).abs() < 1e-6);
    assert!((comparison.mean_abs_delta - 0.25).abs() < 1e-6);
    assert!(comparison.cosine_similarity.unwrap() > 0.99);

    let same = compare_model_numeric(
        FileKind::PyTorch,
        FileKind::PyTorch,
        &left_bytes,
        &left_bytes,
        &left_value,
        &left_value,
    );
    assert_eq!(same.len(), 1);
    assert_eq!(same[0].changed_values, 0);
    assert_eq!(same[0].max_abs_delta, 0.0);
    assert_eq!(same[0].mean_abs_delta, 0.0);

    let strided_value = pytorch_value("F32", 4, &[2], &[1], 1, 4);
    let right_strided_value = strided_value.clone();
    let left_strided = pytorch_zip(&f32_bytes(&[99.0, 1.0, 2.0, 4.0]));
    let right_strided = pytorch_zip(&f32_bytes(&[99.0, 1.0, 3.0, 4.0]));
    let comparisons = compare_model_numeric(
        FileKind::PyTorch,
        FileKind::PyTorch,
        &left_strided,
        &right_strided,
        &strided_value,
        &right_strided_value,
    );
    assert_eq!(comparisons.len(), 1);
    assert_eq!(comparisons[0].elements, 2);
    assert_eq!(comparisons[0].changed_values, 1);
    assert!((comparisons[0].max_abs_delta - 1.0).abs() < 1e-6);

    let mut right_big = left_value.clone();
    right_big["byteorder"] = json!("big");
    let comparisons = compare_model_numeric(
        FileKind::PyTorch,
        FileKind::PyTorch,
        &left_bytes,
        &pytorch_zip(&f32_be_bytes(&[1.0, 2.0])),
        &left_value,
        &right_big,
    );
    assert_eq!(comparisons.len(), 1);
    assert_eq!(comparisons[0].changed_values, 0);
    assert_eq!(comparisons[0].max_abs_delta, 0.0);
}

#[test]
fn skips_unavailable_or_incompatible_pytorch_tensors() {
    let left_value = pytorch_value("F32", 4, &[2], &[1], 0, 2);
    let left_bytes = pytorch_zip(&f32_bytes(&[1.0, 2.0]));
    let right_bytes = pytorch_zip(&f32_bytes(&[1.0, 3.0]));

    let mut mismatched_shape = left_value.clone();
    mismatched_shape["pickle"]["tensors"]["w"]["shape"] = json!([1, 2]);
    mismatched_shape["pickle"]["tensors"]["w"]["numel"] = json!(2);
    mismatched_shape["pickle"]["tensors"]["w"]["stride"] = json!([2, 1]);
    assert!(
        compare_model_numeric(
            FileKind::PyTorch,
            FileKind::PyTorch,
            &left_bytes,
            &right_bytes,
            &left_value,
            &mismatched_shape,
        )
        .is_empty()
    );

    let mut missing_tensor = left_value.clone();
    missing_tensor["pickle"]["tensors"] = json!({});
    assert!(
        compare_model_numeric(
            FileKind::PyTorch,
            FileKind::PyTorch,
            &left_bytes,
            &right_bytes,
            &left_value,
            &missing_tensor,
        )
        .is_empty()
    );

    let missing_storage = zip_bytes(&[("archive/data.pkl", b".")]);
    assert!(
        compare_model_numeric(
            FileKind::PyTorch,
            FileKind::PyTorch,
            &left_bytes,
            &missing_storage,
            &left_value,
            &left_value,
        )
        .is_empty()
    );

    assert!(
        compare_model_numeric(
            FileKind::PyTorch,
            FileKind::PyTorch,
            b"not a zip",
            &right_bytes,
            &left_value,
            &left_value,
        )
        .is_empty()
    );

    let short_storage = pytorch_zip(&[0u8; 4]);
    assert!(
        compare_model_numeric(
            FileKind::PyTorch,
            FileKind::PyTorch,
            &left_bytes,
            &short_storage,
            &left_value,
            &left_value,
        )
        .is_empty()
    );

    let mut unsupported = left_value.clone();
    unsupported["pickle"]["tensors"]["w"]["dtype"] = json!("C64");
    assert!(
        compare_model_numeric(
            FileKind::PyTorch,
            FileKind::PyTorch,
            &left_bytes,
            &right_bytes,
            &unsupported,
            &unsupported,
        )
        .is_empty()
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
