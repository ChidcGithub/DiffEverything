//! Bounded TensorFlow Lite (`.tflite`) FlatBuffers model parser.
//!
//! The parser validates the `TFL3` file identifier and reads the `Model` root
//! table with a checked minimal FlatBuffers reader: version, description,
//! operator codes, subgraphs (inputs, outputs, tensors, quantization,
//! operators), buffers (size + SHA-256 without copying payloads), metadata and
//! signature definitions. Malformed FlatBuffers structures return errors so
//! the engine can fall back to binary comparison.

use crate::diff::flatbuffers::{Fb, FbTable, sha256_hex};
use crate::panic_guard::catch_silent;
use serde_json::{Map, Value};

const MAX_OPERATOR_CODES: usize = 65_536;
const MAX_SUBGRAPHS: usize = 4_096;
const MAX_TENSORS: usize = 262_144;
const MAX_OPERATORS: usize = 262_144;
const MAX_BUFFERS: usize = 262_144;
const MAX_METADATA: usize = 65_536;
const MAX_SIGNATURE_DEFS: usize = 65_536;
const MAX_TENSOR_MAPS: usize = 262_144;
const MAX_DIMS: usize = 1_024;
const MAX_INPUTS_OUTPUTS: usize = 262_144;
const MAX_QUANT_VALUES: usize = 65_536;
const MAX_STRING_BYTES: usize = 1_048_576;
const MAX_TOTAL_STRING_BYTES: usize = 16 * 1024 * 1024;
const MAX_TOTAL_ITEMS: usize = 2_000_000;
const MAX_TABLES: usize = 500_000;
const MAX_HASHED_BYTES: u64 = 256 * 1024 * 1024;

/// Detection helper: TensorFlow Lite FlatBuffers files carry `TFL3` at
/// byte offset 4 (after the root table offset).
pub(crate) fn looks_like_tflite(bytes: &[u8]) -> bool {
    bytes.len() >= 8 && &bytes[4..8] == b"TFL3"
}

/// Parse a `.tflite` model into a deterministic JSON summary.
pub fn parse_tflite(bytes: &[u8]) -> Result<Value, String> {
    match catch_silent(|| parse_tflite_inner(bytes)) {
        Ok(result) => result,
        Err(()) => Err("tflite: parser panicked".to_string()),
    }
}

fn parse_tflite_inner(bytes: &[u8]) -> Result<Value, String> {
    if !looks_like_tflite(bytes) {
        return Err("not a TensorFlow Lite model: missing TFL3 identifier".to_string());
    }
    let fb = Fb::new(bytes);
    let model = fb.root_table()?;
    let mut budget = Budget::default();

    let version = fb.field_u32(&model, 0)?.unwrap_or(0);
    let description = string_field(&fb, &model, 3, &mut budget)?.unwrap_or_default();

    let opcode_tables = table_vector(&fb, &model, 1, MAX_OPERATOR_CODES, &mut budget)?;
    let mut operator_codes = Vec::with_capacity(opcode_tables.len());
    for table in &opcode_tables {
        operator_codes.push(parse_operator_code(&fb, table, &mut budget)?);
    }

    let subgraph_tables = table_vector(&fb, &model, 2, MAX_SUBGRAPHS, &mut budget)?;
    let mut subgraphs = Vec::with_capacity(subgraph_tables.len());
    let mut tensor_count: u64 = 0;
    let mut operator_count: u64 = 0;
    for table in &subgraph_tables {
        let (subgraph, tensors, operators) = parse_subgraph(&fb, table, &mut budget)?;
        tensor_count = tensor_count.saturating_add(tensors);
        operator_count = operator_count.saturating_add(operators);
        subgraphs.push(subgraph);
    }

    let buffer_tables = table_vector(&fb, &model, 4, MAX_BUFFERS, &mut budget)?;
    let mut buffers = Vec::with_capacity(buffer_tables.len());
    let mut total_buffer_bytes: u64 = 0;
    let mut nonempty_buffer_count: u64 = 0;
    for table in &buffer_tables {
        let (buffer, len) = parse_buffer(&fb, table, &mut budget)?;
        total_buffer_bytes = total_buffer_bytes.saturating_add(len);
        if len > 0 {
            nonempty_buffer_count = nonempty_buffer_count.saturating_add(1);
        }
        buffers.push(buffer);
    }

    let metadata_tables = table_vector(&fb, &model, 6, MAX_METADATA, &mut budget)?;
    let mut metadata = Vec::with_capacity(metadata_tables.len());
    for table in &metadata_tables {
        let mut object = Map::new();
        let name = string_field(&fb, table, 0, &mut budget)?.unwrap_or_default();
        let buffer = fb.field_u32(table, 1)?.unwrap_or(0);
        object.insert("name".to_string(), Value::String(name));
        object.insert("buffer".to_string(), Value::from(buffer));
        metadata.push(Value::Object(object));
    }

    let signature_tables = table_vector(&fb, &model, 7, MAX_SIGNATURE_DEFS, &mut budget)?;
    let mut signature_defs = Vec::with_capacity(signature_tables.len());
    for table in &signature_tables {
        signature_defs.push(parse_signature_def(&fb, table, &mut budget)?);
    }

    let mut out = Map::new();
    out.insert("format".to_string(), Value::String("tflite".to_string()));
    out.insert("version".to_string(), Value::from(version));
    out.insert("description".to_string(), Value::String(description));
    out.insert("operator_codes".to_string(), Value::Array(operator_codes));
    out.insert("subgraphs".to_string(), Value::Array(subgraphs));
    out.insert("buffers".to_string(), Value::Array(buffers));
    out.insert("metadata".to_string(), Value::Array(metadata));
    out.insert("signature_defs".to_string(), Value::Array(signature_defs));

    let mut summary = Map::new();
    summary.insert(
        "operator_code_count".to_string(),
        Value::from(opcode_tables.len() as u64),
    );
    summary.insert(
        "subgraph_count".to_string(),
        Value::from(subgraph_tables.len() as u64),
    );
    summary.insert("tensor_count".to_string(), Value::from(tensor_count));
    summary.insert("operator_count".to_string(), Value::from(operator_count));
    summary.insert(
        "buffer_count".to_string(),
        Value::from(buffer_tables.len() as u64),
    );
    summary.insert(
        "nonempty_buffer_count".to_string(),
        Value::from(nonempty_buffer_count),
    );
    summary.insert(
        "total_buffer_bytes".to_string(),
        Value::from(total_buffer_bytes),
    );
    summary.insert(
        "metadata_count".to_string(),
        Value::from(metadata_tables.len() as u64),
    );
    summary.insert(
        "signature_def_count".to_string(),
        Value::from(signature_tables.len() as u64),
    );
    out.insert("summary".to_string(), Value::Object(summary));
    Ok(Value::Object(out))
}

#[derive(Default)]
struct Budget {
    items: usize,
    string_bytes: usize,
    hashed_bytes: u64,
    tables: usize,
}

impl Budget {
    fn items(&mut self, count: usize) -> Result<(), String> {
        self.items = self
            .items
            .checked_add(count)
            .ok_or_else(|| "tflite: item budget overflow".to_string())?;
        if self.items > MAX_TOTAL_ITEMS {
            return Err(format!(
                "tflite: model metadata exceeds item limit {MAX_TOTAL_ITEMS}"
            ));
        }
        Ok(())
    }

    fn table(&mut self) -> Result<(), String> {
        self.tables = self
            .tables
            .checked_add(1)
            .ok_or_else(|| "tflite: table budget overflow".to_string())?;
        if self.tables > MAX_TABLES {
            return Err(format!(
                "tflite: model metadata exceeds table limit {MAX_TABLES}"
            ));
        }
        Ok(())
    }

    fn string(&mut self, len: usize) -> Result<(), String> {
        if len > MAX_STRING_BYTES {
            return Err(format!(
                "tflite: string length {len} exceeds limit {MAX_STRING_BYTES}"
            ));
        }
        self.string_bytes = self
            .string_bytes
            .checked_add(len)
            .ok_or_else(|| "tflite: string budget overflow".to_string())?;
        if self.string_bytes > MAX_TOTAL_STRING_BYTES {
            return Err(format!(
                "tflite: total string bytes exceed limit {MAX_TOTAL_STRING_BYTES}"
            ));
        }
        Ok(())
    }

    fn hash(&mut self, data: &[u8]) -> Result<(), String> {
        let len = u64::try_from(data.len())
            .map_err(|_| "tflite: buffer length exceeds u64".to_string())?;
        self.hashed_bytes = self
            .hashed_bytes
            .checked_add(len)
            .ok_or_else(|| "tflite: hashed byte count overflow".to_string())?;
        if self.hashed_bytes > MAX_HASHED_BYTES {
            return Err(format!(
                "tflite: total buffer bytes exceed limit {MAX_HASHED_BYTES}"
            ));
        }
        Ok(())
    }
}

fn table_vector(
    fb: &Fb,
    table: &FbTable,
    field: usize,
    max_items: usize,
    budget: &mut Budget,
) -> Result<Vec<FbTable>, String> {
    let Some(vector) = fb.field_vector(table, field, 4, max_items)? else {
        return Ok(Vec::new());
    };
    budget.items(vector.count)?;
    let mut tables = Vec::with_capacity(vector.count);
    for index in 0..vector.count {
        let child = fb.vector_table_at(vector, index)?;
        budget.table()?;
        tables.push(child);
    }
    Ok(tables)
}

fn string_field(
    fb: &Fb,
    table: &FbTable,
    field: usize,
    budget: &mut Budget,
) -> Result<Option<String>, String> {
    let value = fb.field_string(table, field)?;
    if let Some(text) = &value {
        budget.string(text.len())?;
    }
    Ok(value)
}

fn i32_vector_field(
    fb: &Fb,
    table: &FbTable,
    field: usize,
    max_items: usize,
    budget: &mut Budget,
) -> Result<Option<Vec<i32>>, String> {
    let Some(vector) = fb.field_vector(table, field, 4, max_items)? else {
        return Ok(None);
    };
    budget.items(vector.count)?;
    fb.vector_i32(vector).map(Some)
}

fn i32_vector_or_empty(
    fb: &Fb,
    table: &FbTable,
    field: usize,
    max_items: usize,
    budget: &mut Budget,
) -> Result<Vec<i32>, String> {
    match i32_vector_field(fb, table, field, max_items, budget)? {
        Some(values) => Ok(values),
        None => Ok(Vec::new()),
    }
}

fn json_i32_vec(values: &[i32]) -> Vec<Value> {
    values.iter().map(|value| Value::from(*value)).collect()
}

fn json_f32(value: f32) -> Value {
    if value.is_nan() {
        return Value::String("nan".to_string());
    }
    if value.is_infinite() {
        return Value::String(if value.is_sign_negative() {
            "-inf".to_string()
        } else {
            "inf".to_string()
        });
    }
    match serde_json::Number::from_f64(f64::from(value)) {
        Some(number) => Value::Number(number),
        None => Value::String(value.to_string()),
    }
}

fn parse_operator_code(fb: &Fb, table: &FbTable, budget: &mut Budget) -> Result<Value, String> {
    let deprecated = fb.field_i8(table, 0)?.unwrap_or(0);
    let custom_code = string_field(fb, table, 1, budget)?;
    let version = fb.field_i32(table, 2)?.unwrap_or(1);
    let builtin_raw = fb.field_i32(table, 3)?.unwrap_or(0);
    let builtin_code = if builtin_raw != 0 {
        builtin_raw
    } else {
        i32::from(deprecated)
    };
    let mut object = Map::new();
    object.insert(
        "deprecated_builtin_code".to_string(),
        Value::from(i64::from(deprecated)),
    );
    object.insert("builtin_code".to_string(), Value::from(builtin_code));
    object.insert("version".to_string(), Value::from(version));
    if let Some(custom_code) = custom_code {
        object.insert("custom_code".to_string(), Value::String(custom_code));
    }
    Ok(Value::Object(object))
}

fn tensor_type_name(code: u8) -> &'static str {
    match code {
        0 => "FLOAT32",
        1 => "FLOAT16",
        2 => "INT32",
        3 => "UINT8",
        4 => "INT64",
        5 => "STRING",
        6 => "BOOL",
        7 => "INT16",
        8 => "COMPLEX64",
        9 => "INT8",
        10 => "FLOAT64",
        11 => "COMPLEX128",
        12 => "UINT64",
        13 => "RESOURCE",
        14 => "VARIANT",
        15 => "UINT32",
        16 => "UINT16",
        17 => "INT4",
        _ => "UNKNOWN",
    }
}

fn parse_quantization(fb: &Fb, table: &FbTable, budget: &mut Budget) -> Result<Value, String> {
    let mut object = Map::new();
    for (field, key) in [(0usize, "min"), (1, "max"), (2, "scale")] {
        if let Some(vector) = fb.field_vector(table, field, 4, MAX_QUANT_VALUES)? {
            budget.items(vector.count)?;
            let values = fb.vector_f32(vector)?;
            object.insert(
                key.to_string(),
                Value::Array(values.into_iter().map(json_f32).collect()),
            );
        }
    }
    if let Some(vector) = fb.field_vector(table, 3, 8, MAX_QUANT_VALUES)? {
        budget.items(vector.count)?;
        let values = fb.vector_i64(vector)?;
        object.insert(
            "zero_point".to_string(),
            Value::Array(values.into_iter().map(Value::from).collect()),
        );
    }
    if let Some(details_type) = fb.field_u8(table, 4)? {
        object.insert("details_type".to_string(), Value::from(details_type));
    }
    // Validate the union value table bounds even though its schema is not
    // decoded by this parser.
    let _ = fb.field_table(table, 5)?;
    let quantized_dimension = fb.field_i32(table, 6)?.unwrap_or(0);
    object.insert(
        "quantized_dimension".to_string(),
        Value::from(quantized_dimension),
    );
    Ok(Value::Object(object))
}

fn parse_tensor(fb: &Fb, table: &FbTable, budget: &mut Budget) -> Result<Value, String> {
    let mut object = Map::new();
    let name = string_field(fb, table, 3, budget)?.unwrap_or_default();
    let shape = i32_vector_or_empty(fb, table, 0, MAX_DIMS, budget)?;
    let tensor_type = fb.field_u8(table, 1)?.unwrap_or(0);
    let buffer = fb.field_u32(table, 2)?.unwrap_or(0);
    let is_variable = fb.field_bool(table, 5)?.unwrap_or(false);
    object.insert("name".to_string(), Value::String(name));
    object.insert("shape".to_string(), Value::Array(json_i32_vec(&shape)));
    object.insert("type".to_string(), Value::from(tensor_type));
    object.insert(
        "type_name".to_string(),
        Value::String(tensor_type_name(tensor_type).to_string()),
    );
    object.insert("buffer".to_string(), Value::from(buffer));
    object.insert("is_variable".to_string(), Value::Bool(is_variable));
    if let Some(signature) = i32_vector_field(fb, table, 7, MAX_DIMS, budget)? {
        object.insert(
            "shape_signature".to_string(),
            Value::Array(json_i32_vec(&signature)),
        );
    }
    if let Some(has_rank) = fb.field_bool(table, 8)? {
        object.insert("has_rank".to_string(), Value::Bool(has_rank));
    }
    if let Some(quantization) = fb.field_table(table, 4)? {
        budget.table()?;
        object.insert(
            "quantization".to_string(),
            parse_quantization(fb, &quantization, budget)?,
        );
    }
    Ok(Value::Object(object))
}

fn parse_operator(fb: &Fb, table: &FbTable, budget: &mut Budget) -> Result<Value, String> {
    let mut object = Map::new();
    let opcode_index = fb.field_u32(table, 0)?.unwrap_or(0);
    let inputs = i32_vector_or_empty(fb, table, 1, MAX_INPUTS_OUTPUTS, budget)?;
    let outputs = i32_vector_or_empty(fb, table, 2, MAX_INPUTS_OUTPUTS, budget)?;
    let builtin_options_type = fb.field_u8(table, 3)?.unwrap_or(0);
    object.insert("opcode_index".to_string(), Value::from(opcode_index));
    object.insert("inputs".to_string(), Value::Array(json_i32_vec(&inputs)));
    object.insert("outputs".to_string(), Value::Array(json_i32_vec(&outputs)));
    object.insert(
        "builtin_options_type".to_string(),
        Value::from(builtin_options_type),
    );
    // Validate the builtin options table bounds without decoding its type.
    let _ = fb.field_table(table, 4)?;
    if let Some(vector) = fb.field_vector(table, 5, 1, fb.len())? {
        budget.items(vector.count)?;
        let bytes = fb.vector_bytes(vector)?;
        budget.hash(bytes)?;
        object.insert(
            "custom_options_bytes".to_string(),
            Value::from(bytes.len() as u64),
        );
        object.insert(
            "custom_options_sha256".to_string(),
            Value::String(sha256_hex(bytes)),
        );
    }
    if let Some(format) = fb.field_u8(table, 6)? {
        object.insert("custom_options_format".to_string(), Value::from(format));
    }
    Ok(Value::Object(object))
}

fn parse_subgraph(
    fb: &Fb,
    table: &FbTable,
    budget: &mut Budget,
) -> Result<(Value, u64, u64), String> {
    let name = string_field(fb, table, 4, budget)?.unwrap_or_default();
    let inputs = i32_vector_or_empty(fb, table, 1, MAX_INPUTS_OUTPUTS, budget)?;
    let outputs = i32_vector_or_empty(fb, table, 2, MAX_INPUTS_OUTPUTS, budget)?;

    let tensor_tables = table_vector(fb, table, 0, MAX_TENSORS, budget)?;
    let mut tensors = Vec::with_capacity(tensor_tables.len());
    for tensor in &tensor_tables {
        tensors.push(parse_tensor(fb, tensor, budget)?);
    }

    let operator_tables = table_vector(fb, table, 3, MAX_OPERATORS, budget)?;
    let mut operators = Vec::with_capacity(operator_tables.len());
    for operator in &operator_tables {
        operators.push(parse_operator(fb, operator, budget)?);
    }

    let mut object = Map::new();
    object.insert("name".to_string(), Value::String(name));
    object.insert("inputs".to_string(), Value::Array(json_i32_vec(&inputs)));
    object.insert("outputs".to_string(), Value::Array(json_i32_vec(&outputs)));
    object.insert("tensors".to_string(), Value::Array(tensors));
    object.insert("operators".to_string(), Value::Array(operators));
    Ok((
        Value::Object(object),
        tensor_tables.len() as u64,
        operator_tables.len() as u64,
    ))
}

fn parse_buffer(fb: &Fb, table: &FbTable, budget: &mut Budget) -> Result<(Value, u64), String> {
    let vector = fb.field_vector(table, 0, 1, fb.len())?;
    let empty: &[u8] = &[];
    let bytes = match vector {
        Some(vector) => {
            budget.items(vector.count)?;
            fb.vector_bytes(vector)?
        }
        None => empty,
    };
    budget.hash(bytes)?;
    let mut object = Map::new();
    object.insert("bytes".to_string(), Value::from(bytes.len() as u64));
    object.insert("sha256".to_string(), Value::String(sha256_hex(bytes)));
    Ok((Value::Object(object), bytes.len() as u64))
}

fn parse_tensor_map(fb: &Fb, table: &FbTable, budget: &mut Budget) -> Result<Value, String> {
    let name = string_field(fb, table, 0, budget)?.unwrap_or_default();
    let tensor_index = fb.field_u32(table, 1)?.unwrap_or(0);
    let mut object = Map::new();
    object.insert("name".to_string(), Value::String(name));
    object.insert("tensor_index".to_string(), Value::from(tensor_index));
    Ok(Value::Object(object))
}

fn parse_signature_def(fb: &Fb, table: &FbTable, budget: &mut Budget) -> Result<Value, String> {
    let input_tables = table_vector(fb, table, 0, MAX_TENSOR_MAPS, budget)?;
    let mut inputs = Vec::with_capacity(input_tables.len());
    for input in &input_tables {
        inputs.push(parse_tensor_map(fb, input, budget)?);
    }
    let output_tables = table_vector(fb, table, 1, MAX_TENSOR_MAPS, budget)?;
    let mut outputs = Vec::with_capacity(output_tables.len());
    for output in &output_tables {
        outputs.push(parse_tensor_map(fb, output, budget)?);
    }
    let signature_key = string_field(fb, table, 2, budget)?.unwrap_or_default();
    let subgraph_index = fb.field_u32(table, 3)?.unwrap_or(0);
    let mut object = Map::new();
    object.insert("inputs".to_string(), Value::Array(inputs));
    object.insert("outputs".to_string(), Value::Array(outputs));
    object.insert("signature_key".to_string(), Value::String(signature_key));
    object.insert("subgraph_index".to_string(), Value::from(subgraph_index));
    Ok(Value::Object(object))
}

#[cfg(test)]
#[path = "../../tests/unit/diff/tflite.rs"]
mod tests;
