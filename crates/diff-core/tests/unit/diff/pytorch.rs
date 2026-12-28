//! Unit tests for the bounded PyTorch ZIP/pickle checkpoint parser.
use super::*;

#[allow(clippy::duplicate_mod)]
#[path = "../../support/malicious.rs"]
mod malicious;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::io::Write as _;

fn sha256_hex(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|byte| format!("{byte:02x}"))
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

fn x(value: &str) -> Vec<u8> {
    let mut out = vec![b'X'];
    out.extend_from_slice(&(value.len() as u32).to_le_bytes());
    out.extend_from_slice(value.as_bytes());
    out
}

fn global(module: &str, name: &str) -> Vec<u8> {
    let mut out = vec![b'c'];
    out.extend_from_slice(module.as_bytes());
    out.push(b'\n');
    out.extend_from_slice(name.as_bytes());
    out.push(b'\n');
    out
}

fn stack_global(module: &str, name: &str) -> Vec<u8> {
    let mut out = x(module);
    out.extend(x(name));
    out.push(0x93);
    out
}

fn k(value: u8) -> Vec<u8> {
    vec![b'K', value]
}

fn integer(value: i64) -> Vec<u8> {
    if let Ok(small) = u8::try_from(value) {
        return k(small);
    }
    match i32::try_from(value) {
        Ok(bin) => {
            let mut out = vec![b'J'];
            out.extend_from_slice(&bin.to_le_bytes());
            out
        }
        Err(_) => vec![b'K', 0],
    }
}

fn mark() -> Vec<u8> {
    vec![b'(']
}

fn tuple_items(items: &[Vec<u8>]) -> Vec<u8> {
    let mut out = mark();
    for item in items {
        out.extend_from_slice(item);
    }
    out.push(b't');
    out
}

fn ordered_dict(items: &[(Vec<u8>, Vec<u8>)]) -> Vec<u8> {
    let mut out = global("collections", "OrderedDict");
    out.push(b')');
    out.push(b'R');
    out.push(b'(');
    for (key, value) in items {
        out.extend_from_slice(key);
        out.extend_from_slice(value);
    }
    out.push(b'u');
    out
}

fn persistent_storage_new(storage_type: &str, key: &str, numel: u8) -> Vec<u8> {
    let mut out = tuple_items(&[
        x("storage"),
        global("torch", storage_type),
        x(key),
        x("cpu"),
        k(numel),
    ]);
    out.push(b'Q');
    out
}

fn persistent_storage_old(storage_type: &str, key: &str, numel: u8) -> Vec<u8> {
    let mut out = tuple_items(&[x(key), global("torch", storage_type), x("cpu"), k(numel)]);
    out.push(b'Q');
    out
}

fn tensor_v2(
    storage: Vec<u8>,
    offset: u8,
    shape: &[u8],
    stride: &[i64],
    requires_grad: bool,
    stack_global_call: bool,
) -> Vec<u8> {
    let size = tuple_items(&shape.iter().map(|dim| k(*dim)).collect::<Vec<_>>());
    let strides = tuple_items(&stride.iter().map(|dim| integer(*dim)).collect::<Vec<_>>());
    let hooks = ordered_dict(&[]);
    let args = tuple_items(&[
        storage,
        k(offset),
        size,
        strides,
        vec![if requires_grad { 0x88 } else { 0x89 }],
        hooks,
    ]);
    let mut out = if stack_global_call {
        stack_global("torch._utils", "_rebuild_tensor_v2")
    } else {
        global("torch._utils", "_rebuild_tensor_v2")
    };
    out.extend(args);
    out.push(b'R');
    out
}

fn wrap_parameter(inner: Vec<u8>, requires_grad: bool) -> Vec<u8> {
    let mut out = global("torch._utils", "_rebuild_parameter");
    out.extend(tuple_items(&[
        inner,
        vec![if requires_grad { 0x88 } else { 0x89 }],
        ordered_dict(&[]),
    ]));
    out.push(b'R');
    out
}

fn root_dict(entries: &[(Vec<u8>, Vec<u8>)]) -> Vec<u8> {
    let mut out = vec![0x80, 2, b'}', b'('];
    for (key, value) in entries {
        out.extend_from_slice(key);
        out.extend_from_slice(value);
    }
    out.push(b'u');
    out.push(b'.');
    out
}

fn checkpoint_zip(pickle: &[u8], storage_zero: &[u8], storage_one: &[u8]) -> Vec<u8> {
    zip_bytes(&[
        ("archive/data.pkl", pickle),
        ("archive/version", b"3\n"),
        ("archive/byteorder", b"little"),
        ("archive/data/0", storage_zero),
        ("archive/data/1", storage_one),
    ])
}

fn f32_le(values: &[f32]) -> Vec<u8> {
    values
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect()
}

fn sample_checkpoint() -> Vec<u8> {
    let weight = tensor_v2(
        persistent_storage_new("FloatStorage", "0", 4),
        0,
        &[2, 2],
        &[2, 1],
        false,
        false,
    );
    let bias = tensor_v2(
        persistent_storage_new("FloatStorage", "1", 2),
        0,
        &[2],
        &[1],
        false,
        false,
    );
    let state_dict = ordered_dict(&[(x("weight"), weight), (x("bias"), bias)]);
    let pickle = root_dict(&[(x("state_dict"), state_dict), (x("epoch"), k(3))]);
    let storage_zero: Vec<u8> = (0u8..16).collect();
    let storage_one: Vec<u8> = (16u8..24).collect();
    checkpoint_zip(&pickle, &storage_zero, &storage_one)
}

#[test]
fn parses_zip_checkpoint_tensors_and_storage_entries() {
    let storage_zero: Vec<u8> = (0u8..16).collect();
    let storage_one: Vec<u8> = (16u8..24).collect();
    let bytes = sample_checkpoint();
    let value = parse_pytorch(&bytes).expect("valid checkpoint");
    assert_eq!(value["format"], json!("pytorch"));
    assert_eq!(value["archive_version"], json!("3"));
    assert_eq!(value["byteorder"], json!("little"));
    assert_eq!(value["archive"]["data_pkl"], json!("archive/data.pkl"));
    assert_eq!(value["archive"]["prefix"], json!("archive"));
    assert_eq!(
        value["archive"]["entries"]["archive/data/0"]["bytes"],
        json!(16)
    );
    assert_eq!(
        value["archive"]["entries"]["archive/data/0"]["sha256"],
        json!(sha256_hex(&storage_zero))
    );
    assert_eq!(
        value["archive"]["entries"]["archive/data/1"]["sha256"],
        json!(sha256_hex(&storage_one))
    );
    assert_eq!(value["pickle"]["protocol"], json!(2));

    let weight = &value["pickle"]["tensors"]["state_dict.weight"];
    assert_eq!(weight["dtype"], json!("F32"));
    assert_eq!(weight["storage_type"], json!("FloatStorage"));
    assert_eq!(weight["storage_key"], json!("0"));
    assert_eq!(weight["shape"], json!([2, 2]));
    assert_eq!(weight["numel"], json!(4));
    assert_eq!(weight["stride"], json!([2, 1]));
    assert_eq!(weight["storage_offset"], json!(0));
    assert_eq!(weight["requires_grad"], json!(false));

    let bias = &value["pickle"]["tensors"]["state_dict.bias"];
    assert_eq!(bias["shape"], json!([2]));
    assert_eq!(bias["stride"], json!([1]));
    assert_eq!(bias["storage_key"], json!("1"));

    let weight_stats = &weight["stats"];
    assert_eq!(weight_stats["elements"], json!(4));
    assert_eq!(weight_stats["finite_count"], json!(4));
    assert_eq!(weight_stats["nan_count"], json!(0));
    assert!(weight_stats.get("sampled").is_none());
    assert_eq!(bias["stats"]["elements"], json!(2));

    let storage = &value["pickle"]["storages"]["0"];
    assert_eq!(storage["zip_entry"], json!("archive/data/0"));
    assert_eq!(storage["present"], json!(true));
    assert_eq!(storage["bytes"], json!(16));
    assert_eq!(storage["expected_bytes"], json!(16));
    assert_eq!(storage["bytes_match"], json!(true));
    assert_eq!(storage["sha256"], json!(sha256_hex(&storage_zero)));
    assert_eq!(storage["numel"], json!(4));
    assert_eq!(storage["location"], json!("cpu"));

    assert_eq!(value["summary"]["tensor_count"], json!(2));
    assert_eq!(value["summary"]["storage_count"], json!(2));
    assert_eq!(value["summary"]["total_tensor_parameters"], json!(6));
    assert_eq!(value["summary"]["total_storage_bytes"], json!(24));
    assert_eq!(value["summary"]["dtype_counts"], json!({"F32": 2}));
}

#[test]
fn parses_custom_prefix_old_storage_and_parameter_wrapper() {
    let inner = tensor_v2(
        persistent_storage_old("DoubleStorage", "7", 2),
        1,
        &[2],
        &[1],
        false,
        false,
    );
    let parameter = wrap_parameter(inner, true);
    let pickle = root_dict(&[(x("w"), parameter)]);
    let storage: Vec<u8> = (0u8..16).collect();
    let zip = zip_bytes(&[
        ("model/data.pkl", &pickle),
        ("model/version", b"2\n"),
        ("model/byteorder", b"little"),
        ("model/data/7", &storage),
    ]);
    let value = parse_pytorch(&zip).expect("custom prefix checkpoint");
    assert_eq!(value["archive"]["data_pkl"], json!("model/data.pkl"));
    assert_eq!(value["archive"]["prefix"], json!("model"));
    assert_eq!(value["archive_version"], json!("2"));
    let tensor = &value["pickle"]["tensors"]["w"];
    assert_eq!(tensor["dtype"], json!("F64"));
    assert_eq!(tensor["storage_type"], json!("DoubleStorage"));
    assert_eq!(tensor["storage_key"], json!("7"));
    assert_eq!(tensor["shape"], json!([2]));
    assert_eq!(tensor["storage_offset"], json!(1));
    assert_eq!(tensor["requires_grad"], json!(true));
    let storage_value = &value["pickle"]["storages"]["7"];
    assert_eq!(storage_value["zip_entry"], json!("model/data/7"));
    assert_eq!(storage_value["present"], json!(true));
    assert_eq!(storage_value["expected_bytes"], json!(16));
    assert_eq!(storage_value["bytes_match"], json!(true));
    assert_eq!(storage_value["sha256"], json!(sha256_hex(&storage)));
}

#[test]
fn parses_protocol_4_frames_and_stack_global() {
    let tensor = tensor_v2(
        persistent_storage_new("HalfStorage", "0", 2),
        0,
        &[2],
        &[1],
        false,
        true,
    );
    let pickle = root_dict(&[(x("t"), tensor)]);
    let body = pickle.get(2..).expect("protocol prefix");
    let mut framed = vec![0x80, 4, 0x95];
    framed.extend_from_slice(&(body.len() as u64).to_le_bytes());
    framed.extend_from_slice(body);
    let storage: Vec<u8> = vec![0, 0, 0x3c, 0, 0x00, 0x3c, 0, 0];
    let zip = checkpoint_zip(&framed, &storage, &[]);
    let value = parse_pytorch(&zip).expect("protocol 4 checkpoint");
    assert_eq!(value["pickle"]["protocol"], json!(4));
    assert_eq!(value["pickle"]["tensors"]["t"]["dtype"], json!("F16"));
    assert_eq!(value["pickle"]["tensors"]["t"]["shape"], json!([2]));
}

#[test]
fn reports_missing_storage_and_bytes_mismatch() {
    let tensor = tensor_v2(
        persistent_storage_new("FloatStorage", "0", 5),
        0,
        &[4],
        &[1],
        false,
        false,
    );
    let pickle = root_dict(&[(x("t"), tensor)]);
    let zip = zip_bytes(&[("archive/data.pkl", &pickle), ("archive/data/0", &[0u8; 8])]);
    let value = parse_pytorch(&zip).expect("mismatched storage");
    let storage = &value["pickle"]["storages"]["0"];
    assert_eq!(storage["present"], json!(true));
    assert_eq!(storage["expected_bytes"], json!(20));
    assert_eq!(storage["bytes"], json!(8));
    assert_eq!(storage["bytes_match"], json!(false));
    assert_eq!(
        value["pickle"]["tensors"]["t"]["stats_status"],
        json!("storage_size_mismatch")
    );

    let missing_pickle = root_dict(&[(
        x("t"),
        tensor_v2(
            persistent_storage_new("ByteStorage", "9", 1),
            0,
            &[1],
            &[1],
            false,
            false,
        ),
    )]);
    let zip = zip_bytes(&[("archive/data.pkl", &missing_pickle)]);
    let value = parse_pytorch(&zip).expect("missing storage entry");
    assert_eq!(value["pickle"]["storages"]["9"]["present"], json!(false));
    assert_eq!(
        value["pickle"]["storages"]["9"]["zip_entry"],
        json!("archive/data/9")
    );
    assert_eq!(
        value["pickle"]["tensors"]["t"]["stats_status"],
        json!("storage_missing")
    );
}

#[test]
fn computes_contiguous_and_strided_tensor_stats() {
    let contiguous_storage = f32_le(&[1.0, -2.0, 0.0, 4.0]);
    let contiguous = tensor_v2(
        persistent_storage_new("FloatStorage", "0", 4),
        0,
        &[2, 2],
        &[2, 1],
        false,
        false,
    );
    let pickle = root_dict(&[(x("w"), contiguous)]);
    let zip = checkpoint_zip(&pickle, &contiguous_storage, &[]);
    let value = parse_pytorch(&zip).expect("contiguous checkpoint");
    let stats = &value["pickle"]["tensors"]["w"]["stats"];
    assert_eq!(stats["elements"], json!(4));
    assert_eq!(stats["finite_count"], json!(4));
    assert_eq!(stats["zero_count"], json!(1));
    assert_eq!(stats["min"], json!(-2.0));
    assert_eq!(stats["max"], json!(4.0));
    assert_eq!(stats["abs_max"], json!(4.0));
    assert!((stats["mean"].as_f64().unwrap() - 0.75).abs() < 1e-12);
    assert!((stats["mean_abs"].as_f64().unwrap() - 1.75).abs() < 1e-12);

    let strided_storage = f32_le(&[10.0, 20.0, 30.0, 40.0, 50.0, 60.0]);
    let strided = tensor_v2(
        persistent_storage_new("FloatStorage", "0", 6),
        1,
        &[2, 2],
        &[3, 1],
        false,
        false,
    );
    let pickle = root_dict(&[(x("w"), strided)]);
    let zip = checkpoint_zip(&pickle, &strided_storage, &[]);
    let value = parse_pytorch(&zip).expect("strided checkpoint");
    let stats = &value["pickle"]["tensors"]["w"]["stats"];
    assert_eq!(stats["elements"], json!(4));
    assert_eq!(stats["min"], json!(20.0));
    assert_eq!(stats["max"], json!(60.0));
    assert_eq!(stats["mean"], json!(40.0));
}

#[test]
fn computes_negative_and_zero_stride_stats() {
    let storage = f32_le(&[1.0, 2.0, 3.0]);
    let reversed = tensor_v2(
        persistent_storage_new("FloatStorage", "0", 3),
        2,
        &[3],
        &[-1],
        false,
        false,
    );
    let pickle = root_dict(&[(x("r"), reversed)]);
    let zip = checkpoint_zip(&pickle, &storage, &[]);
    let value = parse_pytorch(&zip).expect("negative stride checkpoint");
    let stats = &value["pickle"]["tensors"]["r"]["stats"];
    assert_eq!(stats["elements"], json!(3));
    assert_eq!(stats["min"], json!(1.0));
    assert_eq!(stats["max"], json!(3.0));
    assert_eq!(stats["mean"], json!(2.0));

    let broadcast = tensor_v2(
        persistent_storage_new("FloatStorage", "0", 3),
        1,
        &[3],
        &[0],
        false,
        false,
    );
    let pickle = root_dict(&[(x("b"), broadcast)]);
    let zip = checkpoint_zip(&pickle, &storage, &[]);
    let value = parse_pytorch(&zip).expect("zero stride checkpoint");
    let stats = &value["pickle"]["tensors"]["b"]["stats"];
    assert_eq!(stats["elements"], json!(3));
    assert_eq!(stats["min"], json!(2.0));
    assert_eq!(stats["max"], json!(2.0));
    assert_eq!(stats["mean"], json!(2.0));
}

#[test]
fn respects_big_endian_byteorder_for_tensor_stats() {
    let storage: Vec<u8> = [1i16, -3, 7]
        .iter()
        .flat_map(|value| value.to_be_bytes())
        .collect();
    let tensor = tensor_v2(
        persistent_storage_new("ShortStorage", "0", 3),
        0,
        &[3],
        &[1],
        false,
        false,
    );
    let pickle = root_dict(&[(x("t"), tensor)]);
    let zip = zip_bytes(&[
        ("archive/data.pkl", &pickle),
        ("archive/version", b"3\n"),
        ("archive/byteorder", b"big\n"),
        ("archive/data/0", &storage),
    ]);
    let value = parse_pytorch(&zip).expect("big endian checkpoint");
    assert_eq!(value["byteorder"], json!("big"));
    let stats = &value["pickle"]["tensors"]["t"]["stats"];
    assert_eq!(stats["elements"], json!(3));
    assert_eq!(stats["min"], json!(-3.0));
    assert_eq!(stats["max"], json!(7.0));
}

#[test]
fn handles_non_finite_values_unsupported_dtype_and_bad_layout() {
    let storage = f32_le(&[f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.0, 2.0]);
    let tensor = tensor_v2(
        persistent_storage_new("FloatStorage", "0", 5),
        0,
        &[5],
        &[1],
        false,
        false,
    );
    let pickle = root_dict(&[(x("t"), tensor)]);
    let zip = checkpoint_zip(&pickle, &storage, &[]);
    let value = parse_pytorch(&zip).expect("non-finite checkpoint");
    let stats = &value["pickle"]["tensors"]["t"]["stats"];
    assert_eq!(stats["elements"], json!(5));
    assert_eq!(stats["finite_count"], json!(2));
    assert_eq!(stats["nan_count"], json!(1));
    assert_eq!(stats["pos_inf_count"], json!(1));
    assert_eq!(stats["neg_inf_count"], json!(1));
    assert_eq!(stats["zero_count"], json!(1));
    assert_eq!(stats["min"], json!(0.0));
    assert_eq!(stats["max"], json!(2.0));
    assert_eq!(stats["mean"], json!(1.0));

    let complex = tensor_v2(
        persistent_storage_new("ComplexFloatStorage", "0", 1),
        0,
        &[1],
        &[1],
        false,
        false,
    );
    let pickle = root_dict(&[(x("c"), complex)]);
    let zip = checkpoint_zip(&pickle, &[0u8; 8], &[]);
    let value = parse_pytorch(&zip).expect("complex checkpoint");
    let tensor = &value["pickle"]["tensors"]["c"];
    assert_eq!(tensor["dtype"], json!("C64"));
    assert!(tensor.get("stats").is_none());
    assert_eq!(tensor["stats_status"], json!("unsupported_dtype"));

    let overlapping = tensor_v2(
        persistent_storage_new("FloatStorage", "0", 2),
        1,
        &[2],
        &[1],
        false,
        false,
    );
    let pickle = root_dict(&[(x("o"), overlapping)]);
    let zip = checkpoint_zip(&pickle, &f32_le(&[1.0, 2.0]), &[]);
    let value = parse_pytorch(&zip).expect("out of bounds checkpoint");
    let tensor = &value["pickle"]["tensors"]["o"];
    assert!(tensor.get("stats").is_none());
    assert_eq!(tensor["stats_status"], json!("storage_out_of_bounds"));
}

#[test]
fn rejects_non_zip_truncated_and_malformed_inputs() {
    assert!(parse_pytorch(b"not a zip archive").is_err());
    let valid = sample_checkpoint();
    let truncated = &valid[..valid.len() - 12];
    assert!(parse_pytorch(truncated).is_err());

    let no_pickle = zip_bytes(&[("archive/data/0", &[1u8, 2, 3])]);
    let error = parse_pytorch(&no_pickle).expect_err("missing data.pkl");
    assert!(error.contains("data.pkl"), "{error}");

    let bad_pickle = zip_bytes(&[("archive/data.pkl", b"\x80\x02}q\x00(")]);
    assert!(parse_pytorch(&bad_pickle).is_err());

    let mut unknown_opcode = vec![0x80, 0x02];
    unknown_opcode.push(b'Z');
    unknown_opcode.push(b'.');
    let bad = zip_bytes(&[("archive/data.pkl", &unknown_opcode)]);
    assert!(parse_pytorch(&bad).is_err());

    let mut bad_reduce = global("torch._utils", "_rebuild_tensor_v2");
    bad_reduce.extend(k(1));
    bad_reduce.push(b'R');
    bad_reduce.push(b'.');
    let bad = zip_bytes(&[("archive/data.pkl", &bad_reduce)]);
    assert!(parse_pytorch(&bad).is_err());

    let mut unterminated = root_dict(&[]);
    unterminated.pop();
    let bad = zip_bytes(&[("archive/data.pkl", &unterminated)]);
    assert!(parse_pytorch(&bad).is_err());
}

#[test]
fn detects_pytorch_zip_headers() {
    let valid = sample_checkpoint();
    assert!(looks_like_pytorch_zip(&valid));
    let plain = zip_bytes(&[("readme.txt", b"hello")]);
    assert!(!looks_like_pytorch_zip(&plain));
    assert!(!looks_like_pytorch_zip(b"not a zip"));
    let root_pickle = zip_bytes(&[("data.pkl", b"\x80\x02}.")]);
    assert!(looks_like_pytorch_zip(&root_pickle));
}

#[test]
fn pytorch_survives_generic_malformed_corpus() {
    let seed = sample_checkpoint();
    malicious::audit_parser("pytorch", &seed, &[], parse_pytorch);
}
