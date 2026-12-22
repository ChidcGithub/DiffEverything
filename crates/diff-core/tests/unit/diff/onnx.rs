//! Unit tests for the ONNX semantic parser, compiled as a child of `diff::onnx`.
use super::*;
use serde_json::json;
use sha2::{Digest, Sha256};

fn pb_varint(mut value: u64, out: &mut Vec<u8>) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            break;
        }
        out.push(byte | 0x80);
    }
}

fn pb_tag(field: u32, wire: u8, out: &mut Vec<u8>) {
    pb_varint(u64::from((field << 3) | u32::from(wire)), out);
}

fn pb_varint_field(field: u32, value: u64, out: &mut Vec<u8>) {
    pb_tag(field, WT_VARINT, out);
    pb_varint(value, out);
}

fn pb_len_field(field: u32, bytes: &[u8], out: &mut Vec<u8>) {
    pb_tag(field, WT_LEN, out);
    pb_varint(bytes.len() as u64, out);
    out.extend_from_slice(bytes);
}

fn pb_str_field(field: u32, value: &str, out: &mut Vec<u8>) {
    pb_len_field(field, value.as_bytes(), out);
}

fn pb_fixed32_field(field: u32, bits: u32, out: &mut Vec<u8>) {
    pb_tag(field, WT_FIXED32, out);
    out.extend_from_slice(&bits.to_le_bytes());
}

fn pb_float_field(field: u32, value: f32, out: &mut Vec<u8>) {
    pb_fixed32_field(field, value.to_bits(), out);
}

fn pb_fixed64_field(field: u32, bits: u64, out: &mut Vec<u8>) {
    pb_tag(field, WT_FIXED64, out);
    out.extend_from_slice(&bits.to_le_bytes());
}

fn expected_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    out
}

fn expected_sha(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

fn packed_varints(values: &[u64]) -> Vec<u8> {
    let mut out = Vec::new();
    for value in values {
        pb_varint(*value, &mut out);
    }
    out
}

fn packed_f32s(values: &[f32]) -> Vec<u8> {
    let mut out = Vec::new();
    for value in values {
        out.extend_from_slice(&value.to_le_bytes());
    }
    out
}

fn packed_f64s(values: &[f64]) -> Vec<u8> {
    let mut out = Vec::new();
    for value in values {
        out.extend_from_slice(&value.to_le_bytes());
    }
    out
}

fn string_entry(key: &str, value: &str) -> Vec<u8> {
    let mut out = Vec::new();
    pb_str_field(1, key, &mut out);
    pb_str_field(2, value, &mut out);
    out
}

fn dimension_value(value: u64) -> Vec<u8> {
    let mut out = Vec::new();
    pb_varint_field(1, value, &mut out);
    out
}

fn dimension_param(param: &str) -> Vec<u8> {
    let mut out = Vec::new();
    pb_str_field(2, param, &mut out);
    out
}

fn shape_message(dims: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Vec::new();
    for dim in dims {
        pb_len_field(1, dim, &mut out);
    }
    out
}

fn tensor_type_message(elem_type: u64, shape: Option<&[u8]>) -> Vec<u8> {
    let mut out = Vec::new();
    pb_varint_field(1, elem_type, &mut out);
    if let Some(shape) = shape {
        pb_len_field(2, shape, &mut out);
    }
    out
}

fn value_info_tensor(name: &str, elem_type: u64, dims: &[Vec<u8>]) -> Vec<u8> {
    let shape = shape_message(dims);
    let tensor_type = tensor_type_message(elem_type, Some(&shape));
    let mut type_proto = Vec::new();
    pb_len_field(1, &tensor_type, &mut type_proto);
    let mut out = Vec::new();
    pb_str_field(1, name, &mut out);
    pb_len_field(2, &type_proto, &mut out);
    out
}

#[test]
fn parses_model_graph_nodes_tensors_and_shapes() {
    let raw: Vec<u8> = (0u8..16).collect();
    let mut raw_tensor = Vec::new();
    let dims_packed = packed_varints(&[2, 2]);
    pb_len_field(1, &dims_packed, &mut raw_tensor);
    pb_varint_field(2, 1, &mut raw_tensor);
    pb_str_field(8, "w", &mut raw_tensor);
    pb_len_field(9, &raw, &mut raw_tensor);

    let mut bias_tensor = Vec::new();
    let bias_dims = packed_varints(&[2]);
    pb_len_field(1, &bias_dims, &mut bias_tensor);
    pb_varint_field(2, 1, &mut bias_tensor);
    let bias_values = packed_f32s(&[0.5, -1.25]);
    pb_len_field(4, &bias_values, &mut bias_tensor);
    pb_str_field(8, "bias", &mut bias_tensor);

    let mut attribute = Vec::new();
    pb_str_field(1, "alpha", &mut attribute);
    pb_float_field(2, 1.5, &mut attribute);
    pb_varint_field(20, 1, &mut attribute);

    let mut node = Vec::new();
    pb_str_field(1, "x", &mut node);
    pb_str_field(1, "y", &mut node);
    pb_str_field(2, "z", &mut node);
    pb_str_field(3, "add_0", &mut node);
    pb_str_field(4, "Add", &mut node);
    pb_len_field(5, &attribute, &mut node);
    pb_str_field(6, "elementwise sum", &mut node);
    pb_str_field(7, "ai.onnx", &mut node);

    let mut graph = Vec::new();
    pb_len_field(1, &node, &mut graph);
    pb_str_field(2, "main", &mut graph);
    pb_len_field(5, &raw_tensor, &mut graph);
    pb_len_field(5, &bias_tensor, &mut graph);
    let input_x = value_info_tensor("x", 1, &[dimension_value(2), dimension_param("batch")]);
    let output_z = value_info_tensor("z", 1, &[dimension_value(2), dimension_param("batch")]);
    let value_info = value_info_tensor("z", 6, &[]);
    pb_len_field(11, &input_x, &mut graph);
    pb_len_field(12, &output_z, &mut graph);
    pb_len_field(13, &value_info, &mut graph);
    pb_str_field(10, "graph doc", &mut graph);

    let mut opset = Vec::new();
    pb_str_field(1, "", &mut opset);
    pb_varint_field(2, 18, &mut opset);

    let mut model = Vec::new();
    pb_varint_field(1, 9, &mut model);
    pb_str_field(2, "tester", &mut model);
    pb_str_field(3, "1.0", &mut model);
    pb_str_field(4, "ai.test", &mut model);
    pb_varint_field(5, 3, &mut model);
    pb_str_field(6, "model doc", &mut model);
    pb_len_field(7, &graph, &mut model);
    pb_len_field(8, &opset, &mut model);
    pb_len_field(14, &string_entry("z", "last"), &mut model);
    pb_len_field(14, &string_entry("a", "first"), &mut model);
    pb_len_field(14, &string_entry("author", "unit"), &mut model);

    let value = parse_onnx(&model).unwrap();
    assert_eq!(value["ir_version"], 9);
    assert_eq!(value["producer_name"], "tester");
    assert_eq!(value["producer_version"], "1.0");
    assert_eq!(value["domain"], "ai.test");
    assert_eq!(value["model_version"], 3);
    assert_eq!(value["doc_string"], "model doc");
    assert_eq!(
        value["opset_import"],
        json!([{ "domain": "", "version": 18 }])
    );
    assert_eq!(
        value["metadata_props"],
        json!({ "a": "first", "author": "unit", "z": "last" })
    );
    let metadata_keys: Vec<&str> = value["metadata_props"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(metadata_keys, vec!["a", "author", "z"]);

    let graph = &value["graph"];
    assert_eq!(graph["name"], "main");
    assert_eq!(graph["doc_string"], "graph doc");

    let node = &graph["nodes"][0];
    assert_eq!(node["name"], "add_0");
    assert_eq!(node["op_type"], "Add");
    assert_eq!(node["input"], json!(["x", "y"]));
    assert_eq!(node["output"], json!(["z"]));
    assert_eq!(node["domain"], "ai.onnx");
    assert_eq!(node["doc_string"], "elementwise sum");
    let attr = &node["attribute"][0];
    assert_eq!(attr["name"], "alpha");
    assert_eq!(attr["f"], 1.5);
    assert_eq!(attr["type"], 1);
    assert_eq!(attr["type_label"], "FLOAT");

    let input = &graph["inputs"][0];
    assert_eq!(input["name"], "x");
    let tensor_type = &input["type"]["tensor_type"];
    assert_eq!(tensor_type["elem_type"], 1);
    assert_eq!(tensor_type["elem_type_label"], "FLOAT");
    assert_eq!(tensor_type["shape"]["dim"][0]["dim_value"], 2);
    assert_eq!(tensor_type["shape"]["dim"][1]["dim_param"], "batch");

    assert_eq!(graph["outputs"][0]["name"], "z");
    assert_eq!(
        graph["value_info"][0]["type"]["tensor_type"]["shape"]["dim"],
        json!([])
    );

    let raw_out = &graph["initializers"][0];
    assert_eq!(raw_out["name"], "w");
    assert_eq!(raw_out["data_type"], 1);
    assert_eq!(raw_out["data_type_label"], "FLOAT");
    assert_eq!(raw_out["dims"], json!([2, 2]));
    assert_eq!(raw_out["element_count"], 4);
    assert_eq!(raw_out["raw_bytes"], 16);
    assert_eq!(raw_out["raw_sha256"], expected_sha(&raw));
    let raw_position = model
        .windows(raw.len())
        .position(|window| window == raw)
        .expect("raw tensor payload position");
    assert_eq!(raw_out["raw_data_offset"], json!(raw_position));
    assert_eq!(raw_out["stats"]["elements"], 4);
    assert_eq!(raw_out["stats"]["finite_count"], 4);

    let bias_out = &graph["initializers"][1];
    assert_eq!(bias_out["name"], "bias");
    assert_eq!(bias_out["dims"], json!([2]));
    assert_eq!(bias_out["float_data_count"], 2);
    assert_eq!(bias_out["stats"]["elements"], 2);
    assert_eq!(bias_out["stats"]["mean"], -0.375);
    assert_eq!(bias_out["float_data"], json!([0.5, -1.25]));
    assert_eq!(graph["summary"]["node_count"], 1);
    assert_eq!(graph["summary"]["operator_counts"], json!({"Add": 1}));
    assert_eq!(graph["summary"]["initializer_count"], 2);
    assert_eq!(graph["summary"]["parameter_count"], 6);
    assert_eq!(graph["summary"]["zero_parameters"], 0);
    assert_eq!(graph["summary"]["nonfinite_parameters"], 0);
    assert_eq!(graph["summary"]["initializer_raw_bytes"], 16);
    assert_eq!(value["summary"], graph["summary"]);

    // Parsing is deterministic.
    assert_eq!(value, parse_onnx(&model).unwrap());
    assert_eq!(
        serde_json::to_string(&value).unwrap(),
        serde_json::to_string(&parse_onnx(&model).unwrap()).unwrap()
    );
}

#[test]
fn preserves_unknown_fields_and_hashes_large_tensors() {
    let values: Vec<f32> = (0..300).map(|index| index as f32 * 0.5).collect();
    let mut typed_tensor = Vec::new();
    let dims = packed_varints(&[300]);
    pb_len_field(1, &dims, &mut typed_tensor);
    pb_varint_field(2, 1, &mut typed_tensor);
    let packed = packed_f32s(&values);
    pb_len_field(4, &packed, &mut typed_tensor);
    pb_str_field(8, "big", &mut typed_tensor);

    let raw_data: Vec<u8> = (0..5000).map(|index| ((index * 31) % 251) as u8).collect();
    let mut raw_tensor = Vec::new();
    pb_varint_field(2, 7, &mut raw_tensor);
    pb_str_field(8, "raw_big", &mut raw_tensor);
    pb_len_field(9, &raw_data, &mut raw_tensor);

    let mut node = Vec::new();
    pb_str_field(4, "Relu", &mut node);
    pb_fixed32_field(77, 0x0102_0304, &mut node);

    let mut graph = Vec::new();
    pb_len_field(5, &typed_tensor, &mut graph);
    pb_len_field(5, &raw_tensor, &mut graph);
    pb_len_field(1, &node, &mut graph);

    let mut model = Vec::new();
    pb_len_field(7, &graph, &mut model);

    let mut raw_unknown_varint = Vec::new();
    pb_varint_field(99, 7, &mut raw_unknown_varint);
    model.extend_from_slice(&raw_unknown_varint);
    let mut raw_unknown_len = Vec::new();
    pb_len_field(100, b"hello", &mut raw_unknown_len);
    model.extend_from_slice(&raw_unknown_len);
    let big_unknown = vec![0xabu8; 100];
    let mut raw_unknown_big = Vec::new();
    pb_len_field(101, &big_unknown, &mut raw_unknown_big);
    model.extend_from_slice(&raw_unknown_big);

    let value = parse_onnx(&model).unwrap();
    assert_eq!(
        value["$unknown"]["99"],
        json!([expected_hex(&raw_unknown_varint)])
    );
    assert_eq!(
        value["$unknown"]["100"],
        json!([expected_hex(&raw_unknown_len)])
    );
    assert_eq!(
        value["$unknown"]["101"],
        json!([format!("sha256:{}", expected_sha(&raw_unknown_big))])
    );

    let mut raw_fixed = Vec::new();
    pb_fixed32_field(77, 0x0102_0304, &mut raw_fixed);
    assert_eq!(
        value["graph"]["nodes"][0]["$unknown"]["77"],
        json!([expected_hex(&raw_fixed)])
    );

    let big = &value["graph"]["initializers"][0];
    assert_eq!(big["name"], "big");
    assert_eq!(big["dims"], json!([300]));
    assert_eq!(big["float_data_count"], 300);
    assert!(big.get("float_data").is_none());
    assert_eq!(big["float_data_sha256"], expected_sha(&packed));

    let raw_out = &value["graph"]["initializers"][1];
    assert_eq!(raw_out["name"], "raw_big");
    assert_eq!(raw_out["data_type"], 7);
    assert_eq!(raw_out["data_type_label"], "INT64");
    assert_eq!(raw_out["dims"], json!([]));
    assert_eq!(raw_out["raw_bytes"], 5000);
    assert_eq!(raw_out["raw_sha256"], expected_sha(&raw_data));
}

#[test]
fn decodes_attributes_typed_tensors_and_recursive_types() {
    // Attribute with packed ints.
    let mut ints_attr = Vec::new();
    pb_str_field(1, "axes", &mut ints_attr);
    let ints = packed_varints(&[1, (-2i64) as u64, 3]);
    pb_len_field(8, &ints, &mut ints_attr);
    pb_varint_field(20, 7, &mut ints_attr);

    // Attribute with strings, including one that is not UTF-8.
    let mut strings_attr = Vec::new();
    pb_str_field(1, "names", &mut strings_attr);
    pb_len_field(9, b"ok", &mut strings_attr);
    pb_len_field(9, &[0xff, 0x00], &mut strings_attr);
    pb_varint_field(20, 8, &mut strings_attr);

    // Attribute with NaN float and bytes string.
    let mut nan_attr = Vec::new();
    pb_str_field(1, "nan", &mut nan_attr);
    pb_fixed32_field(2, f32::NAN.to_bits(), &mut nan_attr);
    let mut bytes_attr = Vec::new();
    pb_str_field(1, "raw", &mut bytes_attr);
    pb_len_field(4, &[0xde, 0xad, 0xbe, 0xef], &mut bytes_attr);

    // Attribute holding a tensor with int32_data (mixed packed + unpacked).
    let mut tensor = Vec::new();
    let tdims = packed_varints(&[3]);
    pb_len_field(1, &tdims, &mut tensor);
    pb_varint_field(2, 6, &mut tensor);
    let int32_packed = packed_varints(&[(-1i64) as u64, 2]);
    pb_len_field(5, &int32_packed, &mut tensor);
    pb_varint_field(5, 300, &mut tensor);
    pb_str_field(8, "idx", &mut tensor);
    let mut tensor_attr = Vec::new();
    pb_str_field(1, "indices", &mut tensor_attr);
    pb_len_field(5, &tensor, &mut tensor_attr);
    pb_varint_field(20, 4, &mut tensor_attr);

    // Attribute holding a nested graph.
    let mut inner_node = Vec::new();
    pb_str_field(4, "Identity", &mut inner_node);
    pb_str_field(1, "a", &mut inner_node);
    pb_str_field(2, "b", &mut inner_node);
    let mut inner_graph = Vec::new();
    pb_len_field(1, &inner_node, &mut inner_graph);
    pb_str_field(2, "body", &mut inner_graph);
    let mut graph_attr = Vec::new();
    pb_str_field(1, "body", &mut graph_attr);
    pb_len_field(6, &inner_graph, &mut graph_attr);
    pb_varint_field(20, 5, &mut graph_attr);

    // Attribute holding a type proto (sequence of float tensor).
    let shape = shape_message(&[dimension_value(4)]);
    let tensor_type = tensor_type_message(1, Some(&shape));
    let mut elem_type = Vec::new();
    pb_len_field(1, &tensor_type, &mut elem_type);
    let mut sequence_type = Vec::new();
    pb_len_field(1, &elem_type, &mut sequence_type);
    let mut type_proto = Vec::new();
    pb_len_field(4, &sequence_type, &mut type_proto);
    let mut type_attr = Vec::new();
    pb_str_field(1, "types", &mut type_attr);
    pb_len_field(14, &type_proto, &mut type_attr);
    pb_str_field(21, "ref", &mut type_attr);

    let mut node = Vec::new();
    pb_str_field(4, "Custom", &mut node);
    let attrs = [
        &ints_attr,
        &strings_attr,
        &nan_attr,
        &bytes_attr,
        &tensor_attr,
        &graph_attr,
        &type_attr,
    ];
    for attr in attrs {
        pb_len_field(5, attr.as_slice(), &mut node);
    }

    // Typed tensor with multiple data kinds.
    let mut multi = Vec::new();
    let mdims = packed_varints(&[2, 2]);
    pb_len_field(1, &mdims, &mut multi);
    pb_varint_field(2, 11, &mut multi);
    let doubles = packed_f64s(&[1.5, -2.25]);
    pb_len_field(10, &doubles, &mut multi);
    let mut unpacked_double = Vec::new();
    pb_fixed64_field(10, 4.5f64.to_bits(), &mut unpacked_double);
    multi.extend_from_slice(&unpacked_double);
    let uint64s = packed_varints(&[7, 9]);
    pb_len_field(11, &uint64s, &mut multi);
    pb_len_field(6, b"hi", &mut multi);
    pb_len_field(6, &[0xff, 0x01], &mut multi);

    // ValueInfo with map, sequence, optional and sparse tensor types.
    let map_value_shape = shape_message(&[dimension_param("n")]);
    let map_value_tensor = tensor_type_message(1, Some(&map_value_shape));
    let mut map_value_type = Vec::new();
    pb_len_field(1, &map_value_tensor, &mut map_value_type);
    let mut map_type = Vec::new();
    pb_varint_field(1, 8, &mut map_type);
    pb_len_field(2, &map_value_type, &mut map_type);
    let mut map_vi_type = Vec::new();
    pb_len_field(5, &map_type, &mut map_vi_type);
    let mut map_vi = Vec::new();
    pb_str_field(1, "m", &mut map_vi);
    pb_len_field(2, &map_vi_type, &mut map_vi);

    let seq_shape = shape_message(&[dimension_value(4)]);
    let seq_tensor = tensor_type_message(1, Some(&seq_shape));
    let mut seq_inner = Vec::new();
    pb_len_field(1, &seq_tensor, &mut seq_inner);
    let mut seq_type = Vec::new();
    pb_len_field(1, &seq_inner, &mut seq_type);
    let mut seq_vi_type = Vec::new();
    pb_len_field(4, &seq_type, &mut seq_vi_type);
    let mut seq_vi = Vec::new();
    pb_str_field(1, "seq", &mut seq_vi);
    pb_len_field(2, &seq_vi_type, &mut seq_vi);

    let opt_type = {
        let mut opt = Vec::new();
        pb_len_field(1, &seq_inner, &mut opt);
        opt
    };
    let mut opt_vi_type = Vec::new();
    pb_len_field(9, &opt_type, &mut opt_vi_type);
    let mut opt_vi = Vec::new();
    pb_str_field(1, "opt", &mut opt_vi);
    pb_len_field(2, &opt_vi_type, &mut opt_vi);

    let sparse_type = tensor_type_message(2, Some(&shape));
    let mut sparse_vi_type = Vec::new();
    pb_len_field(8, &sparse_type, &mut sparse_vi_type);
    let mut sparse_vi = Vec::new();
    pb_str_field(1, "sp", &mut sparse_vi);
    pb_len_field(2, &sparse_vi_type, &mut sparse_vi);

    let mut graph = Vec::new();
    pb_len_field(1, &node, &mut graph);
    pb_len_field(5, &multi, &mut graph);
    pb_len_field(12, &map_vi, &mut graph);
    pb_len_field(12, &seq_vi, &mut graph);
    pb_len_field(12, &opt_vi, &mut graph);
    pb_len_field(12, &sparse_vi, &mut graph);

    let mut model = Vec::new();
    pb_len_field(7, &graph, &mut model);

    let value = parse_onnx(&model).unwrap();
    let attrs = &value["graph"]["nodes"][0]["attribute"];
    assert_eq!(attrs[0]["ints"], json!([1, -2, 3]));
    assert_eq!(attrs[0]["type"], 7);
    assert_eq!(attrs[0]["type_label"], "INTS");
    assert_eq!(attrs[1]["strings"], json!(["ok", { "$bytes": "/wA=" }]));
    assert_eq!(attrs[2]["f"], json!({ "$float": "nan" }));
    assert_eq!(attrs[3]["s"], json!({ "$bytes": "3q2+7w==" }));
    assert_eq!(attrs[4]["tensor"]["int32_data"], json!([-1, 2, 300]));
    assert_eq!(attrs[4]["tensor"]["int32_data_count"], 3);
    assert_eq!(attrs[4]["tensor"]["data_type_label"], "INT32");
    assert_eq!(attrs[5]["graph"]["nodes"][0]["op_type"], "Identity");
    assert_eq!(attrs[5]["graph"]["name"], "body");
    assert_eq!(
        attrs[6]["type_proto"]["sequence_type"]["elem_type"]["tensor_type"]["elem_type"],
        1
    );
    assert_eq!(attrs[6]["ref_attr_name"], "ref");

    let multi = &value["graph"]["initializers"][0];
    assert_eq!(multi["data_type"], 11);
    assert_eq!(multi["data_type_label"], "DOUBLE");
    assert_eq!(multi["dims"], json!([2, 2]));
    assert_eq!(multi["double_data_count"], 3);
    assert_eq!(multi["double_data"], json!([1.5, -2.25, 4.5]));
    assert_eq!(multi["uint64_data_count"], 2);
    assert_eq!(multi["uint64_data"], json!([7, 9]));
    assert_eq!(multi["string_data_count"], 2);
    assert_eq!(multi["string_data"], json!(["hi", { "$bytes": "/wE=" }]));

    let outputs = &value["graph"]["outputs"];
    assert_eq!(outputs[0]["name"], "m");
    assert_eq!(outputs[0]["type"]["map_type"]["key_type"], 8);
    assert_eq!(outputs[0]["type"]["map_type"]["key_type_label"], "STRING");
    assert_eq!(
        outputs[0]["type"]["map_type"]["value_type"]["tensor_type"]["shape"]["dim"][0]["dim_param"],
        "n"
    );
    assert_eq!(
        outputs[1]["type"]["sequence_type"]["elem_type"]["tensor_type"]["shape"]["dim"][0]["dim_value"],
        4
    );
    assert_eq!(
        outputs[2]["type"]["optional_type"]["elem_type"]["tensor_type"]["elem_type"],
        1
    );
    assert_eq!(
        outputs[3]["type"]["sparse_tensor_type"]["elem_type_label"],
        "UINT8"
    );
}

#[test]
fn tracks_raw_data_offsets_inside_nested_graphs() {
    let raw: Vec<u8> = vec![0xde, 0xad, 0xbe, 0xef, 0x13, 0x37, 0x42, 0x99];
    let mut tensor = Vec::new();
    let dims = packed_varints(&[2]);
    pb_len_field(1, &dims, &mut tensor);
    pb_varint_field(2, 1, &mut tensor);
    pb_str_field(8, "inner_w", &mut tensor);
    pb_len_field(9, &raw, &mut tensor);

    let mut inner_graph = Vec::new();
    pb_len_field(5, &tensor, &mut inner_graph);
    let mut graph_attr = Vec::new();
    pb_str_field(1, "body", &mut graph_attr);
    pb_len_field(6, &inner_graph, &mut graph_attr);
    let mut node = Vec::new();
    pb_str_field(4, "If", &mut node);
    pb_len_field(5, &graph_attr, &mut node);

    let mut graph = Vec::new();
    pb_len_field(1, &node, &mut graph);
    let mut model = Vec::new();
    pb_len_field(7, &graph, &mut model);

    let value = parse_onnx(&model).unwrap();
    let nested = &value["graph"]["nodes"][0]["attribute"][0]["graph"]["initializers"][0];
    let expected_position = model
        .windows(raw.len())
        .position(|window| window == raw)
        .expect("nested raw payload position");
    assert_eq!(nested["raw_data_offset"], json!(expected_position));
    assert_eq!(nested["stats"]["elements"], 2);

    let mut stripped = value.clone();
    crate::diff::model_diff::strip_model_layout_fields(crate::model::FileKind::Onnx, &mut stripped);
    assert!(nested.get("raw_data_offset").is_some());
    assert!(
        stripped["graph"]["nodes"][0]["attribute"][0]["graph"]["initializers"][0]
            .get("raw_data_offset")
            .is_none()
    );
}

#[test]
fn summarizes_typed_tensor_special_values() {
    let mut tensor = Vec::new();
    let dims = packed_varints(&[3]);
    pb_len_field(1, &dims, &mut tensor);
    pb_varint_field(2, 1, &mut tensor);
    let values = packed_f32s(&[0.0, f32::NAN, f32::INFINITY]);
    pb_len_field(4, &values, &mut tensor);
    pb_str_field(8, "special", &mut tensor);

    let mut graph = Vec::new();
    pb_len_field(5, &tensor, &mut graph);
    let mut model = Vec::new();
    pb_len_field(7, &graph, &mut model);

    let value = parse_onnx(&model).unwrap();
    let stats = &value["graph"]["initializers"][0]["stats"];
    assert_eq!(stats["elements"], 3);
    assert_eq!(stats["finite_count"], 1);
    assert_eq!(stats["zero_count"], 1);
    assert_eq!(stats["nan_count"], 1);
    assert_eq!(stats["pos_inf_count"], 1);
    assert_eq!(value["summary"]["zero_parameters"], 1);
    assert_eq!(value["summary"]["nonfinite_parameters"], 2);
    assert!(value["summary"].get("stats_sampled").is_none());
}

#[test]
fn hashes_large_typed_and_string_tensors() {
    let floats: Vec<f32> = (0..257).map(|index| index as f32).collect();
    let doubles: Vec<f64> = (0..257).map(|index| index as f64).collect();
    let int64s: Vec<u64> = (0..257).map(|index| (-(index as i64)) as u64).collect();
    let uint64s: Vec<u64> = (0..257).map(|index| index as u64).collect();
    let mut tensor = Vec::new();
    pb_varint_field(2, 11, &mut tensor);
    let floats_packed = packed_f32s(&floats);
    pb_len_field(4, &floats_packed, &mut tensor);
    let doubles_packed = packed_f64s(&doubles);
    pb_len_field(10, &doubles_packed, &mut tensor);
    pb_len_field(7, &packed_varints(&int64s), &mut tensor);
    pb_len_field(11, &packed_varints(&uint64s), &mut tensor);
    for index in 0..257u32 {
        pb_len_field(6, &index.to_le_bytes(), &mut tensor);
    }

    let mut graph = Vec::new();
    pb_len_field(5, &tensor, &mut graph);
    let mut model = Vec::new();
    pb_len_field(7, &graph, &mut model);

    let value = parse_onnx(&model).unwrap();
    let out = &value["graph"]["initializers"][0];
    assert_eq!(out["float_data_count"], 257);
    assert!(out.get("float_data").is_none());
    assert_eq!(out["float_data_sha256"], expected_sha(&floats_packed));
    assert_eq!(out["double_data_count"], 257);
    assert_eq!(out["double_data_sha256"], expected_sha(&doubles_packed));

    let mut int64_canonical = Vec::new();
    for raw in &int64s {
        int64_canonical.extend_from_slice(&(*raw as i64).to_le_bytes());
    }
    assert_eq!(out["int64_data_count"], 257);
    assert_eq!(out["int64_data_sha256"], expected_sha(&int64_canonical));

    let mut uint64_canonical = Vec::new();
    for raw in &uint64s {
        uint64_canonical.extend_from_slice(&raw.to_le_bytes());
    }
    assert_eq!(out["uint64_data_count"], 257);
    assert_eq!(out["uint64_data_sha256"], expected_sha(&uint64_canonical));

    let mut string_canonical = Vec::new();
    for index in 0..257u32 {
        let bytes = index.to_le_bytes();
        string_canonical.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
        string_canonical.extend_from_slice(&bytes);
    }
    assert_eq!(out["string_data_count"], 257);
    assert!(out.get("string_data").is_none());
    assert_eq!(out["string_data_sha256"], expected_sha(&string_canonical));
}

#[test]
fn rejects_malformed_protobuf() {
    assert!(parse_onnx(&[]).is_err());
    // Truncated varint.
    assert!(parse_onnx(&[0x08, 0x80]).is_err());
    // Varint overflow in the tenth byte.
    let mut overflow = vec![0x08];
    overflow.extend_from_slice(&[0xff; 9]);
    overflow.push(0x02);
    assert!(parse_onnx(&overflow).is_err());
    // Truncated length-delimited payload.
    assert!(parse_onnx(&[0x12, 0x05, b'a', b'b']).is_err());
    // Length overflow.
    let mut huge_len = vec![0x12];
    pb_varint(u64::MAX, &mut huge_len);
    huge_len.extend_from_slice(b"abc");
    assert!(parse_onnx(&huge_len).is_err());
    // Invalid wire type.
    assert!(parse_onnx(&[0x0e]).is_err());
    // Field number zero.
    assert!(parse_onnx(&[0x00]).is_err());
    // Known field with the wrong wire type.
    assert!(parse_onnx(&[0x0a, 0x01, 0x00]).is_err());
    // Invalid UTF-8 in a string field.
    assert!(parse_onnx(&[0x12, 0x01, 0xff]).is_err());
    // Packed float length not a multiple of four.
    let mut bad_packed = Vec::new();
    let mut tensor = Vec::new();
    pb_len_field(4, &[0x00, 0x00, 0x80], &mut tensor);
    let mut graph = Vec::new();
    pb_len_field(5, &tensor, &mut graph);
    pb_len_field(7, &graph, &mut bad_packed);
    assert!(parse_onnx(&bad_packed).is_err());
    // Unknown field with invalid wire type is rejected too.
    assert!(parse_onnx(&[0x3e]).is_err());
    // Truncated fixed32 / fixed64 in unknown fields (field 9 is not in ModelProto).
    assert!(parse_onnx(&[0x4d, 0x01, 0x02]).is_err());
    assert!(parse_onnx(&[0x49, 0x01, 0x02, 0x03]).is_err());
    // Non-UTF-8 random bytes should not silently parse as a model.
    let value = parse_onnx(b"not an onnx model");
    assert!(value.is_err());
}

#[test]
fn rejects_excessive_nesting_depth() {
    // Build Graph -> Node -> Attribute -> Graph nesting well beyond the cap.
    let mut inner_attr = Vec::new();
    pb_str_field(1, "leaf", &mut inner_attr);
    for _ in 0..30 {
        let mut node = Vec::new();
        pb_len_field(5, &inner_attr, &mut node);
        let mut graph = Vec::new();
        pb_len_field(1, &node, &mut graph);
        let mut attr = Vec::new();
        pb_len_field(6, &graph, &mut attr);
        inner_attr = attr;
    }
    let mut node = Vec::new();
    pb_len_field(5, &inner_attr, &mut node);
    let mut graph = Vec::new();
    pb_len_field(1, &node, &mut graph);
    let mut model = Vec::new();
    pb_len_field(7, &graph, &mut model);
    assert!(parse_onnx(&model).is_err());
}
