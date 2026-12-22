//! Unit tests for the bounded TensorFlow Lite FlatBuffers parser.
use super::*;

#[allow(clippy::duplicate_mod)]
#[path = "../../support/malicious.rs"]
mod malicious;
use serde_json::json;
use sha2::{Digest, Sha256};

fn sha256_hex(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[derive(Clone)]
enum Cell {
    None,
    U8(u8),
    I8(i8),
    Bool(bool),
    I32(i32),
    U32(u32),
    Offset,
}

struct FbOut {
    buf: Vec<u8>,
}

struct BTable {
    pos: usize,
    slots: Vec<usize>,
}

impl FbOut {
    fn new() -> Self {
        let mut buf = vec![0u8; 8];
        buf[4..8].copy_from_slice(b"TFL3");
        Self { buf }
    }

    fn pad(&mut self, align: usize) {
        while !self.buf.len().is_multiple_of(align) {
            self.buf.push(0);
        }
    }

    fn write_u32(&mut self, pos: usize, value: u32) {
        self.buf[pos..pos + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn table(&mut self, cells: &[Cell]) -> BTable {
        self.pad(2);
        let vtable_pos = self.buf.len();
        let vtable_len = (4 + cells.len() * 2) as u16;
        let table_size = (8 + cells.len() * 8) as u16;
        self.buf.extend_from_slice(&vtable_len.to_le_bytes());
        self.buf.extend_from_slice(&table_size.to_le_bytes());
        for (index, cell) in cells.iter().enumerate() {
            let offset = match cell {
                Cell::None => 0u16,
                _ => (8 + index * 8) as u16,
            };
            self.buf.extend_from_slice(&offset.to_le_bytes());
        }
        self.pad(8);
        let pos = self.buf.len();
        let vtable_offset = (pos - vtable_pos) as i32;
        self.buf.extend_from_slice(&vtable_offset.to_le_bytes());
        self.buf.extend_from_slice(&[0; 4]);
        let mut slots = Vec::with_capacity(cells.len());
        for cell in cells {
            let slot = self.buf.len();
            slots.push(slot);
            let mut bytes = [0u8; 8];
            match cell {
                Cell::None | Cell::Offset => {}
                Cell::U8(value) => bytes[0] = *value,
                Cell::I8(value) => bytes[0] = *value as u8,
                Cell::Bool(value) => bytes[0] = u8::from(*value),
                Cell::I32(value) => bytes[..4].copy_from_slice(&value.to_le_bytes()),
                Cell::U32(value) => bytes[..4].copy_from_slice(&value.to_le_bytes()),
            }
            self.buf.extend_from_slice(&bytes);
        }
        BTable { pos, slots }
    }

    fn set_offset(&mut self, table: &BTable, index: usize, target: usize) {
        let slot = table.slots[index];
        let relative = target
            .checked_sub(slot)
            .expect("child object must follow parent offset slot");
        self.write_u32(slot, relative as u32);
    }

    fn set_vector_offset(&mut self, element_pos: usize, target: usize) {
        let relative = target
            .checked_sub(element_pos)
            .expect("child table must follow vector element");
        self.write_u32(element_pos, relative as u32);
    }

    fn string(&mut self, value: &str) -> usize {
        self.pad(4);
        let pos = self.buf.len();
        self.buf
            .extend_from_slice(&(value.len() as u32).to_le_bytes());
        self.buf.extend_from_slice(value.as_bytes());
        self.buf.push(0);
        pos
    }

    fn vector_offsets(&mut self, count: usize) -> (usize, Vec<usize>) {
        self.pad(4);
        let pos = self.buf.len();
        self.buf.extend_from_slice(&(count as u32).to_le_bytes());
        let mut elements = Vec::with_capacity(count);
        for index in 0..count {
            let element = pos + 4 + index * 4;
            self.buf.extend_from_slice(&0u32.to_le_bytes());
            elements.push(element);
        }
        (pos, elements)
    }

    fn vector_bytes(&mut self, bytes: &[u8]) -> usize {
        self.pad(4);
        let pos = self.buf.len();
        self.buf
            .extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        self.buf.extend_from_slice(bytes);
        pos
    }

    fn vector_i32(&mut self, values: &[i32]) -> usize {
        self.pad(4);
        let pos = self.buf.len();
        self.buf
            .extend_from_slice(&(values.len() as u32).to_le_bytes());
        for value in values {
            self.buf.extend_from_slice(&value.to_le_bytes());
        }
        pos
    }

    fn vector_f32(&mut self, values: &[f32]) -> usize {
        self.pad(4);
        let pos = self.buf.len();
        self.buf
            .extend_from_slice(&(values.len() as u32).to_le_bytes());
        for value in values {
            self.buf.extend_from_slice(&value.to_le_bytes());
        }
        pos
    }

    fn vector_i64(&mut self, values: &[i64]) -> usize {
        self.pad(4);
        let pos = self.buf.len();
        self.buf
            .extend_from_slice(&(values.len() as u32).to_le_bytes());
        for value in values {
            self.buf.extend_from_slice(&value.to_le_bytes());
        }
        pos
    }

    fn root(&mut self, table: &BTable) {
        self.write_u32(0, table.pos as u32);
    }

    fn finish(self) -> Vec<u8> {
        self.buf
    }
}

fn add_tensor(
    fb: &mut FbOut,
    name: &str,
    shape: &[i32],
    tensor_type: u8,
    buffer: u32,
    quantized: bool,
) -> BTable {
    let table = fb.table(&[
        Cell::Offset,
        Cell::U8(tensor_type),
        Cell::U32(buffer),
        Cell::Offset,
        if quantized { Cell::Offset } else { Cell::None },
        Cell::Bool(false),
        Cell::None,
        Cell::None,
        Cell::None,
    ]);
    let shape_pos = fb.vector_i32(shape);
    fb.set_offset(&table, 0, shape_pos);
    let name_pos = fb.string(name);
    fb.set_offset(&table, 3, name_pos);
    if quantized {
        let quant = fb.table(&[
            Cell::None,
            Cell::None,
            Cell::Offset,
            Cell::Offset,
            Cell::None,
            Cell::None,
            Cell::I32(1),
        ]);
        let scale = fb.vector_f32(&[0.5, 0.25]);
        fb.set_offset(&quant, 2, scale);
        let zero_point = fb.vector_i64(&[0, -1]);
        fb.set_offset(&quant, 3, zero_point);
        fb.set_offset(&table, 4, quant.pos);
    }
    table
}

fn add_operator(
    fb: &mut FbOut,
    opcode_index: u32,
    inputs: &[i32],
    outputs: &[i32],
    custom_options: &[u8],
) -> BTable {
    let table = fb.table(&[
        Cell::U32(opcode_index),
        Cell::Offset,
        Cell::Offset,
        Cell::U8(3),
        Cell::None,
        Cell::Offset,
        Cell::U8(0),
    ]);
    let inputs_pos = fb.vector_i32(inputs);
    fb.set_offset(&table, 1, inputs_pos);
    let outputs_pos = fb.vector_i32(outputs);
    fb.set_offset(&table, 2, outputs_pos);
    let custom_pos = fb.vector_bytes(custom_options);
    fb.set_offset(&table, 5, custom_pos);
    table
}

fn sample_model(
    version: u32,
    description: &str,
    buffer_payload: &[u8],
    output_tensor_name: &str,
) -> Vec<u8> {
    let mut fb = FbOut::new();
    let model = fb.table(&[
        Cell::U32(version),
        Cell::Offset,
        Cell::Offset,
        Cell::Offset,
        Cell::Offset,
        Cell::None,
        Cell::Offset,
        Cell::Offset,
    ]);
    let description_pos = fb.string(description);
    fb.set_offset(&model, 3, description_pos);

    // Operator codes: one builtin and one custom with deprecated code.
    let (opcode_vec, opcode_elements) = fb.vector_offsets(2);
    let builtin_opcode = fb.table(&[Cell::I8(0), Cell::None, Cell::I32(1), Cell::I32(3)]);
    let custom_opcode = fb.table(&[Cell::I8(32), Cell::Offset, Cell::I32(2), Cell::I32(0)]);
    let custom_code = fb.string("MyCustom");
    fb.set_offset(&custom_opcode, 1, custom_code);
    fb.set_vector_offset(opcode_elements[0], builtin_opcode.pos);
    fb.set_vector_offset(opcode_elements[1], custom_opcode.pos);
    fb.set_offset(&model, 1, opcode_vec);

    // Buffers: empty, payload and a small second payload.
    let (buffer_vec, buffer_elements) = fb.vector_offsets(3);
    let empty_buffer = fb.table(&[Cell::None]);
    let payload_buffer = fb.table(&[Cell::Offset]);
    let payload_pos = fb.vector_bytes(buffer_payload);
    fb.set_offset(&payload_buffer, 0, payload_pos);
    let extra_buffer = fb.table(&[Cell::Offset]);
    let extra_pos = fb.vector_bytes(b"extra");
    fb.set_offset(&extra_buffer, 0, extra_pos);
    fb.set_vector_offset(buffer_elements[0], empty_buffer.pos);
    fb.set_vector_offset(buffer_elements[1], payload_buffer.pos);
    fb.set_vector_offset(buffer_elements[2], extra_buffer.pos);
    fb.set_offset(&model, 4, buffer_vec);

    // Single subgraph with two tensors and one operator.
    let (subgraph_vec, subgraph_elements) = fb.vector_offsets(1);
    let subgraph = fb.table(&[
        Cell::Offset,
        Cell::Offset,
        Cell::Offset,
        Cell::Offset,
        Cell::Offset,
    ]);
    let main_name = fb.string("main");
    fb.set_offset(&subgraph, 4, main_name);
    let inputs_pos = fb.vector_i32(&[0]);
    fb.set_offset(&subgraph, 1, inputs_pos);
    let outputs_pos = fb.vector_i32(&[1]);
    fb.set_offset(&subgraph, 2, outputs_pos);

    let (tensor_vec, tensor_elements) = fb.vector_offsets(2);
    let input_tensor = add_tensor(&mut fb, "input", &[1, 2], 0, 1, true);
    let output_tensor = add_tensor(&mut fb, output_tensor_name, &[1, 2], 0, 2, false);
    fb.set_vector_offset(tensor_elements[0], input_tensor.pos);
    fb.set_vector_offset(tensor_elements[1], output_tensor.pos);
    fb.set_offset(&subgraph, 0, tensor_vec);

    let (operator_vec, operator_elements) = fb.vector_offsets(1);
    let operator = add_operator(&mut fb, 0, &[0], &[1], b"opts");
    fb.set_vector_offset(operator_elements[0], operator.pos);
    fb.set_offset(&subgraph, 3, operator_vec);

    fb.set_vector_offset(subgraph_elements[0], subgraph.pos);
    fb.set_offset(&model, 2, subgraph_vec);

    // Metadata and signature definitions.
    let (metadata_vec, metadata_elements) = fb.vector_offsets(1);
    let metadata = fb.table(&[Cell::Offset, Cell::U32(1)]);
    let metadata_name = fb.string("min_runtime_version");
    fb.set_offset(&metadata, 0, metadata_name);
    fb.set_vector_offset(metadata_elements[0], metadata.pos);
    fb.set_offset(&model, 6, metadata_vec);

    let (signature_vec, signature_elements) = fb.vector_offsets(1);
    let signature = fb.table(&[Cell::Offset, Cell::Offset, Cell::Offset, Cell::U32(0)]);
    let (sig_in_vec, sig_in_elements) = fb.vector_offsets(1);
    let sig_in_map = fb.table(&[Cell::Offset, Cell::U32(0)]);
    let sig_in_name = fb.string("x");
    fb.set_offset(&sig_in_map, 0, sig_in_name);
    fb.set_vector_offset(sig_in_elements[0], sig_in_map.pos);
    fb.set_offset(&signature, 0, sig_in_vec);

    let (sig_out_vec, sig_out_elements) = fb.vector_offsets(1);
    let sig_out_map = fb.table(&[Cell::Offset, Cell::U32(1)]);
    let sig_out_name = fb.string("y");
    fb.set_offset(&sig_out_map, 0, sig_out_name);
    fb.set_vector_offset(sig_out_elements[0], sig_out_map.pos);
    fb.set_offset(&signature, 1, sig_out_vec);

    let signature_key = fb.string("serving_default");
    fb.set_offset(&signature, 2, signature_key);
    fb.set_vector_offset(signature_elements[0], signature.pos);
    fb.set_offset(&model, 7, signature_vec);

    fb.root(&model);
    fb.finish()
}

#[test]
fn parses_model_metadata_subgraphs_buffers_and_signatures() {
    let payload = [1u8, 2, 3, 4];
    let bytes = sample_model(3, "demo model", &payload, "output");
    assert!(looks_like_tflite(&bytes));
    let value = parse_tflite(&bytes).expect("valid tflite model");
    assert_eq!(value["format"], json!("tflite"));
    assert_eq!(value["version"], json!(3));
    assert_eq!(value["description"], json!("demo model"));

    let operator_codes = value["operator_codes"].as_array().expect("opcodes");
    assert_eq!(operator_codes.len(), 2);
    assert_eq!(
        operator_codes[0],
        json!({"deprecated_builtin_code": 0, "builtin_code": 3, "version": 1})
    );
    assert_eq!(
        operator_codes[1],
        json!({
            "deprecated_builtin_code": 32,
            "builtin_code": 32,
            "version": 2,
            "custom_code": "MyCustom"
        })
    );

    let buffers = value["buffers"].as_array().expect("buffers");
    assert_eq!(buffers.len(), 3);
    assert_eq!(buffers[0], json!({"bytes": 0, "sha256": sha256_hex(&[])}));
    assert_eq!(
        buffers[1],
        json!({"bytes": 4, "sha256": sha256_hex(&payload)})
    );
    assert_eq!(
        buffers[2],
        json!({"bytes": 5, "sha256": sha256_hex(b"extra")})
    );

    let subgraph = &value["subgraphs"][0];
    assert_eq!(subgraph["name"], json!("main"));
    assert_eq!(subgraph["inputs"], json!([0]));
    assert_eq!(subgraph["outputs"], json!([1]));

    let input = &subgraph["tensors"][0];
    assert_eq!(input["name"], json!("input"));
    assert_eq!(input["shape"], json!([1, 2]));
    assert_eq!(input["type"], json!(0));
    assert_eq!(input["type_name"], json!("FLOAT32"));
    assert_eq!(input["buffer"], json!(1));
    assert_eq!(input["is_variable"], json!(false));
    let quantization = &input["quantization"];
    assert_eq!(quantization["scale"], json!([0.5, 0.25]));
    assert_eq!(quantization["zero_point"], json!([0, -1]));
    assert_eq!(quantization["quantized_dimension"], json!(1));

    let output = &subgraph["tensors"][1];
    assert_eq!(output["name"], json!("output"));
    assert_eq!(output["shape"], json!([1, 2]));
    assert_eq!(output["buffer"], json!(2));
    assert!(output.get("quantization").is_none());

    let operator = &subgraph["operators"][0];
    assert_eq!(operator["opcode_index"], json!(0));
    assert_eq!(operator["inputs"], json!([0]));
    assert_eq!(operator["outputs"], json!([1]));
    assert_eq!(operator["builtin_options_type"], json!(3));
    assert_eq!(operator["custom_options_bytes"], json!(4));
    assert_eq!(
        operator["custom_options_sha256"],
        json!(sha256_hex(b"opts"))
    );
    assert_eq!(operator["custom_options_format"], json!(0));

    assert_eq!(
        value["metadata"],
        json!([{"name": "min_runtime_version", "buffer": 1}])
    );
    assert_eq!(
        value["signature_defs"],
        json!([{
            "inputs": [{"name": "x", "tensor_index": 0}],
            "outputs": [{"name": "y", "tensor_index": 1}],
            "signature_key": "serving_default",
            "subgraph_index": 0
        }])
    );

    assert_eq!(value["summary"]["operator_code_count"], json!(2));
    assert_eq!(value["summary"]["subgraph_count"], json!(1));
    assert_eq!(value["summary"]["tensor_count"], json!(2));
    assert_eq!(value["summary"]["operator_count"], json!(1));
    assert_eq!(value["summary"]["buffer_count"], json!(3));
    assert_eq!(value["summary"]["nonempty_buffer_count"], json!(2));
    assert_eq!(value["summary"]["total_buffer_bytes"], json!(9));
    assert_eq!(value["summary"]["metadata_count"], json!(1));
    assert_eq!(value["summary"]["signature_def_count"], json!(1));

    let again = parse_tflite(&bytes).expect("deterministic");
    assert_eq!(value, again);
}

#[test]
fn parses_changed_model_metadata_independently() {
    let old = parse_tflite(&sample_model(3, "demo", &[1, 2], "output")).expect("old");
    let new = parse_tflite(&sample_model(4, "demo2", &[1, 2, 3], "dense_out")).expect("new");
    assert_ne!(old, new);
    assert_eq!(old["version"], json!(3));
    assert_eq!(new["version"], json!(4));
    assert_eq!(
        new["subgraphs"][0]["tensors"][1]["name"],
        json!("dense_out")
    );
    assert_eq!(new["buffers"][1]["bytes"], json!(3));
}

#[test]
fn rejects_wrong_identifier_truncated_and_malformed_models() {
    assert!(parse_tflite(b"").is_err());
    assert!(parse_tflite(b"not a tflite model").is_err());

    let valid = sample_model(3, "demo", &[1, 2, 3, 4], "output");
    let mut wrong_identifier = valid.clone();
    wrong_identifier[4..8].copy_from_slice(b"TFL2");
    assert!(parse_tflite(&wrong_identifier).is_err());

    let truncated = &valid[..valid.len() / 2];
    assert!(parse_tflite(truncated).is_err());
    assert!(parse_tflite(&valid[..8]).is_err());

    let root_offset = u32::from_le_bytes([valid[0], valid[1], valid[2], valid[3]]) as usize;
    let mut bad_root = valid.clone();
    bad_root[0..4].copy_from_slice(&u32::MAX.to_le_bytes());
    assert!(parse_tflite(&bad_root).is_err());

    let mut bad_soffset = valid.clone();
    bad_soffset[root_offset..root_offset + 4].copy_from_slice(&0i32.to_le_bytes());
    assert!(parse_tflite(&bad_soffset).is_err());

    let mut bad_vtable = valid.clone();
    let soffset = i32::from_le_bytes([
        valid[root_offset],
        valid[root_offset + 1],
        valid[root_offset + 2],
        valid[root_offset + 3],
    ]);
    let vtable_pos = (root_offset as i64 - i64::from(soffset)) as usize;
    bad_vtable[vtable_pos..vtable_pos + 2].copy_from_slice(&2u16.to_le_bytes());
    assert!(parse_tflite(&bad_vtable).is_err());
}

#[test]
fn rejects_oversized_vectors_and_malformed_table_vectors() {
    let mut fb = FbOut::new();
    let model = fb.table(&[Cell::U32(3), Cell::Offset]);
    let vector = fb.vector_bytes(b"x");
    fb.buf[vector..vector + 4].copy_from_slice(&u32::MAX.to_le_bytes());
    fb.set_offset(&model, 1, vector);
    fb.root(&model);
    let bad_vector = fb.finish();
    assert!(parse_tflite(&bad_vector).is_err());

    // Field 1 of Model is an operator_codes vector of tables; a byte vector
    // interpreted as table offsets must be rejected.
    let mut fb = FbOut::new();
    let model = fb.table(&[Cell::U32(3), Cell::Offset]);
    let vector = fb.vector_bytes(b"not-a-table-vector");
    fb.set_offset(&model, 1, vector);
    fb.root(&model);
    assert!(parse_tflite(&fb.finish()).is_err());
}

#[test]
fn tflite_survives_generic_malformed_corpus() {
    let seed = sample_model(3, "demo model", &[1, 2, 3, 4], "output");
    malicious::audit_parser("tflite", &seed, &[], parse_tflite);
}
