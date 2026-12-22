//! Unit tests for the GGUF parser.
use super::*;
use serde_json::json;
use sha2::{Digest, Sha256};

fn sha256_hex(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn push_string(buf: &mut Vec<u8>, text: &str) {
    buf.extend_from_slice(&(text.len() as u64).to_le_bytes());
    buf.extend_from_slice(text.as_bytes());
}

fn array_bytes(element_type: u32, count: u64, values: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&element_type.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(values);
    out
}

fn raw_header(version: u32, tensor_count: u64, metadata_count: u64) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"GGUF");
    out.extend_from_slice(&version.to_le_bytes());
    out.extend_from_slice(&tensor_count.to_le_bytes());
    out.extend_from_slice(&metadata_count.to_le_bytes());
    out
}

struct GgufBuilder {
    version: u32,
    metadata: Vec<u8>,
    metadata_count: u64,
    infos: Vec<u8>,
    tensor_count: u64,
    data: Vec<u8>,
    alignment: u64,
}

impl GgufBuilder {
    fn new() -> Self {
        Self {
            version: 3,
            metadata: Vec::new(),
            metadata_count: 0,
            infos: Vec::new(),
            tensor_count: 0,
            data: Vec::new(),
            alignment: 32,
        }
    }

    fn meta_raw(&mut self, key: &str, value_type: u32, value: &[u8]) {
        push_string(&mut self.metadata, key);
        self.metadata.extend_from_slice(&value_type.to_le_bytes());
        self.metadata.extend_from_slice(value);
        self.metadata_count += 1;
    }

    fn meta_string(&mut self, key: &str, value: &str) {
        let mut encoded = Vec::new();
        push_string(&mut encoded, value);
        self.meta_raw(key, 8, &encoded);
    }

    fn meta_u32(&mut self, key: &str, value: u32) {
        self.meta_raw(key, 4, &value.to_le_bytes());
    }

    fn tensor(&mut self, name: &str, dims: &[u64], tensor_type: u32, offset: u64) {
        push_string(&mut self.infos, name);
        self.infos
            .extend_from_slice(&(dims.len() as u32).to_le_bytes());
        for &dim in dims {
            self.infos.extend_from_slice(&dim.to_le_bytes());
        }
        self.infos.extend_from_slice(&tensor_type.to_le_bytes());
        self.infos.extend_from_slice(&offset.to_le_bytes());
        self.tensor_count += 1;
    }

    fn header_prefix(&self) -> Vec<u8> {
        raw_header(self.version, self.tensor_count, self.metadata_count)
    }

    fn build_unpadded(&self) -> Vec<u8> {
        let mut out = self.header_prefix();
        out.extend_from_slice(&self.metadata);
        out.extend_from_slice(&self.infos);
        out
    }

    fn build(&self) -> Vec<u8> {
        let mut out = self.build_unpadded();
        let remainder = out.len() as u64 % self.alignment;
        if remainder != 0 {
            let pad = (self.alignment - remainder) as usize;
            out.resize(out.len() + pad, 0);
        }
        out.extend_from_slice(&self.data);
        out
    }
}

#[test]
fn parses_version3_metadata_and_tensors() {
    let mut builder = GgufBuilder::new();
    builder.meta_string("general.name", "tiny-model");
    builder.meta_u32("general.alignment", 32);
    builder.meta_raw("test.u8", 0, &[255]);
    builder.meta_raw("test.i8", 1, &(-5i8).to_le_bytes());
    builder.meta_raw("test.u16", 2, &65535u16.to_le_bytes());
    builder.meta_raw("test.i16", 3, &(-1234i16).to_le_bytes());
    builder.meta_raw("test.u32", 4, &4_000_000_000u32.to_le_bytes());
    builder.meta_raw("test.i32", 5, &(-2_000_000_000i32).to_le_bytes());
    builder.meta_raw("test.f32", 6, &1.5f32.to_le_bytes());
    builder.meta_raw("test.bool", 7, &[1]);
    builder.meta_string("test.string", "hello");
    let mut array = array_bytes(4, 3, &[]);
    for value in [1u32, 2, 3] {
        array.extend_from_slice(&value.to_le_bytes());
    }
    builder.meta_raw("test.array", 9, &array);
    builder.meta_raw("test.u64", 10, &u64::MAX.to_le_bytes());
    builder.meta_raw("test.i64", 11, &i64::MIN.to_le_bytes());
    builder.meta_raw("test.f64", 12, &2.25f64.to_le_bytes());
    builder.tensor("a", &[2, 2], 0, 0);
    builder.tensor("b", &[4], 1, 32);
    builder.data = (0..48u8).collect();

    let bytes = builder.build();
    let value = parse_gguf(&bytes).expect("valid gguf");
    assert_eq!(value["format"], json!("gguf"));
    assert_eq!(value["version"], json!(3));
    assert_eq!(value["tensor_count"], json!(2));
    assert_eq!(value["metadata_count"], json!(builder.metadata_count));
    assert_eq!(value["alignment"], json!(32));

    let metadata = value["metadata"].as_object().expect("metadata object");
    assert_eq!(metadata.len() as u64, builder.metadata_count);
    assert_eq!(metadata["general.name"], json!("tiny-model"));
    assert_eq!(metadata["general.alignment"], json!(32));
    assert_eq!(metadata["test.u8"], json!(255));
    assert_eq!(metadata["test.i8"], json!(-5));
    assert_eq!(metadata["test.u16"], json!(65535));
    assert_eq!(metadata["test.i16"], json!(-1234));
    assert_eq!(metadata["test.u32"], json!(4_000_000_000u64));
    assert_eq!(metadata["test.i32"], json!(-2_000_000_000i64));
    assert_eq!(metadata["test.f32"], json!(1.5));
    assert_eq!(metadata["test.bool"], json!(true));
    assert_eq!(metadata["test.string"], json!("hello"));
    assert_eq!(metadata["test.array"], json!([1, 2, 3]));
    assert_eq!(metadata["test.u64"], Value::from(u64::MAX));
    assert_eq!(metadata["test.i64"], Value::from(i64::MIN));
    assert_eq!(metadata["test.f64"], json!(2.25));

    let tensors = value["tensors"].as_array().expect("tensors array");
    assert_eq!(tensors.len(), 2);
    assert_eq!(tensors[0]["name"], json!("a"));
    assert_eq!(tensors[0]["dimensions"], json!([2, 2]));
    assert_eq!(tensors[0]["type"], json!(0));
    assert_eq!(tensors[0]["type_name"], json!("F32"));
    assert_eq!(tensors[0]["offset"], json!(0));
    assert_eq!(tensors[0]["data_bytes"], json!(32));
    assert_eq!(
        tensors[0]["data_sha256"],
        json!(sha256_hex(&builder.data[0..32]))
    );
    assert_eq!(tensors[0]["element_count"], json!(4));
    assert_eq!(tensors[0]["tensor_bytes"], json!(16));
    assert_eq!(
        tensors[0]["tensor_sha256"],
        json!(sha256_hex(&builder.data[0..16]))
    );
    assert_eq!(tensors[0]["padding_bytes"], json!(16));
    assert_eq!(tensors[0]["stats"]["elements"], json!(4));
    assert_eq!(tensors[1]["name"], json!("b"));
    assert_eq!(tensors[1]["dimensions"], json!([4]));
    assert_eq!(tensors[1]["type"], json!(1));
    assert_eq!(tensors[1]["type_name"], json!("F16"));
    assert_eq!(tensors[1]["offset"], json!(32));
    assert_eq!(tensors[1]["data_bytes"], json!(16));
    assert_eq!(
        tensors[1]["data_sha256"],
        json!(sha256_hex(&builder.data[32..48]))
    );
    assert_eq!(tensors[1]["tensor_bytes"], json!(8));
    assert_eq!(tensors[1]["stats"]["elements"], json!(4));
    assert_eq!(value["summary"]["total_parameters"], json!(8));
    assert_eq!(value["summary"]["total_tensor_bytes"], json!(24));
    assert_eq!(value["summary"]["type_counts"], json!({"F16": 1, "F32": 1}));
    assert_eq!(value["summary"]["zero_parameters"], 0);
    assert_eq!(value["summary"]["nonfinite_parameters"], 0);
}

#[test]
fn aggregates_zero_and_nonfinite_tensor_values_in_summary() {
    let mut builder = GgufBuilder::new();
    builder.tensor("mixed", &[4], 0, 0);
    let mut data = Vec::new();
    for value in [0.0f32, f32::NAN, 1.0, f32::NEG_INFINITY] {
        data.extend_from_slice(&value.to_le_bytes());
    }
    builder.data = data;
    let bytes = builder.build();
    let value = parse_gguf(&bytes).expect("valid gguf");
    let stats = &value["tensors"][0]["stats"];
    assert_eq!(stats["elements"], 4);
    assert_eq!(stats["finite_count"], 2);
    assert_eq!(stats["zero_count"], 1);
    assert_eq!(stats["nan_count"], 1);
    assert_eq!(stats["neg_inf_count"], 1);
    assert_eq!(value["summary"]["zero_parameters"], 1);
    assert_eq!(value["summary"]["nonfinite_parameters"], 2);
}

#[test]
fn dequantizes_q4_0_blocks_for_tensor_statistics() {
    let mut builder = GgufBuilder::new();
    builder.tensor("q", &[32], 2, 0);
    let mut block = Vec::new();
    block.extend_from_slice(&Half::f16_to_le(1.0));
    for index in 0..16u8 {
        // Both nibbles are index -> each half spans -8..7 with mean -0.5.
        block.push(index | (index << 4));
    }
    builder.data = block;
    let bytes = builder.build();
    let value = parse_gguf(&bytes).expect("valid Q4_0 gguf");
    let tensor = &value["tensors"][0];
    assert_eq!(tensor["type_name"], json!("Q4_0"));
    assert_eq!(tensor["tensor_bytes"], json!(18));
    assert_eq!(tensor["stats"]["elements"], json!(32));
    assert_eq!(tensor["stats"]["min"], json!(-8.0));
    assert_eq!(tensor["stats"]["max"], json!(7.0));
    assert_eq!(tensor["stats"]["mean"], json!(-0.5));
}

#[test]
fn dequantizes_other_supported_quantized_blocks() {
    // Q8_0: scale 0.5, values -2..5 with 32 entries repeating -> min -1, max 2.5, mean 0.75.
    let mut q8 = Vec::new();
    q8.extend_from_slice(&Half::f16_to_le(0.5));
    for index in 0..32u8 {
        let value = index as i8 - 10;
        q8.push(value as u8);
    }
    let mut builder = GgufBuilder::new();
    builder.tensor("q8", &[32], 8, 0);
    builder.data = q8;
    let value = parse_gguf(&builder.build()).expect("valid Q8_0 gguf");
    let tensor = &value["tensors"][0];
    assert_eq!(tensor["type_name"], json!("Q8_0"));
    assert_eq!(tensor["tensor_bytes"], json!(34));
    assert_eq!(tensor["stats"]["min"], json!(-5.0));
    assert_eq!(tensor["stats"]["max"], json!(10.5));
    assert_eq!(tensor["stats"]["mean"], json!(2.75));

    // Q4_1: scale 2.0, min 1.0, nibbles 0..15 -> values 1..31.
    let mut q41 = Vec::new();
    q41.extend_from_slice(&Half::f16_to_le(2.0));
    q41.extend_from_slice(&Half::f16_to_le(1.0));
    for index in 0..16u8 {
        q41.push(index | (index << 4));
    }
    let mut builder = GgufBuilder::new();
    builder.tensor("q41", &[32], 3, 0);
    builder.data = q41;
    let value = parse_gguf(&builder.build()).expect("valid Q4_1 gguf");
    let tensor = &value["tensors"][0];
    assert_eq!(tensor["type_name"], json!("Q4_1"));
    assert_eq!(tensor["tensor_bytes"], json!(20));
    assert_eq!(tensor["stats"]["min"], json!(1.0));
    assert_eq!(tensor["stats"]["max"], json!(31.0));
    assert_eq!(tensor["stats"]["mean"], json!(16.0));

    // Q5_0: scale 1.0, qh=0, nibbles 0..15 -> values -16..-1 (mean -8.5).
    let mut q50 = Vec::new();
    q50.extend_from_slice(&Half::f16_to_le(1.0));
    q50.extend_from_slice(&0u32.to_le_bytes());
    for index in 0..16u8 {
        q50.push(index | (index << 4));
    }
    let mut builder = GgufBuilder::new();
    builder.tensor("q50", &[32], 6, 0);
    builder.data = q50;
    let value = parse_gguf(&builder.build()).expect("valid Q5_0 gguf");
    let tensor = &value["tensors"][0];
    assert_eq!(tensor["type_name"], json!("Q5_0"));
    assert_eq!(tensor["tensor_bytes"], json!(22));
    assert_eq!(tensor["stats"]["min"], json!(-16.0));
    assert_eq!(tensor["stats"]["max"], json!(-1.0));
    assert_eq!(tensor["stats"]["mean"], json!(-8.5));

    // Q5_1: scale 1.0, min 0.5, qh=0, nibbles 0..15 -> values 0.5..15.5.
    let mut q51 = Vec::new();
    q51.extend_from_slice(&Half::f16_to_le(1.0));
    q51.extend_from_slice(&Half::f16_to_le(0.5));
    q51.extend_from_slice(&0u32.to_le_bytes());
    for index in 0..16u8 {
        q51.push(index | (index << 4));
    }
    let mut builder = GgufBuilder::new();
    builder.tensor("q51", &[32], 7, 0);
    builder.data = q51;
    let value = parse_gguf(&builder.build()).expect("valid Q5_1 gguf");
    let tensor = &value["tensors"][0];
    assert_eq!(tensor["type_name"], json!("Q5_1"));
    assert_eq!(tensor["tensor_bytes"], json!(24));
    assert_eq!(tensor["stats"]["min"], json!(0.5));
    assert_eq!(tensor["stats"]["max"], json!(15.5));
    assert_eq!(tensor["stats"]["mean"], json!(8.0));
}

struct Half;

impl Half {
    fn f16_to_le(value: f32) -> [u8; 2] {
        let bits = value.to_bits();
        let sign = ((bits >> 16) & 0x8000) as u16;
        let exponent = ((bits >> 23) & 0xff) as i32 - 127 + 15;
        let mantissa = ((bits >> 13) & 0x03ff) as u16;
        let encoded = if exponent <= 0 {
            sign
        } else if exponent >= 31 {
            sign | 0x7c00
        } else {
            sign | ((exponent as u16) << 10) | mantissa
        };
        encoded.to_le_bytes()
    }
}

#[test]
fn uses_default_and_custom_alignment() {
    let mut builder = GgufBuilder::new();
    builder.tensor("only", &[3], 0, 0);
    builder.data = vec![0x11; 12];
    let bytes = builder.build();
    let value = parse_gguf(&bytes).expect("default alignment");
    assert_eq!(value["alignment"], json!(32));
    assert_eq!(value["tensors"][0]["data_bytes"], json!(12));
    assert_eq!(
        value["tensors"][0]["data_sha256"],
        json!(sha256_hex(&builder.data))
    );

    let mut builder = GgufBuilder::new();
    builder.meta_u32("general.alignment", 16);
    builder.alignment = 16;
    builder.tensor("a", &[4], 0, 0);
    builder.tensor("b", &[4], 0, 16);
    builder.data = vec![0x22; 32];
    let bytes = builder.build();
    let value = parse_gguf(&bytes).expect("custom alignment");
    assert_eq!(value["alignment"], json!(16));
    assert_eq!(value["tensors"][0]["data_bytes"], json!(16));
    assert_eq!(value["tensors"][1]["data_bytes"], json!(16));
    assert_eq!(
        value["tensors"][0]["data_sha256"],
        json!(sha256_hex(&builder.data[0..16]))
    );
    assert_eq!(
        value["tensors"][1]["data_sha256"],
        json!(sha256_hex(&builder.data[16..32]))
    );
}

#[test]
fn handles_non_finite_floats_nested_arrays_and_version2() {
    let mut builder = GgufBuilder::new();
    builder.version = 2;
    builder.meta_raw("f32.nan", 6, &f32::from_bits(0x7fc0_0000).to_le_bytes());
    builder.meta_raw("f32.inf", 6, &f32::from_bits(0x7f80_0000).to_le_bytes());
    builder.meta_raw("f32.ninf", 6, &f32::from_bits(0xff80_0000).to_le_bytes());
    builder.meta_raw(
        "f64.nan",
        12,
        &f64::from_bits(0x7ff8_0000_0000_0000).to_le_bytes(),
    );
    builder.meta_raw("f64.inf", 12, &f64::INFINITY.to_le_bytes());
    builder.meta_raw("f64.ninf", 12, &f64::NEG_INFINITY.to_le_bytes());
    builder.meta_raw("bool.false", 7, &[0]);

    let mut strings = array_bytes(8, 2, &[]);
    push_string(&mut strings, "alpha");
    push_string(&mut strings, "beta");
    builder.meta_raw("array.strings", 9, &strings);

    let mut inner = array_bytes(4, 2, &[]);
    inner.extend_from_slice(&5u32.to_le_bytes());
    inner.extend_from_slice(&6u32.to_le_bytes());
    let outer = array_bytes(9, 1, &inner);
    builder.meta_raw("array.nested", 9, &outer);

    builder.tensor("last", &[], 0, 0);
    let bytes = builder.build();
    let value = parse_gguf(&bytes).expect("valid v2 gguf");
    assert_eq!(value["version"], json!(2));
    let metadata = &value["metadata"];
    assert_eq!(metadata["f32.nan"], json!("NaN"));
    assert_eq!(metadata["f32.inf"], json!("Infinity"));
    assert_eq!(metadata["f32.ninf"], json!("-Infinity"));
    assert_eq!(metadata["f64.nan"], json!("NaN"));
    assert_eq!(metadata["f64.inf"], json!("Infinity"));
    assert_eq!(metadata["f64.ninf"], json!("-Infinity"));
    assert_eq!(metadata["bool.false"], json!(false));
    assert_eq!(metadata["array.strings"], json!(["alpha", "beta"]));
    assert_eq!(metadata["array.nested"], json!([[5, 6]]));
    assert_eq!(value["tensors"][0]["dimensions"], json!([]));
    assert_eq!(value["tensors"][0]["data_bytes"], json!(0));
    assert_eq!(value["tensors"][0]["data_sha256"], json!(sha256_hex(&[])));
}

#[test]
fn handles_no_tensors_and_no_metadata() {
    let builder = GgufBuilder::new();
    let bytes = builder.build();
    let value = parse_gguf(&bytes).expect("empty gguf");
    assert_eq!(value["tensor_count"], json!(0));
    assert_eq!(value["metadata_count"], json!(0));
    assert_eq!(value["metadata"], json!({}));
    assert_eq!(value["tensors"], json!([]));
}

#[test]
fn rejects_bad_magic_version_and_truncation() {
    assert!(parse_gguf(b"GGUF").is_err());
    assert!(parse_gguf(b"GGML\x03\x00\x00\x00").is_err());
    assert!(parse_gguf(b"GGUF\x03\x00\x00\x00").is_err());

    for version in [0, 1, 4, u32::MAX] {
        let bytes = raw_header(version, 0, 0);
        let error = parse_gguf(&bytes).expect_err("unsupported version");
        assert!(error.contains("version"), "{error}");
    }

    let too_many_tensors = raw_header(3, MAX_ENTRIES + 1, 0);
    assert!(parse_gguf(&too_many_tensors).is_err());
    let too_many_metadata = raw_header(3, 0, MAX_ENTRIES + 1);
    assert!(parse_gguf(&too_many_metadata).is_err());

    let impossible_tensors = raw_header(3, 1000, 0);
    assert!(parse_gguf(&impossible_tensors).is_err());
    let impossible_metadata = raw_header(3, 0, 1000);
    assert!(parse_gguf(&impossible_metadata).is_err());

    let mut huge_string = raw_header(3, 0, 1);
    huge_string.extend_from_slice(&u64::MAX.to_le_bytes());
    huge_string.extend_from_slice(&[0u8; 64]);
    assert!(parse_gguf(&huge_string).is_err());

    let mut bad_key_utf8 = raw_header(3, 0, 1);
    bad_key_utf8.extend_from_slice(&2u64.to_le_bytes());
    bad_key_utf8.extend_from_slice(&[0xff, 0xfe]);
    bad_key_utf8.extend_from_slice(&[0u8; 32]);
    assert!(parse_gguf(&bad_key_utf8).is_err());
}

#[test]
fn rejects_bad_metadata_values() {
    let mut builder = GgufBuilder::new();
    builder.meta_raw("bad.bool", 7, &[2]);
    assert!(parse_gguf(&builder.build()).is_err());

    let mut builder = GgufBuilder::new();
    builder.meta_raw("bad.type", 13, &[]);
    assert!(parse_gguf(&builder.build()).is_err());

    let mut builder = GgufBuilder::new();
    let mut bad_utf8 = 1u64.to_le_bytes().to_vec();
    bad_utf8.push(0xff);
    builder.meta_raw("bad.utf8", 8, &bad_utf8);
    assert!(parse_gguf(&builder.build()).is_err());

    let mut builder = GgufBuilder::new();
    builder.meta_raw("bad.array.type", 9, &array_bytes(13, 0, &[]));
    assert!(parse_gguf(&builder.build()).is_err());

    let mut builder = GgufBuilder::new();
    builder.meta_raw(
        "bad.array.count",
        9,
        &array_bytes(4, MAX_ARRAY_ITEMS + 1, &[]),
    );
    assert!(parse_gguf(&builder.build()).is_err());

    let mut builder = GgufBuilder::new();
    builder.meta_raw("bad.array.truncated", 9, &array_bytes(4, 10, &[0u8; 4]));
    assert!(parse_gguf(&builder.build_unpadded()).is_err());

    let mut builder = GgufBuilder::new();
    let mut nested = array_bytes(4, 0, &[]);
    for _ in 0..40 {
        nested = array_bytes(9, 1, &nested);
    }
    builder.meta_raw("bad.array.deep", 9, &nested);
    assert!(parse_gguf(&builder.build_unpadded()).is_err());

    let mut builder = GgufBuilder::new();
    builder.meta_string("dup", "one");
    builder.meta_string("dup", "two");
    assert!(parse_gguf(&builder.build()).is_err());
}

#[test]
fn rejects_bad_alignment_and_tensor_layout() {
    let mut builder = GgufBuilder::new();
    builder.meta_u32("general.alignment", 0);
    assert!(parse_gguf(&builder.build()).is_err());

    let mut builder = GgufBuilder::new();
    builder.meta_string("general.alignment", "32");
    assert!(parse_gguf(&builder.build()).is_err());

    let mut builder = GgufBuilder::new();
    builder.meta_raw("general.alignment", 6, &32.0f32.to_le_bytes());
    assert!(parse_gguf(&builder.build()).is_err());

    let mut builder = GgufBuilder::new();
    builder.tensor("too-many-dims", &[1u64; 9], 0, 0);
    assert!(parse_gguf(&builder.build()).is_err());

    let mut builder = GgufBuilder::new();
    builder.tensor("unaligned", &[1], 0, 4);
    builder.data = vec![0u8; 64];
    let error = parse_gguf(&builder.build()).expect_err("unaligned offset");
    assert!(error.contains("aligned"), "{error}");

    let mut builder = GgufBuilder::new();
    builder.tensor("out-of-bounds", &[1], 0, 32);
    builder.data = vec![0u8; 4];
    assert!(parse_gguf(&builder.build()).is_err());

    let mut builder = GgufBuilder::new();
    builder.tensor("first", &[1], 0, 32);
    builder.tensor("second", &[1], 0, 0);
    builder.data = vec![0u8; 64];
    assert!(parse_gguf(&builder.build()).is_err());

    let mut builder = GgufBuilder::new();
    builder.tensor("a", &[1], 0, 0);
    builder.tensor("b", &[1], 0, 0);
    builder.data = vec![0u8; 32];
    assert!(parse_gguf(&builder.build()).is_err());

    let mut builder = GgufBuilder::new();
    builder.tensor("needs-padding", &[1], 0, 0);
    let unpadded = builder.build_unpadded();
    let error = parse_gguf(&unpadded).expect_err("missing alignment padding");
    assert!(
        error.contains("padding") || error.contains("truncated"),
        "{error}"
    );
}
