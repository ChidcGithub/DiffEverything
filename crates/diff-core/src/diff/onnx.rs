//! Schema-aware parser for ONNX models (protobuf wire format).
//!
//! ONNX models are protobuf messages, so the same bytes can decode to very
//! different semantic structures depending on the schema. This module walks the
//! wire format with a bounded reader and decodes the messages that matter for
//! semantic diffs (model metadata, graph structure, nodes, attributes, tensors
//! and value types). Everything it does not know about is skipped safely and
//! recorded under `"$unknown"` so schema extensions still show up in diffs.

use crate::diff::tensor_stats::{
    Endian, StatsAccumulator, element_count, onnx_scalar_type, summarize_raw,
};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde_json::{Map, Number, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

const MAX_DEPTH: usize = 64;
const MAX_REPEATED: usize = 100_000;
const MAX_TENSOR_VALUES: usize = 1_000_000;
const MAX_TOTAL_FIELDS: usize = 2_000_000;
const MAX_UNKNOWN_ENTRIES: usize = 20_000;
const MAX_UNKNOWN_STORED_BYTES: usize = 4 * 1024 * 1024;
const MAX_UNKNOWN_INLINE: usize = 64;
const MAX_INLINE_TENSOR_VALUES: usize = 256;

const WT_VARINT: u8 = 0;
const WT_FIXED64: u8 = 1;
const WT_LEN: u8 = 2;
const WT_FIXED32: u8 = 5;

/// Parse an ONNX `ModelProto` into a deterministic JSON object.
pub fn parse_onnx(bytes: &[u8]) -> Result<Value, String> {
    if bytes.is_empty() {
        return Err("onnx: empty input".to_string());
    }
    let mut budget = Budget::new();
    parse_model(bytes, 0, &mut budget)
}

// ---------------------------------------------------------------------------
// Bounded protobuf wire reader
// ---------------------------------------------------------------------------

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
    end: usize,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            end: data.len(),
        }
    }

    fn is_empty(&self) -> bool {
        self.pos >= self.end
    }

    fn read_varint(&mut self) -> Result<u64, String> {
        let mut result: u64 = 0;
        let mut shift: u32 = 0;
        for index in 0..10 {
            if self.pos >= self.end {
                return Err("onnx: truncated varint".to_string());
            }
            let byte = self.data[self.pos];
            self.pos += 1;
            if index == 9 && byte > 1 {
                return Err("onnx: varint overflow".to_string());
            }
            result |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Ok(result);
            }
            shift += 7;
        }
        Err("onnx: varint too long".to_string())
    }

    fn read_tag(&mut self) -> Result<(u32, u8), String> {
        let tag = self.read_varint()?;
        if tag > u64::from(u32::MAX) {
            return Err("onnx: field tag overflow".to_string());
        }
        let number = (tag >> 3) as u32;
        if number == 0 {
            return Err("onnx: field number zero".to_string());
        }
        let wire = (tag & 7) as u8;
        match wire {
            WT_VARINT | WT_FIXED64 | WT_LEN | WT_FIXED32 => Ok((number, wire)),
            _ => Err(format!("onnx: unsupported wire type {wire}")),
        }
    }

    fn read_len_bytes(&mut self) -> Result<&'a [u8], String> {
        let length = self.read_varint()?;
        let length = usize::try_from(length).map_err(|_| "onnx: length overflow".to_string())?;
        let end = self
            .pos
            .checked_add(length)
            .ok_or_else(|| "onnx: length overflow".to_string())?;
        if end > self.end {
            return Err("onnx: truncated length-delimited field".to_string());
        }
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn read_fixed32(&mut self) -> Result<[u8; 4], String> {
        let end = self
            .pos
            .checked_add(4)
            .ok_or_else(|| "onnx: fixed32 overflow".to_string())?;
        if end > self.end {
            return Err("onnx: truncated fixed32 field".to_string());
        }
        let mut out = [0u8; 4];
        out.copy_from_slice(&self.data[self.pos..end]);
        self.pos = end;
        Ok(out)
    }

    fn read_fixed64(&mut self) -> Result<[u8; 8], String> {
        let end = self
            .pos
            .checked_add(8)
            .ok_or_else(|| "onnx: fixed64 overflow".to_string())?;
        if end > self.end {
            return Err("onnx: truncated fixed64 field".to_string());
        }
        let mut out = [0u8; 8];
        out.copy_from_slice(&self.data[self.pos..end]);
        self.pos = end;
        Ok(out)
    }

    fn skip_value(&mut self, wire: u8) -> Result<(), String> {
        match wire {
            WT_VARINT => {
                self.read_varint()?;
            }
            WT_FIXED64 => {
                self.read_fixed64()?;
            }
            WT_LEN => {
                self.read_len_bytes()?;
            }
            WT_FIXED32 => {
                self.read_fixed32()?;
            }
            _ => return Err(format!("onnx: unsupported wire type {wire}")),
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Parsing budget and unknown-field preservation
// ---------------------------------------------------------------------------

struct Budget {
    fields: usize,
    unknown_entries: usize,
    unknown_stored_bytes: usize,
}

impl Budget {
    fn new() -> Self {
        Self {
            fields: 0,
            unknown_entries: 0,
            unknown_stored_bytes: 0,
        }
    }

    fn field(&mut self) -> Result<(), String> {
        self.fields = self
            .fields
            .checked_add(1)
            .ok_or_else(|| "onnx: field count overflow".to_string())?;
        if self.fields > MAX_TOTAL_FIELDS {
            return Err("onnx: field limit exceeded".to_string());
        }
        Ok(())
    }

    fn unknown(&mut self, stored_bytes: usize) -> Result<(), String> {
        self.unknown_entries = self
            .unknown_entries
            .checked_add(1)
            .ok_or_else(|| "onnx: unknown field count overflow".to_string())?;
        if self.unknown_entries > MAX_UNKNOWN_ENTRIES {
            return Err("onnx: unknown field limit exceeded".to_string());
        }
        self.unknown_stored_bytes = self
            .unknown_stored_bytes
            .checked_add(stored_bytes)
            .ok_or_else(|| "onnx: unknown field byte overflow".to_string())?;
        if self.unknown_stored_bytes > MAX_UNKNOWN_STORED_BYTES {
            return Err("onnx: unknown field data limit exceeded".to_string());
        }
        Ok(())
    }
}

#[derive(Default)]
struct Unknowns {
    fields: BTreeMap<u32, Vec<String>>,
}

impl Unknowns {
    fn record(&mut self, budget: &mut Budget, field: u32, raw: &[u8]) -> Result<(), String> {
        let entry = if raw.len() <= MAX_UNKNOWN_INLINE {
            hex_encode(raw)
        } else {
            format!("sha256:{}", sha256_hex(raw))
        };
        budget.unknown(entry.len())?;
        self.fields.entry(field).or_default().push(entry);
        Ok(())
    }

    fn into_map(self) -> Map<String, Value> {
        let mut map = Map::new();
        for (field, values) in self.fields {
            map.insert(
                field.to_string(),
                Value::Array(values.into_iter().map(Value::String).collect()),
            );
        }
        map
    }

    fn attach(self, obj: &mut Map<String, Value>) {
        if self.fields.is_empty() {
            return;
        }
        obj.insert("$unknown".to_string(), Value::Object(self.into_map()));
    }
}

fn check_depth(depth: usize) -> Result<(), String> {
    if depth > MAX_DEPTH {
        Err("onnx: message nesting depth limit exceeded".to_string())
    } else {
        Ok(())
    }
}

fn need(wire: u8, expected: u8, what: &str) -> Result<(), String> {
    if wire != expected {
        Err(format!(
            "onnx: {what} has wire type {wire}, expected {expected}"
        ))
    } else {
        Ok(())
    }
}

fn ensure_repeat(len: usize, what: &str) -> Result<(), String> {
    if len >= MAX_REPEATED {
        Err(format!("onnx: too many repeated entries in {what}"))
    } else {
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Encoding helpers
// ---------------------------------------------------------------------------

fn hex_encode(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    out
}

fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hex_encode(&hasher.finalize())
}

fn read_string(reader: &mut Reader<'_>, what: &str) -> Result<String, String> {
    let bytes = reader.read_len_bytes()?;
    std::str::from_utf8(bytes)
        .map(str::to_string)
        .map_err(|_| format!("onnx: invalid UTF-8 in {what}"))
}

fn bytes_to_value(bytes: &[u8]) -> Value {
    match std::str::from_utf8(bytes) {
        Ok(text) => Value::String(text.to_string()),
        Err(_) => {
            let mut obj = Map::new();
            obj.insert("$bytes".to_string(), Value::String(BASE64.encode(bytes)));
            Value::Object(obj)
        }
    }
}

fn float_special(label: &str) -> Value {
    let mut obj = Map::new();
    obj.insert("$float".to_string(), Value::String(label.to_string()));
    Value::Object(obj)
}

fn json_f32(value: f32) -> Value {
    if value.is_nan() {
        return float_special("nan");
    }
    if value.is_infinite() {
        return float_special(if value.is_sign_positive() {
            "inf"
        } else {
            "-inf"
        });
    }
    if let Ok(parsed) = value.to_string().parse::<f64>()
        && let Some(number) = Number::from_f64(parsed)
    {
        return Value::Number(number);
    }
    Number::from_f64(f64::from(value))
        .map(Value::Number)
        .unwrap_or(Value::Null)
}

fn json_f64(value: f64) -> Value {
    if value.is_nan() {
        return float_special("nan");
    }
    if value.is_infinite() {
        return float_special(if value.is_sign_positive() {
            "inf"
        } else {
            "-inf"
        });
    }
    Number::from_f64(value)
        .map(Value::Number)
        .unwrap_or(Value::Null)
}

fn data_type_label(data_type: i64) -> String {
    match data_type {
        0 => "UNDEFINED".to_string(),
        1 => "FLOAT".to_string(),
        2 => "UINT8".to_string(),
        3 => "INT8".to_string(),
        4 => "UINT16".to_string(),
        5 => "INT16".to_string(),
        6 => "INT32".to_string(),
        7 => "INT64".to_string(),
        8 => "STRING".to_string(),
        9 => "BOOL".to_string(),
        10 => "FLOAT16".to_string(),
        11 => "DOUBLE".to_string(),
        12 => "UINT32".to_string(),
        13 => "UINT64".to_string(),
        14 => "COMPLEX64".to_string(),
        15 => "COMPLEX128".to_string(),
        16 => "BFLOAT16".to_string(),
        17 => "FLOAT8E4M3FN".to_string(),
        18 => "FLOAT8E4M3FNUZ".to_string(),
        19 => "FLOAT8E5M2".to_string(),
        20 => "FLOAT8E5M2FNUZ".to_string(),
        21 => "UINT4".to_string(),
        22 => "INT4".to_string(),
        23 => "FLOAT4E2M1".to_string(),
        24 => "FLOAT8E8M0".to_string(),
        other => format!("UNKNOWN({other})"),
    }
}

fn attribute_type_label(kind: i64) -> String {
    match kind {
        0 => "UNDEFINED".to_string(),
        1 => "FLOAT".to_string(),
        2 => "INT".to_string(),
        3 => "STRING".to_string(),
        4 => "TENSOR".to_string(),
        5 => "GRAPH".to_string(),
        6 => "FLOATS".to_string(),
        7 => "INTS".to_string(),
        8 => "STRINGS".to_string(),
        9 => "TENSORS".to_string(),
        10 => "GRAPHS".to_string(),
        11 => "SPARSE_TENSOR".to_string(),
        12 => "SPARSE_TENSORS".to_string(),
        13 => "TYPE_PROTO".to_string(),
        14 => "TYPE_PROTOS".to_string(),
        other => format!("UNKNOWN({other})"),
    }
}

fn data_location_label(location: i64) -> String {
    match location {
        0 => "DEFAULT".to_string(),
        1 => "EXTERNAL".to_string(),
        other => format!("UNKNOWN({other})"),
    }
}

// ---------------------------------------------------------------------------
// Repeated scalar field readers (packed and unpacked)
// ---------------------------------------------------------------------------

fn read_f32_list(
    reader: &mut Reader<'_>,
    wire: u8,
    out: &mut Vec<Value>,
    what: &str,
) -> Result<(), String> {
    match wire {
        WT_FIXED32 => {
            ensure_repeat(out.len(), what)?;
            let bytes = reader.read_fixed32()?;
            out.push(json_f32(f32::from_le_bytes(bytes)));
        }
        WT_LEN => {
            let slice = reader.read_len_bytes()?;
            if slice.len() % 4 != 0 {
                return Err(format!(
                    "onnx: packed {what} length must be a multiple of 4"
                ));
            }
            let count = slice.len() / 4;
            if out.len().saturating_add(count) > MAX_REPEATED {
                return Err(format!("onnx: too many repeated entries in {what}"));
            }
            for chunk in slice.as_chunks::<4>().0 {
                out.push(json_f32(f32::from_le_bytes([
                    chunk[0], chunk[1], chunk[2], chunk[3],
                ])));
            }
        }
        _ => return Err(format!("onnx: {what} has unexpected wire type {wire}")),
    }
    Ok(())
}

fn read_i64_list(
    reader: &mut Reader<'_>,
    wire: u8,
    out: &mut Vec<i64>,
    limit: usize,
    what: &str,
) -> Result<(), String> {
    match wire {
        WT_VARINT => {
            if out.len() >= limit {
                return Err(format!("onnx: too many repeated entries in {what}"));
            }
            out.push(reader.read_varint()? as i64);
        }
        WT_LEN => {
            let slice = reader.read_len_bytes()?;
            let mut packed = Reader::new(slice);
            while !packed.is_empty() {
                if out.len() >= limit {
                    return Err(format!("onnx: too many repeated entries in {what}"));
                }
                out.push(packed.read_varint()? as i64);
            }
        }
        _ => return Err(format!("onnx: {what} has unexpected wire type {wire}")),
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// StringStringEntryProto helper (metadata maps)
// ---------------------------------------------------------------------------

struct StringEntry {
    key: String,
    value: String,
    unknown: Map<String, Value>,
}

fn parse_string_entry(
    bytes: &[u8],
    depth: usize,
    budget: &mut Budget,
) -> Result<StringEntry, String> {
    check_depth(depth)?;
    let mut reader = Reader::new(bytes);
    let mut key: Option<String> = None;
    let mut value: Option<String> = None;
    let mut unknowns = Unknowns::default();
    while !reader.is_empty() {
        budget.field()?;
        let field_start = reader.pos;
        let (field, wire) = reader.read_tag()?;
        match field {
            1 => {
                need(wire, WT_LEN, "StringStringEntryProto.key")?;
                key = Some(read_string(&mut reader, "StringStringEntryProto.key")?);
            }
            2 => {
                need(wire, WT_LEN, "StringStringEntryProto.value")?;
                value = Some(read_string(&mut reader, "StringStringEntryProto.value")?);
            }
            _ => {
                reader.skip_value(wire)?;
                unknowns.record(budget, field, &reader.data[field_start..reader.pos])?;
            }
        }
    }
    Ok(StringEntry {
        key: key.unwrap_or_default(),
        value: value.unwrap_or_default(),
        unknown: unknowns.into_map(),
    })
}

struct StringMap {
    entries: BTreeMap<String, Value>,
    count: usize,
}

impl StringMap {
    fn new() -> Self {
        Self {
            entries: BTreeMap::new(),
            count: 0,
        }
    }

    fn insert(&mut self, entry: StringEntry, what: &str) -> Result<(), String> {
        if self.count >= MAX_REPEATED {
            return Err(format!("onnx: too many repeated entries in {what}"));
        }
        self.count += 1;
        let value = if entry.unknown.is_empty() {
            Value::String(entry.value)
        } else {
            let mut obj = Map::new();
            obj.insert("value".to_string(), Value::String(entry.value));
            obj.insert("$unknown".to_string(), Value::Object(entry.unknown));
            Value::Object(obj)
        };
        self.entries.insert(entry.key, value);
        Ok(())
    }

    fn into_value(self) -> Value {
        Value::Object(self.entries.into_iter().collect())
    }
}

// ---------------------------------------------------------------------------
// ModelProto
// ---------------------------------------------------------------------------

fn parse_model(bytes: &[u8], depth: usize, budget: &mut Budget) -> Result<Value, String> {
    check_depth(depth)?;
    let mut reader = Reader::new(bytes);
    let mut ir_version: Option<i64> = None;
    let mut producer_name: Option<String> = None;
    let mut producer_version: Option<String> = None;
    let mut domain: Option<String> = None;
    let mut model_version: Option<i64> = None;
    let mut doc_string: Option<String> = None;
    let mut graph: Option<Value> = None;
    let mut opset_import: Vec<Value> = Vec::new();
    let mut metadata = StringMap::new();
    let mut unknowns = Unknowns::default();

    while !reader.is_empty() {
        budget.field()?;
        let field_start = reader.pos;
        let (field, wire) = reader.read_tag()?;
        match field {
            1 => {
                need(wire, WT_VARINT, "ModelProto.ir_version")?;
                ir_version = Some(reader.read_varint()? as i64);
            }
            2 => {
                need(wire, WT_LEN, "ModelProto.producer_name")?;
                producer_name = Some(read_string(&mut reader, "ModelProto.producer_name")?);
            }
            3 => {
                need(wire, WT_LEN, "ModelProto.producer_version")?;
                producer_version = Some(read_string(&mut reader, "ModelProto.producer_version")?);
            }
            4 => {
                need(wire, WT_LEN, "ModelProto.domain")?;
                domain = Some(read_string(&mut reader, "ModelProto.domain")?);
            }
            5 => {
                need(wire, WT_VARINT, "ModelProto.model_version")?;
                model_version = Some(reader.read_varint()? as i64);
            }
            6 => {
                need(wire, WT_LEN, "ModelProto.doc_string")?;
                doc_string = Some(read_string(&mut reader, "ModelProto.doc_string")?);
            }
            7 => {
                need(wire, WT_LEN, "ModelProto.graph")?;
                let slice = reader.read_len_bytes()?;
                let base = reader.pos.saturating_sub(slice.len());
                graph = Some(parse_graph(slice, depth + 1, budget, base)?);
            }
            8 => {
                need(wire, WT_LEN, "ModelProto.opset_import")?;
                let slice = reader.read_len_bytes()?;
                ensure_repeat(opset_import.len(), "ModelProto.opset_import")?;
                opset_import.push(parse_opset_import(slice, depth + 1, budget)?);
            }
            14 => {
                need(wire, WT_LEN, "ModelProto.metadata_props")?;
                let slice = reader.read_len_bytes()?;
                let entry = parse_string_entry(slice, depth + 1, budget)?;
                metadata.insert(entry, "ModelProto.metadata_props")?;
            }
            _ => {
                reader.skip_value(wire)?;
                unknowns.record(budget, field, &reader.data[field_start..reader.pos])?;
            }
        }
    }

    let mut obj = Map::new();
    if let Some(value) = ir_version {
        obj.insert("ir_version".to_string(), Value::from(value));
    }
    if let Some(value) = producer_name {
        obj.insert("producer_name".to_string(), Value::String(value));
    }
    if let Some(value) = producer_version {
        obj.insert("producer_version".to_string(), Value::String(value));
    }
    if let Some(value) = domain {
        obj.insert("domain".to_string(), Value::String(value));
    }
    if let Some(value) = model_version {
        obj.insert("model_version".to_string(), Value::from(value));
    }
    if let Some(value) = doc_string {
        obj.insert("doc_string".to_string(), Value::String(value));
    }
    if let Some(value) = graph {
        if let Some(summary) = value.get("summary") {
            obj.insert("summary".to_string(), summary.clone());
        }
        obj.insert("graph".to_string(), value);
    }
    if !opset_import.is_empty() {
        obj.insert("opset_import".to_string(), Value::Array(opset_import));
    }
    if metadata.count > 0 {
        obj.insert("metadata_props".to_string(), metadata.into_value());
    }
    unknowns.attach(&mut obj);
    Ok(Value::Object(obj))
}

fn parse_opset_import(bytes: &[u8], depth: usize, budget: &mut Budget) -> Result<Value, String> {
    check_depth(depth)?;
    let mut reader = Reader::new(bytes);
    let mut domain: Option<String> = None;
    let mut version: Option<i64> = None;
    let mut unknowns = Unknowns::default();
    while !reader.is_empty() {
        budget.field()?;
        let field_start = reader.pos;
        let (field, wire) = reader.read_tag()?;
        match field {
            1 => {
                need(wire, WT_LEN, "OperatorSetIdProto.domain")?;
                domain = Some(read_string(&mut reader, "OperatorSetIdProto.domain")?);
            }
            2 => {
                need(wire, WT_VARINT, "OperatorSetIdProto.version")?;
                version = Some(reader.read_varint()? as i64);
            }
            _ => {
                reader.skip_value(wire)?;
                unknowns.record(budget, field, &reader.data[field_start..reader.pos])?;
            }
        }
    }
    let mut obj = Map::new();
    if let Some(value) = domain {
        obj.insert("domain".to_string(), Value::String(value));
    }
    if let Some(value) = version {
        obj.insert("version".to_string(), Value::from(value));
    }
    unknowns.attach(&mut obj);
    Ok(Value::Object(obj))
}

// ---------------------------------------------------------------------------
// GraphProto and NodeProto
// ---------------------------------------------------------------------------

fn parse_graph(
    bytes: &[u8],
    depth: usize,
    budget: &mut Budget,
    base: usize,
) -> Result<Value, String> {
    check_depth(depth)?;
    let mut reader = Reader::new(bytes);
    let mut nodes: Vec<Value> = Vec::new();
    let mut name: Option<String> = None;
    let mut initializers: Vec<Value> = Vec::new();
    let mut sparse_initializers: Vec<Value> = Vec::new();
    let mut doc_string: Option<String> = None;
    let mut inputs: Vec<Value> = Vec::new();
    let mut outputs: Vec<Value> = Vec::new();
    let mut value_info: Vec<Value> = Vec::new();
    let mut quantization_annotations: Vec<Value> = Vec::new();
    let mut metadata = StringMap::new();
    let mut unknowns = Unknowns::default();

    while !reader.is_empty() {
        budget.field()?;
        let field_start = reader.pos;
        let (field, wire) = reader.read_tag()?;
        match field {
            1 => {
                need(wire, WT_LEN, "GraphProto.node")?;
                let slice = reader.read_len_bytes()?;
                ensure_repeat(nodes.len(), "GraphProto.node")?;
                let child = base.saturating_add(reader.pos.saturating_sub(slice.len()));
                nodes.push(parse_node(slice, depth + 1, budget, child)?);
            }
            2 => {
                need(wire, WT_LEN, "GraphProto.name")?;
                name = Some(read_string(&mut reader, "GraphProto.name")?);
            }
            5 => {
                need(wire, WT_LEN, "GraphProto.initializer")?;
                let slice = reader.read_len_bytes()?;
                ensure_repeat(initializers.len(), "GraphProto.initializer")?;
                let child = base.saturating_add(reader.pos.saturating_sub(slice.len()));
                initializers.push(parse_tensor(slice, depth + 1, budget, child)?);
            }
            10 => {
                need(wire, WT_LEN, "GraphProto.doc_string")?;
                doc_string = Some(read_string(&mut reader, "GraphProto.doc_string")?);
            }
            11 => {
                need(wire, WT_LEN, "GraphProto.input")?;
                let slice = reader.read_len_bytes()?;
                ensure_repeat(inputs.len(), "GraphProto.input")?;
                inputs.push(parse_value_info(slice, depth + 1, budget)?);
            }
            12 => {
                need(wire, WT_LEN, "GraphProto.output")?;
                let slice = reader.read_len_bytes()?;
                ensure_repeat(outputs.len(), "GraphProto.output")?;
                outputs.push(parse_value_info(slice, depth + 1, budget)?);
            }
            13 => {
                need(wire, WT_LEN, "GraphProto.value_info")?;
                let slice = reader.read_len_bytes()?;
                ensure_repeat(value_info.len(), "GraphProto.value_info")?;
                value_info.push(parse_value_info(slice, depth + 1, budget)?);
            }
            14 => {
                need(wire, WT_LEN, "GraphProto.quantization_annotation")?;
                let slice = reader.read_len_bytes()?;
                ensure_repeat(
                    quantization_annotations.len(),
                    "GraphProto.quantization_annotation",
                )?;
                quantization_annotations.push(parse_tensor_annotation(slice, depth + 1, budget)?);
            }
            15 => {
                need(wire, WT_LEN, "GraphProto.sparse_initializer")?;
                let slice = reader.read_len_bytes()?;
                ensure_repeat(sparse_initializers.len(), "GraphProto.sparse_initializer")?;
                let child = base.saturating_add(reader.pos.saturating_sub(slice.len()));
                sparse_initializers.push(parse_sparse_tensor(slice, depth + 1, budget, child)?);
            }
            16 => {
                need(wire, WT_LEN, "GraphProto.metadata_props")?;
                let slice = reader.read_len_bytes()?;
                let entry = parse_string_entry(slice, depth + 1, budget)?;
                metadata.insert(entry, "GraphProto.metadata_props")?;
            }
            _ => {
                reader.skip_value(wire)?;
                unknowns.record(budget, field, &reader.data[field_start..reader.pos])?;
            }
        }
    }

    let summary = graph_summary(
        &nodes,
        &initializers,
        &inputs,
        &outputs,
        &value_info,
        sparse_initializers.len(),
    );
    let mut obj = Map::new();
    obj.insert("name".to_string(), Value::String(name.unwrap_or_default()));
    obj.insert("summary".to_string(), summary);
    obj.insert("nodes".to_string(), Value::Array(nodes));
    obj.insert("initializers".to_string(), Value::Array(initializers));
    obj.insert("inputs".to_string(), Value::Array(inputs));
    obj.insert("outputs".to_string(), Value::Array(outputs));
    obj.insert("value_info".to_string(), Value::Array(value_info));
    if let Some(value) = doc_string {
        obj.insert("doc_string".to_string(), Value::String(value));
    }
    if !sparse_initializers.is_empty() {
        obj.insert(
            "sparse_initializers".to_string(),
            Value::Array(sparse_initializers),
        );
    }
    if !quantization_annotations.is_empty() {
        obj.insert(
            "quantization_annotations".to_string(),
            Value::Array(quantization_annotations),
        );
    }
    if metadata.count > 0 {
        obj.insert("metadata_props".to_string(), metadata.into_value());
    }
    unknowns.attach(&mut obj);
    Ok(Value::Object(obj))
}

fn graph_summary(
    nodes: &[Value],
    initializers: &[Value],
    inputs: &[Value],
    outputs: &[Value],
    value_info: &[Value],
    sparse_initializers: usize,
) -> Value {
    let mut operator_counts: BTreeMap<String, u64> = BTreeMap::new();
    for node in nodes {
        let op = node
            .get("op_type")
            .and_then(Value::as_str)
            .filter(|op| !op.is_empty())
            .unwrap_or("<missing>");
        let domain = node
            .get("domain")
            .and_then(Value::as_str)
            .filter(|domain| !domain.is_empty() && *domain != "ai.onnx");
        let key = match domain {
            Some(domain) => format!("{domain}:{op}"),
            None => op.to_string(),
        };
        *operator_counts.entry(key).or_default() += 1;
    }
    let mut total_parameters: u64 = 0;
    let mut total_raw_bytes: u64 = 0;
    let mut stats_count: usize = 0;
    let mut stats_sampled = false;
    let mut zero_parameters: u64 = 0;
    let mut nonfinite_parameters: u64 = 0;
    for initializer in initializers {
        if let Some(elements) = initializer.get("element_count").and_then(Value::as_u64) {
            total_parameters = total_parameters.saturating_add(elements);
        }
        if let Some(raw_bytes) = initializer.get("raw_bytes").and_then(Value::as_u64) {
            total_raw_bytes = total_raw_bytes.saturating_add(raw_bytes);
        }
        if let Some(stats) = initializer.get("stats") {
            stats_count += 1;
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
        }
    }
    let mut summary = Map::new();
    summary.insert("node_count".to_string(), Value::from(nodes.len() as u64));
    summary.insert(
        "operator_counts".to_string(),
        Value::Object(
            operator_counts
                .into_iter()
                .map(|(op, count)| (op, Value::from(count)))
                .collect(),
        ),
    );
    summary.insert(
        "initializer_count".to_string(),
        Value::from(initializers.len() as u64),
    );
    summary.insert(
        "initializer_stats_count".to_string(),
        Value::from(stats_count as u64),
    );
    summary.insert("parameter_count".to_string(), Value::from(total_parameters));
    summary.insert("zero_parameters".to_string(), Value::from(zero_parameters));
    summary.insert(
        "nonfinite_parameters".to_string(),
        Value::from(nonfinite_parameters),
    );
    if stats_sampled {
        summary.insert("stats_sampled".to_string(), Value::Bool(true));
    }
    summary.insert(
        "initializer_raw_bytes".to_string(),
        Value::from(total_raw_bytes),
    );
    summary.insert("input_count".to_string(), Value::from(inputs.len() as u64));
    summary.insert(
        "output_count".to_string(),
        Value::from(outputs.len() as u64),
    );
    summary.insert(
        "value_info_count".to_string(),
        Value::from(value_info.len() as u64),
    );
    summary.insert(
        "sparse_initializer_count".to_string(),
        Value::from(sparse_initializers as u64),
    );
    Value::Object(summary)
}

fn parse_node(
    bytes: &[u8],
    depth: usize,
    budget: &mut Budget,
    base: usize,
) -> Result<Value, String> {
    check_depth(depth)?;
    let mut reader = Reader::new(bytes);
    let mut input: Vec<String> = Vec::new();
    let mut output: Vec<String> = Vec::new();
    let mut name: Option<String> = None;
    let mut op_type: Option<String> = None;
    let mut attributes: Vec<Value> = Vec::new();
    let mut doc_string: Option<String> = None;
    let mut domain: Option<String> = None;
    let mut overload: Option<String> = None;
    let mut metadata = StringMap::new();
    let mut unknowns = Unknowns::default();

    while !reader.is_empty() {
        budget.field()?;
        let field_start = reader.pos;
        let (field, wire) = reader.read_tag()?;
        match field {
            1 => {
                need(wire, WT_LEN, "NodeProto.input")?;
                ensure_repeat(input.len(), "NodeProto.input")?;
                input.push(read_string(&mut reader, "NodeProto.input")?);
            }
            2 => {
                need(wire, WT_LEN, "NodeProto.output")?;
                ensure_repeat(output.len(), "NodeProto.output")?;
                output.push(read_string(&mut reader, "NodeProto.output")?);
            }
            3 => {
                need(wire, WT_LEN, "NodeProto.name")?;
                name = Some(read_string(&mut reader, "NodeProto.name")?);
            }
            4 => {
                need(wire, WT_LEN, "NodeProto.op_type")?;
                op_type = Some(read_string(&mut reader, "NodeProto.op_type")?);
            }
            5 => {
                need(wire, WT_LEN, "NodeProto.attribute")?;
                let slice = reader.read_len_bytes()?;
                ensure_repeat(attributes.len(), "NodeProto.attribute")?;
                let child = base.saturating_add(reader.pos.saturating_sub(slice.len()));
                attributes.push(parse_attribute(slice, depth + 1, budget, child)?);
            }
            6 => {
                need(wire, WT_LEN, "NodeProto.doc_string")?;
                doc_string = Some(read_string(&mut reader, "NodeProto.doc_string")?);
            }
            7 => {
                need(wire, WT_LEN, "NodeProto.domain")?;
                domain = Some(read_string(&mut reader, "NodeProto.domain")?);
            }
            8 => {
                need(wire, WT_LEN, "NodeProto.overload")?;
                overload = Some(read_string(&mut reader, "NodeProto.overload")?);
            }
            9 => {
                need(wire, WT_LEN, "NodeProto.metadata_props")?;
                let slice = reader.read_len_bytes()?;
                let entry = parse_string_entry(slice, depth + 1, budget)?;
                metadata.insert(entry, "NodeProto.metadata_props")?;
            }
            _ => {
                reader.skip_value(wire)?;
                unknowns.record(budget, field, &reader.data[field_start..reader.pos])?;
            }
        }
    }

    let mut obj = Map::new();
    if let Some(value) = name {
        obj.insert("name".to_string(), Value::String(value));
    }
    if let Some(value) = op_type {
        obj.insert("op_type".to_string(), Value::String(value));
    }
    if let Some(value) = domain {
        obj.insert("domain".to_string(), Value::String(value));
    }
    if let Some(value) = overload {
        obj.insert("overload".to_string(), Value::String(value));
    }
    if !input.is_empty() {
        obj.insert(
            "input".to_string(),
            Value::Array(input.into_iter().map(Value::String).collect()),
        );
    }
    if !output.is_empty() {
        obj.insert(
            "output".to_string(),
            Value::Array(output.into_iter().map(Value::String).collect()),
        );
    }
    if !attributes.is_empty() {
        obj.insert("attribute".to_string(), Value::Array(attributes));
    }
    if let Some(value) = doc_string {
        obj.insert("doc_string".to_string(), Value::String(value));
    }
    if metadata.count > 0 {
        obj.insert("metadata_props".to_string(), metadata.into_value());
    }
    unknowns.attach(&mut obj);
    Ok(Value::Object(obj))
}

// ---------------------------------------------------------------------------
// AttributeProto
// ---------------------------------------------------------------------------

fn parse_attribute(
    bytes: &[u8],
    depth: usize,
    budget: &mut Budget,
    base: usize,
) -> Result<Value, String> {
    check_depth(depth)?;
    let mut reader = Reader::new(bytes);
    let mut name: Option<String> = None;
    let mut f: Option<Value> = None;
    let mut i: Option<i64> = None;
    let mut s: Option<Value> = None;
    let mut tensor: Option<Value> = None;
    let mut graph: Option<Value> = None;
    let mut floats: Option<Vec<Value>> = None;
    let mut ints: Option<Vec<i64>> = None;
    let mut strings: Option<Vec<Value>> = None;
    let mut tensors: Option<Vec<Value>> = None;
    let mut graphs: Option<Vec<Value>> = None;
    let mut type_proto: Option<Value> = None;
    let mut type_protos: Option<Vec<Value>> = None;
    let mut sparse_tensor: Option<Value> = None;
    let mut sparse_tensors: Option<Vec<Value>> = None;
    let mut attribute_type: Option<i64> = None;
    let mut ref_attr_name: Option<String> = None;
    let mut doc_string: Option<String> = None;
    let mut unknowns = Unknowns::default();

    while !reader.is_empty() {
        budget.field()?;
        let field_start = reader.pos;
        let (field, wire) = reader.read_tag()?;
        match field {
            1 => {
                need(wire, WT_LEN, "AttributeProto.name")?;
                name = Some(read_string(&mut reader, "AttributeProto.name")?);
            }
            2 => {
                need(wire, WT_FIXED32, "AttributeProto.f")?;
                let bytes = reader.read_fixed32()?;
                f = Some(json_f32(f32::from_le_bytes(bytes)));
            }
            3 => {
                need(wire, WT_VARINT, "AttributeProto.i")?;
                i = Some(reader.read_varint()? as i64);
            }
            4 => {
                need(wire, WT_LEN, "AttributeProto.s")?;
                let bytes = reader.read_len_bytes()?;
                s = Some(bytes_to_value(bytes));
            }
            5 => {
                need(wire, WT_LEN, "AttributeProto.t")?;
                let slice = reader.read_len_bytes()?;
                let child = base.saturating_add(reader.pos.saturating_sub(slice.len()));
                tensor = Some(parse_tensor(slice, depth + 1, budget, child)?);
            }
            6 => {
                need(wire, WT_LEN, "AttributeProto.g")?;
                let slice = reader.read_len_bytes()?;
                let child = base.saturating_add(reader.pos.saturating_sub(slice.len()));
                graph = Some(parse_graph(slice, depth + 1, budget, child)?);
            }
            7 => {
                let list = floats.get_or_insert_with(Vec::new);
                read_f32_list(&mut reader, wire, list, "AttributeProto.floats")?;
            }
            8 => {
                let list = ints.get_or_insert_with(Vec::new);
                read_i64_list(&mut reader, wire, list, MAX_REPEATED, "AttributeProto.ints")?;
            }
            9 => {
                need(wire, WT_LEN, "AttributeProto.strings")?;
                let bytes = reader.read_len_bytes()?;
                let list = strings.get_or_insert_with(Vec::new);
                ensure_repeat(list.len(), "AttributeProto.strings")?;
                list.push(bytes_to_value(bytes));
            }
            10 => {
                need(wire, WT_LEN, "AttributeProto.tensors")?;
                let slice = reader.read_len_bytes()?;
                let list = tensors.get_or_insert_with(Vec::new);
                ensure_repeat(list.len(), "AttributeProto.tensors")?;
                let child = base.saturating_add(reader.pos.saturating_sub(slice.len()));
                list.push(parse_tensor(slice, depth + 1, budget, child)?);
            }
            11 => {
                need(wire, WT_LEN, "AttributeProto.graphs")?;
                let slice = reader.read_len_bytes()?;
                let list = graphs.get_or_insert_with(Vec::new);
                ensure_repeat(list.len(), "AttributeProto.graphs")?;
                let child = base.saturating_add(reader.pos.saturating_sub(slice.len()));
                list.push(parse_graph(slice, depth + 1, budget, child)?);
            }
            13 => {
                need(wire, WT_LEN, "AttributeProto.doc_string")?;
                doc_string = Some(read_string(&mut reader, "AttributeProto.doc_string")?);
            }
            14 => {
                need(wire, WT_LEN, "AttributeProto.tp")?;
                let slice = reader.read_len_bytes()?;
                type_proto = Some(parse_type_proto(slice, depth + 1, budget)?);
            }
            15 => {
                need(wire, WT_LEN, "AttributeProto.type_protos")?;
                let slice = reader.read_len_bytes()?;
                let list = type_protos.get_or_insert_with(Vec::new);
                ensure_repeat(list.len(), "AttributeProto.type_protos")?;
                list.push(parse_type_proto(slice, depth + 1, budget)?);
            }
            20 => {
                need(wire, WT_VARINT, "AttributeProto.type")?;
                attribute_type = Some(reader.read_varint()? as i64);
            }
            21 => {
                need(wire, WT_LEN, "AttributeProto.ref_attr_name")?;
                ref_attr_name = Some(read_string(&mut reader, "AttributeProto.ref_attr_name")?);
            }
            22 => {
                need(wire, WT_LEN, "AttributeProto.sparse_tensor")?;
                let slice = reader.read_len_bytes()?;
                let child = base.saturating_add(reader.pos.saturating_sub(slice.len()));
                sparse_tensor = Some(parse_sparse_tensor(slice, depth + 1, budget, child)?);
            }
            23 => {
                need(wire, WT_LEN, "AttributeProto.sparse_tensors")?;
                let slice = reader.read_len_bytes()?;
                let list = sparse_tensors.get_or_insert_with(Vec::new);
                ensure_repeat(list.len(), "AttributeProto.sparse_tensors")?;
                let child = base.saturating_add(reader.pos.saturating_sub(slice.len()));
                list.push(parse_sparse_tensor(slice, depth + 1, budget, child)?);
            }
            _ => {
                reader.skip_value(wire)?;
                unknowns.record(budget, field, &reader.data[field_start..reader.pos])?;
            }
        }
    }

    let mut obj = Map::new();
    if let Some(value) = name {
        obj.insert("name".to_string(), Value::String(value));
    }
    if let Some(value) = attribute_type {
        obj.insert("type".to_string(), Value::from(value));
        obj.insert(
            "type_label".to_string(),
            Value::String(attribute_type_label(value)),
        );
    }
    if let Some(value) = f {
        obj.insert("f".to_string(), value);
    }
    if let Some(value) = i {
        obj.insert("i".to_string(), Value::from(value));
    }
    if let Some(value) = s {
        obj.insert("s".to_string(), value);
    }
    if let Some(value) = floats {
        obj.insert("floats".to_string(), Value::Array(value));
    }
    if let Some(value) = ints {
        obj.insert(
            "ints".to_string(),
            Value::Array(value.into_iter().map(Value::from).collect()),
        );
    }
    if let Some(value) = strings {
        obj.insert("strings".to_string(), Value::Array(value));
    }
    if let Some(value) = tensor {
        obj.insert("tensor".to_string(), value);
    }
    if let Some(value) = graph {
        obj.insert("graph".to_string(), value);
    }
    if let Some(value) = tensors {
        obj.insert("tensors".to_string(), Value::Array(value));
    }
    if let Some(value) = graphs {
        obj.insert("graphs".to_string(), Value::Array(value));
    }
    if let Some(value) = type_proto {
        obj.insert("type_proto".to_string(), value);
    }
    if let Some(value) = type_protos {
        obj.insert("type_protos".to_string(), Value::Array(value));
    }
    if let Some(value) = sparse_tensor {
        obj.insert("sparse_tensor".to_string(), value);
    }
    if let Some(value) = sparse_tensors {
        obj.insert("sparse_tensors".to_string(), Value::Array(value));
    }
    if let Some(value) = ref_attr_name {
        obj.insert("ref_attr_name".to_string(), Value::String(value));
    }
    if let Some(value) = doc_string {
        obj.insert("doc_string".to_string(), Value::String(value));
    }
    unknowns.attach(&mut obj);
    Ok(Value::Object(obj))
}

// ---------------------------------------------------------------------------
// TensorProto
// ---------------------------------------------------------------------------

struct ValueCollector {
    count: usize,
    inline: Vec<Value>,
    hasher: Sha256,
    truncated: bool,
    stats: StatsAccumulator,
}

impl ValueCollector {
    fn new() -> Self {
        Self {
            count: 0,
            inline: Vec::new(),
            hasher: Sha256::new(),
            truncated: false,
            stats: StatsAccumulator::new(),
        }
    }

    fn push(&mut self, canonical: &[u8], value: Value) -> Result<(), String> {
        if self.count >= MAX_TENSOR_VALUES {
            return Err("onnx: tensor value limit exceeded".to_string());
        }
        self.count += 1;
        self.hasher.update(canonical);
        if let Some(number) = json_value_as_f64(&value) {
            self.stats.push(number);
        }
        if !self.truncated {
            if self.inline.len() < MAX_INLINE_TENSOR_VALUES {
                self.inline.push(value);
            } else {
                self.truncated = true;
                self.inline.clear();
                self.inline.shrink_to_fit();
            }
        }
        Ok(())
    }

    fn finish(self, obj: &mut Map<String, Value>, field: &str) -> Option<Value> {
        obj.insert(format!("{field}_count"), Value::from(self.count as u64));
        if self.truncated {
            obj.insert(
                format!("{field}_sha256"),
                Value::String(hex_encode(&self.hasher.finalize())),
            );
        } else {
            obj.insert(field.to_string(), Value::Array(self.inline));
        }
        (self.count > 0).then(|| self.stats.finish(self.count as u64, false))
    }
}

fn json_value_as_f64(value: &Value) -> Option<f64> {
    if let Some(number) = value.as_f64() {
        return Some(number);
    }
    if let Some(number) = value.as_i64() {
        return Some(number as f64);
    }
    if let Some(number) = value.as_u64() {
        return Some(number as f64);
    }
    let object = value.as_object()?;
    match object.get("$float").and_then(Value::as_str)? {
        "nan" => Some(f64::NAN),
        "inf" => Some(f64::INFINITY),
        "-inf" => Some(f64::NEG_INFINITY),
        _ => None,
    }
}

struct BytesCollector {
    count: usize,
    inline: Vec<Value>,
    hasher: Sha256,
    truncated: bool,
}

impl BytesCollector {
    fn new() -> Self {
        Self {
            count: 0,
            inline: Vec::new(),
            hasher: Sha256::new(),
            truncated: false,
        }
    }

    fn push(&mut self, bytes: &[u8]) -> Result<(), String> {
        if self.count >= MAX_TENSOR_VALUES {
            return Err("onnx: tensor value limit exceeded".to_string());
        }
        self.count += 1;
        self.hasher.update((bytes.len() as u64).to_le_bytes());
        self.hasher.update(bytes);
        if !self.truncated {
            if self.inline.len() < MAX_INLINE_TENSOR_VALUES {
                self.inline.push(bytes_to_value(bytes));
            } else {
                self.truncated = true;
                self.inline.clear();
                self.inline.shrink_to_fit();
            }
        }
        Ok(())
    }

    fn finish(self, obj: &mut Map<String, Value>, field: &str) {
        obj.insert(format!("{field}_count"), Value::from(self.count as u64));
        if self.truncated {
            obj.insert(
                format!("{field}_sha256"),
                Value::String(hex_encode(&self.hasher.finalize())),
            );
        } else {
            obj.insert(field.to_string(), Value::Array(self.inline));
        }
    }
}

fn push_int32_value(collector: &mut ValueCollector, raw: u64) -> Result<(), String> {
    let value = (raw as u32) as i32;
    collector.push(&value.to_le_bytes(), Value::from(i64::from(value)))
}

fn push_int64_value(collector: &mut ValueCollector, raw: u64) -> Result<(), String> {
    let value = raw as i64;
    collector.push(&value.to_le_bytes(), Value::from(value))
}

fn push_uint64_value(collector: &mut ValueCollector, raw: u64) -> Result<(), String> {
    collector.push(&raw.to_le_bytes(), Value::from(raw))
}

fn parse_tensor(
    bytes: &[u8],
    depth: usize,
    budget: &mut Budget,
    base: usize,
) -> Result<Value, String> {
    check_depth(depth)?;
    let mut reader = Reader::new(bytes);
    let mut dims: Option<Vec<i64>> = None;
    let mut data_type: Option<i64> = None;
    let mut segment: Option<Value> = None;
    let mut float_data: Option<ValueCollector> = None;
    let mut int32_data: Option<ValueCollector> = None;
    let mut string_data: Option<BytesCollector> = None;
    let mut int64_data: Option<ValueCollector> = None;
    let mut name: Option<String> = None;
    let mut raw_data: Option<(usize, String, usize, usize, u64)> = None;
    let mut double_data: Option<ValueCollector> = None;
    let mut uint64_data: Option<ValueCollector> = None;
    let mut doc_string: Option<String> = None;
    let mut external_data = StringMap::new();
    let mut data_location: Option<i64> = None;
    let mut metadata = StringMap::new();
    let mut unknowns = Unknowns::default();

    while !reader.is_empty() {
        budget.field()?;
        let field_start = reader.pos;
        let (field, wire) = reader.read_tag()?;
        match field {
            1 => {
                let list = dims.get_or_insert_with(Vec::new);
                read_i64_list(&mut reader, wire, list, MAX_REPEATED, "TensorProto.dims")?;
            }
            2 => {
                need(wire, WT_VARINT, "TensorProto.data_type")?;
                data_type = Some(reader.read_varint()? as i64);
            }
            3 => {
                need(wire, WT_LEN, "TensorProto.segment")?;
                let slice = reader.read_len_bytes()?;
                segment = Some(parse_segment(slice, depth + 1, budget)?);
            }
            4 => {
                let collector = float_data.get_or_insert_with(ValueCollector::new);
                match wire {
                    WT_FIXED32 => {
                        let bytes = reader.read_fixed32()?;
                        collector.push(&bytes, json_f32(f32::from_le_bytes(bytes)))?;
                    }
                    WT_LEN => {
                        let slice = reader.read_len_bytes()?;
                        if slice.len() % 4 != 0 {
                            return Err(
                                "onnx: packed TensorProto.float_data length must be a multiple of 4"
                                    .to_string(),
                            );
                        }
                        for chunk in slice.as_chunks::<4>().0 {
                            let bytes = [chunk[0], chunk[1], chunk[2], chunk[3]];
                            collector.push(&bytes, json_f32(f32::from_le_bytes(bytes)))?;
                        }
                    }
                    _ => {
                        return Err(format!(
                            "onnx: TensorProto.float_data has unexpected wire type {wire}"
                        ));
                    }
                }
            }
            5 => {
                let collector = int32_data.get_or_insert_with(ValueCollector::new);
                match wire {
                    WT_VARINT => {
                        let raw = reader.read_varint()?;
                        push_int32_value(collector, raw)?;
                    }
                    WT_LEN => {
                        let slice = reader.read_len_bytes()?;
                        let mut packed = Reader::new(slice);
                        while !packed.is_empty() {
                            let raw = packed.read_varint()?;
                            push_int32_value(collector, raw)?;
                        }
                    }
                    _ => {
                        return Err(format!(
                            "onnx: TensorProto.int32_data has unexpected wire type {wire}"
                        ));
                    }
                }
            }
            6 => {
                need(wire, WT_LEN, "TensorProto.string_data")?;
                let slice = reader.read_len_bytes()?;
                let collector = string_data.get_or_insert_with(BytesCollector::new);
                collector.push(slice)?;
            }
            7 => {
                let collector = int64_data.get_or_insert_with(ValueCollector::new);
                match wire {
                    WT_VARINT => {
                        let raw = reader.read_varint()?;
                        push_int64_value(collector, raw)?;
                    }
                    WT_LEN => {
                        let slice = reader.read_len_bytes()?;
                        let mut packed = Reader::new(slice);
                        while !packed.is_empty() {
                            let raw = packed.read_varint()?;
                            push_int64_value(collector, raw)?;
                        }
                    }
                    _ => {
                        return Err(format!(
                            "onnx: TensorProto.int64_data has unexpected wire type {wire}"
                        ));
                    }
                }
            }
            8 => {
                need(wire, WT_LEN, "TensorProto.name")?;
                name = Some(read_string(&mut reader, "TensorProto.name")?);
            }
            9 => {
                need(wire, WT_LEN, "TensorProto.raw_data")?;
                let slice = reader.read_len_bytes()?;
                let end = reader.pos;
                let start = end.saturating_sub(slice.len());
                let absolute = base.saturating_add(start);
                raw_data = Some((slice.len(), sha256_hex(slice), start, end, absolute as u64));
            }
            10 => {
                let collector = double_data.get_or_insert_with(ValueCollector::new);
                match wire {
                    WT_FIXED64 => {
                        let bytes = reader.read_fixed64()?;
                        collector.push(&bytes, json_f64(f64::from_le_bytes(bytes)))?;
                    }
                    WT_LEN => {
                        let slice = reader.read_len_bytes()?;
                        if slice.len() % 8 != 0 {
                            return Err(
                                "onnx: packed TensorProto.double_data length must be a multiple of 8"
                                    .to_string(),
                            );
                        }
                        for chunk in slice.as_chunks::<8>().0 {
                            let mut bytes = [0u8; 8];
                            bytes.copy_from_slice(chunk);
                            collector.push(&bytes, json_f64(f64::from_le_bytes(bytes)))?;
                        }
                    }
                    _ => {
                        return Err(format!(
                            "onnx: TensorProto.double_data has unexpected wire type {wire}"
                        ));
                    }
                }
            }
            11 => {
                let collector = uint64_data.get_or_insert_with(ValueCollector::new);
                match wire {
                    WT_VARINT => {
                        let raw = reader.read_varint()?;
                        push_uint64_value(collector, raw)?;
                    }
                    WT_LEN => {
                        let slice = reader.read_len_bytes()?;
                        let mut packed = Reader::new(slice);
                        while !packed.is_empty() {
                            let raw = packed.read_varint()?;
                            push_uint64_value(collector, raw)?;
                        }
                    }
                    _ => {
                        return Err(format!(
                            "onnx: TensorProto.uint64_data has unexpected wire type {wire}"
                        ));
                    }
                }
            }
            12 => {
                need(wire, WT_LEN, "TensorProto.doc_string")?;
                doc_string = Some(read_string(&mut reader, "TensorProto.doc_string")?);
            }
            13 => {
                need(wire, WT_LEN, "TensorProto.external_data")?;
                let slice = reader.read_len_bytes()?;
                let entry = parse_string_entry(slice, depth + 1, budget)?;
                external_data.insert(entry, "TensorProto.external_data")?;
            }
            14 => {
                need(wire, WT_VARINT, "TensorProto.data_location")?;
                data_location = Some(reader.read_varint()? as i64);
            }
            16 => {
                need(wire, WT_LEN, "TensorProto.metadata_props")?;
                let slice = reader.read_len_bytes()?;
                let entry = parse_string_entry(slice, depth + 1, budget)?;
                metadata.insert(entry, "TensorProto.metadata_props")?;
            }
            _ => {
                reader.skip_value(wire)?;
                unknowns.record(budget, field, &reader.data[field_start..reader.pos])?;
            }
        }
    }

    let mut obj = Map::new();
    if let Some(value) = name {
        obj.insert("name".to_string(), Value::String(value));
    }
    if let Some(value) = data_type {
        obj.insert("data_type".to_string(), Value::from(value));
        obj.insert(
            "data_type_label".to_string(),
            Value::String(data_type_label(value)),
        );
    }
    let dims_vec = dims.unwrap_or_default();
    if dims_vec.iter().all(|dim| *dim >= 0)
        && let Some(elements) = dims_vec
            .iter()
            .map(|&dim| u64::try_from(dim).ok())
            .collect::<Option<Vec<_>>>()
            .and_then(|dims| element_count(&dims))
    {
        obj.insert("element_count".to_string(), Value::from(elements));
    }
    obj.insert(
        "dims".to_string(),
        Value::Array(dims_vec.into_iter().map(Value::from).collect()),
    );
    let mut stats: Option<Value> = None;
    if let Some((length, digest, start, end, absolute)) = raw_data {
        obj.insert("raw_bytes".to_string(), Value::from(length as u64));
        obj.insert("raw_sha256".to_string(), Value::String(digest));
        obj.insert("raw_data_offset".to_string(), Value::from(absolute));
        if let Some(data_type) = data_type
            && let Some(scalar) = onnx_scalar_type(data_type)
            && let Some(slice) = bytes.get(start..end)
        {
            stats = summarize_raw(slice, scalar, Endian::Little);
        }
    }
    if let Some(collector) = float_data
        && let Some(collected) = collector.finish(&mut obj, "float_data")
    {
        stats.get_or_insert(collected);
    }
    if let Some(collector) = int32_data
        && let Some(collected) = collector.finish(&mut obj, "int32_data")
    {
        stats.get_or_insert(collected);
    }
    if let Some(collector) = string_data {
        collector.finish(&mut obj, "string_data");
    }
    if let Some(collector) = int64_data
        && let Some(collected) = collector.finish(&mut obj, "int64_data")
    {
        stats.get_or_insert(collected);
    }
    if let Some(collector) = double_data
        && let Some(collected) = collector.finish(&mut obj, "double_data")
    {
        stats.get_or_insert(collected);
    }
    if let Some(collector) = uint64_data
        && let Some(collected) = collector.finish(&mut obj, "uint64_data")
    {
        stats.get_or_insert(collected);
    }
    if let Some(stats) = stats {
        obj.insert("stats".to_string(), stats);
    }
    if let Some(value) = segment {
        obj.insert("segment".to_string(), value);
    }
    if let Some(value) = doc_string {
        obj.insert("doc_string".to_string(), Value::String(value));
    }
    if external_data.count > 0 {
        obj.insert("external_data".to_string(), external_data.into_value());
    }
    if let Some(value) = data_location {
        obj.insert("data_location".to_string(), Value::from(value));
        obj.insert(
            "data_location_label".to_string(),
            Value::String(data_location_label(value)),
        );
    }
    if metadata.count > 0 {
        obj.insert("metadata_props".to_string(), metadata.into_value());
    }
    unknowns.attach(&mut obj);
    Ok(Value::Object(obj))
}

fn parse_segment(bytes: &[u8], depth: usize, budget: &mut Budget) -> Result<Value, String> {
    check_depth(depth)?;
    let mut reader = Reader::new(bytes);
    let mut begin: Option<i64> = None;
    let mut end: Option<i64> = None;
    let mut unknowns = Unknowns::default();
    while !reader.is_empty() {
        budget.field()?;
        let field_start = reader.pos;
        let (field, wire) = reader.read_tag()?;
        match field {
            1 => {
                need(wire, WT_VARINT, "TensorProto.Segment.begin")?;
                begin = Some(reader.read_varint()? as i64);
            }
            2 => {
                need(wire, WT_VARINT, "TensorProto.Segment.end")?;
                end = Some(reader.read_varint()? as i64);
            }
            _ => {
                reader.skip_value(wire)?;
                unknowns.record(budget, field, &reader.data[field_start..reader.pos])?;
            }
        }
    }
    let mut obj = Map::new();
    if let Some(value) = begin {
        obj.insert("begin".to_string(), Value::from(value));
    }
    if let Some(value) = end {
        obj.insert("end".to_string(), Value::from(value));
    }
    unknowns.attach(&mut obj);
    Ok(Value::Object(obj))
}

// ---------------------------------------------------------------------------
// ValueInfoProto, TypeProto and shapes
// ---------------------------------------------------------------------------

fn parse_value_info(bytes: &[u8], depth: usize, budget: &mut Budget) -> Result<Value, String> {
    check_depth(depth)?;
    let mut reader = Reader::new(bytes);
    let mut name: Option<String> = None;
    let mut type_value: Option<Value> = None;
    let mut doc_string: Option<String> = None;
    let mut metadata = StringMap::new();
    let mut unknowns = Unknowns::default();
    while !reader.is_empty() {
        budget.field()?;
        let field_start = reader.pos;
        let (field, wire) = reader.read_tag()?;
        match field {
            1 => {
                need(wire, WT_LEN, "ValueInfoProto.name")?;
                name = Some(read_string(&mut reader, "ValueInfoProto.name")?);
            }
            2 => {
                need(wire, WT_LEN, "ValueInfoProto.type")?;
                let slice = reader.read_len_bytes()?;
                type_value = Some(parse_type_proto(slice, depth + 1, budget)?);
            }
            3 => {
                need(wire, WT_LEN, "ValueInfoProto.doc_string")?;
                doc_string = Some(read_string(&mut reader, "ValueInfoProto.doc_string")?);
            }
            4 => {
                need(wire, WT_LEN, "ValueInfoProto.metadata_props")?;
                let slice = reader.read_len_bytes()?;
                let entry = parse_string_entry(slice, depth + 1, budget)?;
                metadata.insert(entry, "ValueInfoProto.metadata_props")?;
            }
            _ => {
                reader.skip_value(wire)?;
                unknowns.record(budget, field, &reader.data[field_start..reader.pos])?;
            }
        }
    }
    let mut obj = Map::new();
    if let Some(value) = name {
        obj.insert("name".to_string(), Value::String(value));
    }
    if let Some(value) = type_value {
        obj.insert("type".to_string(), value);
    }
    if let Some(value) = doc_string {
        obj.insert("doc_string".to_string(), Value::String(value));
    }
    if metadata.count > 0 {
        obj.insert("metadata_props".to_string(), metadata.into_value());
    }
    unknowns.attach(&mut obj);
    Ok(Value::Object(obj))
}

fn parse_type_proto(bytes: &[u8], depth: usize, budget: &mut Budget) -> Result<Value, String> {
    check_depth(depth)?;
    let mut reader = Reader::new(bytes);
    let mut tensor_type: Option<Value> = None;
    let mut sequence_type: Option<Value> = None;
    let mut map_type: Option<Value> = None;
    let mut optional_type: Option<Value> = None;
    let mut sparse_tensor_type: Option<Value> = None;
    let mut denotation: Option<String> = None;
    let mut unknowns = Unknowns::default();
    while !reader.is_empty() {
        budget.field()?;
        let field_start = reader.pos;
        let (field, wire) = reader.read_tag()?;
        match field {
            1 => {
                need(wire, WT_LEN, "TypeProto.tensor_type")?;
                let slice = reader.read_len_bytes()?;
                tensor_type = Some(parse_tensor_type(slice, depth + 1, budget)?);
            }
            4 => {
                need(wire, WT_LEN, "TypeProto.sequence_type")?;
                let slice = reader.read_len_bytes()?;
                sequence_type = Some(parse_elem_type_wrapper(
                    slice,
                    depth + 1,
                    budget,
                    "SequenceTypeProto.elem_type",
                )?);
            }
            5 => {
                need(wire, WT_LEN, "TypeProto.map_type")?;
                let slice = reader.read_len_bytes()?;
                map_type = Some(parse_map_type(slice, depth + 1, budget)?);
            }
            6 => {
                need(wire, WT_LEN, "TypeProto.denotation")?;
                denotation = Some(read_string(&mut reader, "TypeProto.denotation")?);
            }
            8 => {
                need(wire, WT_LEN, "TypeProto.sparse_tensor_type")?;
                let slice = reader.read_len_bytes()?;
                sparse_tensor_type = Some(parse_tensor_type(slice, depth + 1, budget)?);
            }
            9 => {
                need(wire, WT_LEN, "TypeProto.optional_type")?;
                let slice = reader.read_len_bytes()?;
                optional_type = Some(parse_elem_type_wrapper(
                    slice,
                    depth + 1,
                    budget,
                    "OptionalTypeProto.elem_type",
                )?);
            }
            _ => {
                reader.skip_value(wire)?;
                unknowns.record(budget, field, &reader.data[field_start..reader.pos])?;
            }
        }
    }
    let mut obj = Map::new();
    if let Some(value) = tensor_type {
        obj.insert("tensor_type".to_string(), value);
    }
    if let Some(value) = sequence_type {
        obj.insert("sequence_type".to_string(), value);
    }
    if let Some(value) = map_type {
        obj.insert("map_type".to_string(), value);
    }
    if let Some(value) = optional_type {
        obj.insert("optional_type".to_string(), value);
    }
    if let Some(value) = sparse_tensor_type {
        obj.insert("sparse_tensor_type".to_string(), value);
    }
    if let Some(value) = denotation {
        obj.insert("denotation".to_string(), Value::String(value));
    }
    unknowns.attach(&mut obj);
    Ok(Value::Object(obj))
}

fn parse_tensor_type(bytes: &[u8], depth: usize, budget: &mut Budget) -> Result<Value, String> {
    check_depth(depth)?;
    let mut reader = Reader::new(bytes);
    let mut elem_type: Option<i64> = None;
    let mut shape: Option<Value> = None;
    let mut unknowns = Unknowns::default();
    while !reader.is_empty() {
        budget.field()?;
        let field_start = reader.pos;
        let (field, wire) = reader.read_tag()?;
        match field {
            1 => {
                need(wire, WT_VARINT, "TensorTypeProto.elem_type")?;
                elem_type = Some(reader.read_varint()? as i64);
            }
            2 => {
                need(wire, WT_LEN, "TensorTypeProto.shape")?;
                let slice = reader.read_len_bytes()?;
                shape = Some(parse_shape(slice, depth + 1, budget)?);
            }
            _ => {
                reader.skip_value(wire)?;
                unknowns.record(budget, field, &reader.data[field_start..reader.pos])?;
            }
        }
    }
    let mut obj = Map::new();
    if let Some(value) = elem_type {
        obj.insert("elem_type".to_string(), Value::from(value));
        obj.insert(
            "elem_type_label".to_string(),
            Value::String(data_type_label(value)),
        );
    }
    if let Some(value) = shape {
        obj.insert("shape".to_string(), value);
    }
    unknowns.attach(&mut obj);
    Ok(Value::Object(obj))
}

fn parse_elem_type_wrapper(
    bytes: &[u8],
    depth: usize,
    budget: &mut Budget,
    what: &str,
) -> Result<Value, String> {
    check_depth(depth)?;
    let mut reader = Reader::new(bytes);
    let mut elem_type: Option<Value> = None;
    let mut unknowns = Unknowns::default();
    while !reader.is_empty() {
        budget.field()?;
        let field_start = reader.pos;
        let (field, wire) = reader.read_tag()?;
        match field {
            1 => {
                need(wire, WT_LEN, what)?;
                let slice = reader.read_len_bytes()?;
                elem_type = Some(parse_type_proto(slice, depth + 1, budget)?);
            }
            _ => {
                reader.skip_value(wire)?;
                unknowns.record(budget, field, &reader.data[field_start..reader.pos])?;
            }
        }
    }
    let mut obj = Map::new();
    if let Some(value) = elem_type {
        obj.insert("elem_type".to_string(), value);
    }
    unknowns.attach(&mut obj);
    Ok(Value::Object(obj))
}

fn parse_map_type(bytes: &[u8], depth: usize, budget: &mut Budget) -> Result<Value, String> {
    check_depth(depth)?;
    let mut reader = Reader::new(bytes);
    let mut key_type: Option<i64> = None;
    let mut value_type: Option<Value> = None;
    let mut unknowns = Unknowns::default();
    while !reader.is_empty() {
        budget.field()?;
        let field_start = reader.pos;
        let (field, wire) = reader.read_tag()?;
        match field {
            1 => {
                need(wire, WT_VARINT, "MapTypeProto.key_type")?;
                key_type = Some(reader.read_varint()? as i64);
            }
            2 => {
                need(wire, WT_LEN, "MapTypeProto.value_type")?;
                let slice = reader.read_len_bytes()?;
                value_type = Some(parse_type_proto(slice, depth + 1, budget)?);
            }
            _ => {
                reader.skip_value(wire)?;
                unknowns.record(budget, field, &reader.data[field_start..reader.pos])?;
            }
        }
    }
    let mut obj = Map::new();
    if let Some(value) = key_type {
        obj.insert("key_type".to_string(), Value::from(value));
        obj.insert(
            "key_type_label".to_string(),
            Value::String(data_type_label(value)),
        );
    }
    if let Some(value) = value_type {
        obj.insert("value_type".to_string(), value);
    }
    unknowns.attach(&mut obj);
    Ok(Value::Object(obj))
}

fn parse_shape(bytes: &[u8], depth: usize, budget: &mut Budget) -> Result<Value, String> {
    check_depth(depth)?;
    let mut reader = Reader::new(bytes);
    let mut dims: Vec<Value> = Vec::new();
    let mut unknowns = Unknowns::default();
    while !reader.is_empty() {
        budget.field()?;
        let field_start = reader.pos;
        let (field, wire) = reader.read_tag()?;
        match field {
            1 => {
                need(wire, WT_LEN, "TensorShapeProto.dim")?;
                let slice = reader.read_len_bytes()?;
                ensure_repeat(dims.len(), "TensorShapeProto.dim")?;
                dims.push(parse_dimension(slice, depth + 1, budget)?);
            }
            _ => {
                reader.skip_value(wire)?;
                unknowns.record(budget, field, &reader.data[field_start..reader.pos])?;
            }
        }
    }
    let mut obj = Map::new();
    obj.insert("dim".to_string(), Value::Array(dims));
    unknowns.attach(&mut obj);
    Ok(Value::Object(obj))
}

fn parse_dimension(bytes: &[u8], depth: usize, budget: &mut Budget) -> Result<Value, String> {
    check_depth(depth)?;
    let mut reader = Reader::new(bytes);
    let mut dim_value: Option<i64> = None;
    let mut dim_param: Option<String> = None;
    let mut denotation: Option<String> = None;
    let mut unknowns = Unknowns::default();
    while !reader.is_empty() {
        budget.field()?;
        let field_start = reader.pos;
        let (field, wire) = reader.read_tag()?;
        match field {
            1 => {
                need(wire, WT_VARINT, "TensorShapeProto.Dimension.dim_value")?;
                dim_value = Some(reader.read_varint()? as i64);
            }
            2 => {
                need(wire, WT_LEN, "TensorShapeProto.Dimension.dim_param")?;
                dim_param = Some(read_string(
                    &mut reader,
                    "TensorShapeProto.Dimension.dim_param",
                )?);
            }
            3 => {
                need(wire, WT_LEN, "TensorShapeProto.Dimension.denotation")?;
                denotation = Some(read_string(
                    &mut reader,
                    "TensorShapeProto.Dimension.denotation",
                )?);
            }
            _ => {
                reader.skip_value(wire)?;
                unknowns.record(budget, field, &reader.data[field_start..reader.pos])?;
            }
        }
    }
    let mut obj = Map::new();
    if let Some(value) = dim_value {
        obj.insert("dim_value".to_string(), Value::from(value));
    }
    if let Some(value) = dim_param {
        obj.insert("dim_param".to_string(), Value::String(value));
    }
    if let Some(value) = denotation {
        obj.insert("denotation".to_string(), Value::String(value));
    }
    unknowns.attach(&mut obj);
    Ok(Value::Object(obj))
}

// ---------------------------------------------------------------------------
// SparseTensorProto and TensorAnnotation
// ---------------------------------------------------------------------------

fn parse_sparse_tensor(
    bytes: &[u8],
    depth: usize,
    budget: &mut Budget,
    base: usize,
) -> Result<Value, String> {
    check_depth(depth)?;
    let mut reader = Reader::new(bytes);
    let mut values: Option<Value> = None;
    let mut indices: Option<Value> = None;
    let mut dims: Option<Vec<i64>> = None;
    let mut unknowns = Unknowns::default();
    while !reader.is_empty() {
        budget.field()?;
        let field_start = reader.pos;
        let (field, wire) = reader.read_tag()?;
        match field {
            1 => {
                need(wire, WT_LEN, "SparseTensorProto.values")?;
                let slice = reader.read_len_bytes()?;
                let child = base.saturating_add(reader.pos.saturating_sub(slice.len()));
                values = Some(parse_tensor(slice, depth + 1, budget, child)?);
            }
            2 => {
                need(wire, WT_LEN, "SparseTensorProto.indices")?;
                let slice = reader.read_len_bytes()?;
                let child = base.saturating_add(reader.pos.saturating_sub(slice.len()));
                indices = Some(parse_tensor(slice, depth + 1, budget, child)?);
            }
            3 => {
                let list = dims.get_or_insert_with(Vec::new);
                read_i64_list(
                    &mut reader,
                    wire,
                    list,
                    MAX_REPEATED,
                    "SparseTensorProto.dims",
                )?;
            }
            _ => {
                reader.skip_value(wire)?;
                unknowns.record(budget, field, &reader.data[field_start..reader.pos])?;
            }
        }
    }
    let mut obj = Map::new();
    if let Some(value) = values {
        obj.insert("values".to_string(), value);
    }
    if let Some(value) = indices {
        obj.insert("indices".to_string(), value);
    }
    if let Some(value) = dims {
        obj.insert(
            "dims".to_string(),
            Value::Array(value.into_iter().map(Value::from).collect()),
        );
    }
    unknowns.attach(&mut obj);
    Ok(Value::Object(obj))
}

fn parse_tensor_annotation(
    bytes: &[u8],
    depth: usize,
    budget: &mut Budget,
) -> Result<Value, String> {
    check_depth(depth)?;
    let mut reader = Reader::new(bytes);
    let mut tensor_name: Option<String> = None;
    let mut quant_parameter_tensor_names = StringMap::new();
    let mut unknowns = Unknowns::default();
    while !reader.is_empty() {
        budget.field()?;
        let field_start = reader.pos;
        let (field, wire) = reader.read_tag()?;
        match field {
            1 => {
                need(wire, WT_LEN, "TensorAnnotation.tensor_name")?;
                tensor_name = Some(read_string(&mut reader, "TensorAnnotation.tensor_name")?);
            }
            2 => {
                need(
                    wire,
                    WT_LEN,
                    "TensorAnnotation.quant_parameter_tensor_names",
                )?;
                let slice = reader.read_len_bytes()?;
                let entry = parse_string_entry(slice, depth + 1, budget)?;
                quant_parameter_tensor_names
                    .insert(entry, "TensorAnnotation.quant_parameter_tensor_names")?;
            }
            _ => {
                reader.skip_value(wire)?;
                unknowns.record(budget, field, &reader.data[field_start..reader.pos])?;
            }
        }
    }
    let mut obj = Map::new();
    if let Some(value) = tensor_name {
        obj.insert("tensor_name".to_string(), Value::String(value));
    }
    if quant_parameter_tensor_names.count > 0 {
        obj.insert(
            "quant_parameter_tensor_names".to_string(),
            quant_parameter_tensor_names.into_value(),
        );
    }
    unknowns.attach(&mut obj);
    Ok(Value::Object(obj))
}

#[cfg(test)]
#[path = "../../tests/unit/diff/onnx.rs"]
mod tests;
