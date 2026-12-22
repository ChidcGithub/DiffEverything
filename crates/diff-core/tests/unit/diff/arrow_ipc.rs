//! Unit tests for the Arrow IPC parser with a small forward FlatBuffers writer.
use super::*;

#[derive(Clone)]
enum Cell {
    None,
    U8(u8),
    Bool(bool),
    I16(i16),
    I32(i32),
    I64(i64),
    Offset,
}

#[derive(Clone)]
struct Table {
    pos: usize,
    slots: Vec<usize>,
}

struct Fb {
    buf: Vec<u8>,
}

impl Fb {
    fn new() -> Self {
        Self { buf: vec![0; 4] }
    }

    fn pad(&mut self, align: usize) {
        while !self.buf.len().is_multiple_of(align) {
            self.buf.push(0);
        }
    }

    fn write_u32(&mut self, pos: usize, value: u32) {
        self.buf[pos..pos + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn table(&mut self, cells: &[Cell]) -> Table {
        self.pad(2);
        let vtable_pos = self.buf.len();
        let vtable_len = (4 + cells.len() * 2) as u16;
        let object_len = (8 + cells.len() * 8) as u16;
        self.buf.extend_from_slice(&vtable_len.to_le_bytes());
        self.buf.extend_from_slice(&object_len.to_le_bytes());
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
                Cell::Bool(value) => bytes[0] = u8::from(*value),
                Cell::I16(value) => bytes[..2].copy_from_slice(&value.to_le_bytes()),
                Cell::I32(value) => bytes[..4].copy_from_slice(&value.to_le_bytes()),
                Cell::I64(value) => bytes.copy_from_slice(&value.to_le_bytes()),
            }
            self.buf.extend_from_slice(&bytes);
        }
        Table { pos, slots }
    }

    fn set_offset(&mut self, table: &Table, index: usize, target: usize) {
        let slot = table.slots[index];
        let relative = target
            .checked_sub(slot)
            .expect("child object must follow parent offset slot");
        self.write_u32(slot, relative as u32);
    }

    fn set_vector_offset(&mut self, element_pos: usize, target: usize) {
        let relative = target
            .checked_sub(element_pos)
            .expect("child object must follow vector element");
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

    fn vector_bytes(&mut self, count: usize, bytes: &[u8]) -> usize {
        self.pad(4);
        let pos = self.buf.len();
        self.buf.extend_from_slice(&(count as u32).to_le_bytes());
        self.buf.extend_from_slice(bytes);
        pos
    }

    fn root(&mut self, table: &Table) {
        let pos = table.pos as u32;
        self.write_u32(0, pos);
    }

    fn finish(self) -> Vec<u8> {
        self.buf
    }
}

#[derive(Clone)]
enum TypeSpec {
    Int { bits: i32, signed: bool },
    Utf8,
}

#[derive(Clone)]
struct FieldSpec {
    name: String,
    nullable: bool,
    type_spec: TypeSpec,
    dictionary: Option<i64>,
}

fn add_type(fb: &mut Fb, spec: &TypeSpec) -> Table {
    match spec {
        TypeSpec::Int { bits, signed } => fb.table(&[Cell::I32(*bits), Cell::Bool(*signed)]),
        TypeSpec::Utf8 => fb.table(&[]),
    }
}

fn add_field(fb: &mut Fb, spec: &FieldSpec) -> Table {
    let type_id = match spec.type_spec {
        TypeSpec::Int { .. } => 2u8,
        TypeSpec::Utf8 => 5u8,
    };
    let field = fb.table(&[
        Cell::Offset,
        Cell::Bool(spec.nullable),
        Cell::U8(type_id),
        Cell::Offset,
        if spec.dictionary.is_some() {
            Cell::Offset
        } else {
            Cell::None
        },
    ]);
    let name = fb.string(&spec.name);
    fb.set_offset(&field, 0, name);
    let type_table = add_type(fb, &spec.type_spec);
    fb.set_offset(&field, 3, type_table.pos);
    if let Some(id) = spec.dictionary {
        let dict = fb.table(&[Cell::I64(id), Cell::None, Cell::Bool(false), Cell::I16(0)]);
        fb.set_offset(&field, 4, dict.pos);
    }
    field
}

fn add_schema(fb: &mut Fb, fields: &[FieldSpec]) -> Table {
    let schema = fb.table(&[Cell::I16(0), Cell::Offset, Cell::None, Cell::None]);
    let (vector_pos, elements) = fb.vector_offsets(fields.len());
    fb.set_offset(&schema, 1, vector_pos);
    for (spec, element) in fields.iter().zip(elements) {
        let field = add_field(fb, spec);
        fb.set_vector_offset(element, field.pos);
    }
    schema
}

fn add_record_batch(
    fb: &mut Fb,
    length: i64,
    nodes: &[(i64, i64)],
    buffers: &[(i64, i64)],
) -> Table {
    let batch = fb.table(&[Cell::I64(length), Cell::Offset, Cell::Offset]);
    let mut node_bytes = Vec::new();
    for (node_length, null_count) in nodes {
        node_bytes.extend_from_slice(&node_length.to_le_bytes());
        node_bytes.extend_from_slice(&null_count.to_le_bytes());
    }
    let nodes_pos = fb.vector_bytes(nodes.len(), &node_bytes);
    fb.set_offset(&batch, 1, nodes_pos);
    let mut buffer_bytes = Vec::new();
    for (offset, buffer_length) in buffers {
        buffer_bytes.extend_from_slice(&offset.to_le_bytes());
        buffer_bytes.extend_from_slice(&buffer_length.to_le_bytes());
    }
    let buffers_pos = fb.vector_bytes(buffers.len(), &buffer_bytes);
    fb.set_offset(&batch, 2, buffers_pos);
    batch
}

#[allow(clippy::too_many_arguments)]
fn build_message(
    version: i16,
    header_type: u8,
    body_len: i64,
    dictionary: Option<(i64, bool)>,
    length: i64,
    nodes: &[(i64, i64)],
    buffers: &[(i64, i64)],
    fields: &[FieldSpec],
) -> Vec<u8> {
    let mut fb = Fb::new();
    let message = fb.table(&[
        Cell::I16(version),
        Cell::U8(header_type),
        Cell::Offset,
        Cell::I64(body_len),
        Cell::None,
    ]);
    fb.root(&message);
    match header_type {
        1 => {
            let schema = add_schema(&mut fb, fields);
            fb.set_offset(&message, 2, schema.pos);
        }
        2 => {
            let (dict_id, is_delta) = dictionary.expect("dictionary id");
            let dict_batch = fb.table(&[Cell::I64(dict_id), Cell::Offset, Cell::Bool(is_delta)]);
            let batch = add_record_batch(&mut fb, length, nodes, buffers);
            fb.set_offset(&dict_batch, 1, batch.pos);
            fb.set_offset(&message, 2, dict_batch.pos);
        }
        3 => {
            let batch = add_record_batch(&mut fb, length, nodes, buffers);
            fb.set_offset(&message, 2, batch.pos);
        }
        _ => {}
    }
    fb.finish()
}

fn add_blocks(fb: &mut Fb, blocks: &[(i64, i32, i64)]) -> usize {
    let mut bytes = Vec::new();
    for (offset, metadata_length, body_length) in blocks {
        let mut block = [0u8; 24];
        block[..8].copy_from_slice(&offset.to_le_bytes());
        block[8..12].copy_from_slice(&metadata_length.to_le_bytes());
        block[16..].copy_from_slice(&body_length.to_le_bytes());
        bytes.extend_from_slice(&block);
    }
    fb.vector_bytes(blocks.len(), &bytes)
}

fn build_footer(
    version: i16,
    fields: &[FieldSpec],
    dictionaries: &[(i64, i32, i64)],
    batches: &[(i64, i32, i64)],
) -> Vec<u8> {
    let mut fb = Fb::new();
    let footer = fb.table(&[
        Cell::I16(version),
        Cell::Offset,
        Cell::Offset,
        Cell::Offset,
        Cell::None,
    ]);
    fb.root(&footer);
    let schema = add_schema(&mut fb, fields);
    fb.set_offset(&footer, 1, schema.pos);
    let dict_blocks = add_blocks(&mut fb, dictionaries);
    fb.set_offset(&footer, 2, dict_blocks);
    let record_blocks = add_blocks(&mut fb, batches);
    fb.set_offset(&footer, 3, record_blocks);
    fb.finish()
}

fn encapsulate(metadata: &[u8], body: &[u8], continuation: bool) -> (Vec<u8>, usize) {
    let mut padded = metadata.to_vec();
    while !padded.len().is_multiple_of(8) {
        padded.push(0);
    }
    let mut out = Vec::new();
    let prefix = if continuation { 8 } else { 4 };
    if continuation {
        out.extend_from_slice(&[0xFF; 4]);
    }
    out.extend_from_slice(&(padded.len() as u32).to_le_bytes());
    out.extend_from_slice(&padded);
    out.extend_from_slice(body);
    (out, prefix + padded.len())
}

fn standard_fields() -> Vec<FieldSpec> {
    vec![
        FieldSpec {
            name: "id".to_string(),
            nullable: false,
            type_spec: TypeSpec::Int {
                bits: 32,
                signed: true,
            },
            dictionary: None,
        },
        FieldSpec {
            name: "name".to_string(),
            nullable: true,
            type_spec: TypeSpec::Utf8,
            dictionary: None,
        },
    ]
}

fn build_file_with_body(body: &[u8], rows: i64) -> Vec<u8> {
    let fields = standard_fields();
    let meta = build_message(
        4,
        3,
        body.len() as i64,
        None,
        rows,
        &[(rows, 0), (rows, 1)],
        &[(0, 8), (8, 8)],
        &fields,
    );
    let (message, metadata_length) = encapsulate(&meta, body, true);
    let block_offset = 8i64;
    let mut file = b"ARROW1\0\0".to_vec();
    file.extend_from_slice(&message);
    let footer = build_footer(
        4,
        &fields,
        &[],
        &[(block_offset, metadata_length as i32, body.len() as i64)],
    );
    file.extend_from_slice(&footer);
    file.extend_from_slice(&(footer.len() as u32).to_le_bytes());
    file.extend_from_slice(b"ARROW1");
    file
}

#[test]
fn parses_file_schema_record_batch_and_body_digest() {
    let body = [1u8, 2, 3, 4, 5, 6, 7, 8];
    let bytes = build_file_with_body(&body, 3);
    let value = parse_arrow_ipc(&bytes).expect("valid arrow file");
    assert_eq!(value["format"], "arrow-ipc");
    assert_eq!(value["container"], "file");
    assert_eq!(value["magic_valid"], true);
    assert_eq!(value["version_name"], "V5");
    assert_eq!(value["schema"]["fields"][0]["name"], "id");
    assert_eq!(value["schema"]["fields"][0]["type"]["type"], "int");
    assert_eq!(value["schema"]["fields"][0]["type"]["bit_width"], 32);
    assert_eq!(value["schema"]["fields"][0]["type"]["signed"], true);
    assert_eq!(value["schema"]["fields"][1]["name"], "name");
    assert_eq!(value["schema"]["fields"][1]["nullable"], true);
    assert_eq!(value["schema"]["fields"][1]["type"]["type"], "utf8");
    assert_eq!(value["record_batches"][0]["record_batch"]["length"], 3);
    assert_eq!(
        value["record_batches"][0]["record_batch"]["nodes"][0]["length"],
        3
    );
    assert_eq!(
        value["record_batches"][0]["record_batch"]["buffers"][1]["length"],
        8
    );
    assert_eq!(
        value["record_batches"][0]["body_sha256"],
        hex_lower(&Sha256::digest(body))
    );
    assert_eq!(value["summary"]["total_rows"], 3);
    assert_eq!(value["summary"]["record_batch_count"], 1);
    assert_eq!(value["summary"]["field_count"], 2);
}

#[test]
fn detects_body_changes_and_dictionaries() {
    let left = build_file_with_body(&[1u8, 2, 3, 4, 5, 6, 7, 8], 2);
    let right = build_file_with_body(&[1u8, 2, 3, 4, 5, 6, 7, 9], 2);
    let left_value = parse_arrow_ipc(&left).unwrap();
    let right_value = parse_arrow_ipc(&right).unwrap();
    assert_ne!(
        left_value["record_batches"][0]["body_sha256"],
        right_value["record_batches"][0]["body_sha256"]
    );

    let mut fields = standard_fields();
    fields[1].dictionary = Some(7);
    let schema_meta = build_message(4, 1, 0, None, 0, &[], &[], &fields);
    let dict_meta = build_message(4, 2, 8, Some((7, false)), 2, &[(2, 0)], &[(0, 8)], &[]);
    let dict_body = [9u8, 8, 7, 6, 5, 4, 3, 2];
    let (schema_msg, _) = encapsulate(&schema_meta, &[], true);
    let (dict_msg, dict_meta_len) = encapsulate(&dict_meta, &dict_body, true);
    let mut file = b"ARROW1\0\0".to_vec();
    file.extend_from_slice(&schema_msg);
    let dict_offset = file.len() as i64;
    file.extend_from_slice(&dict_msg);
    let footer = build_footer(4, &fields, &[(dict_offset, dict_meta_len as i32, 8)], &[]);
    file.extend_from_slice(&footer);
    file.extend_from_slice(&(footer.len() as u32).to_le_bytes());
    file.extend_from_slice(b"ARROW1");
    let value = parse_arrow_ipc(&file).unwrap();
    assert_eq!(value["schema"]["fields"][1]["dictionary"]["id"], 7);
    assert_eq!(value["summary"]["dictionary_ids"], serde_json::json!([7]));
    assert_eq!(value["dictionaries"][0]["dictionary_batch"]["id"], 7);
    assert_eq!(
        value["dictionaries"][0]["body_sha256"],
        hex_lower(&Sha256::digest(dict_body))
    );
}

#[test]
fn parses_stream_messages_and_end_of_stream() {
    let fields = standard_fields();
    let schema_meta = build_message(4, 1, 0, None, 0, &[], &[], &fields);
    let (schema_msg, _) = encapsulate(&schema_meta, &[], true);
    let body = [4u8, 3, 2, 1, 8, 7, 6, 5];
    let batch_meta = build_message(4, 3, body.len() as i64, None, 1, &[(1, 0)], &[(0, 8)], &[]);
    let (batch_msg, _) = encapsulate(&batch_meta, &body, true);
    let mut stream = schema_msg;
    stream.extend_from_slice(&batch_msg);
    stream.extend_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF, 0, 0, 0, 0]);
    assert!(is_arrow_stream_header(&stream));
    let value = parse_arrow_ipc(&stream).expect("valid stream");
    assert_eq!(value["container"], "stream");
    assert_eq!(value["summary"]["schema_messages"], 1);
    assert_eq!(value["summary"]["record_batch_count"], 1);
    assert_eq!(value["summary"]["total_rows"], 1);
    assert_eq!(value["summary"]["end_of_stream"], true);
    assert_eq!(
        value["messages"][1]["body_sha256"],
        hex_lower(&Sha256::digest(body))
    );
    assert_eq!(value["messages"][1]["record_batch"]["length"], 1);
}

#[test]
fn rejects_malformed_arrow_inputs_safely() {
    assert!(parse_arrow_ipc(b"not arrow").is_err());
    assert!(parse_arrow_ipc(b"ARROW1\0\0").is_err());
    let valid = build_file_with_body(&[0; 8], 1);
    let truncated = &valid[..valid.len() - 8];
    assert!(parse_arrow_ipc(truncated).is_err());
    let mut corrupt_magic = valid.clone();
    let len = corrupt_magic.len();
    corrupt_magic[len - 1] = b'X';
    assert!(parse_arrow_ipc(&corrupt_magic).is_err());
    let mut corrupt_footer = valid.clone();
    let footer_len = u32::from_le_bytes([
        corrupt_footer[len - 10],
        corrupt_footer[len - 9],
        corrupt_footer[len - 8],
        corrupt_footer[len - 7],
    ]) as usize;
    let footer_start = len - 10 - footer_len;
    corrupt_footer[footer_start] = 0xFF;
    assert!(parse_arrow_ipc(&corrupt_footer).is_err());

    let meta = build_message(4, 1, 0, None, 0, &[], &[], &standard_fields());
    let mut stream = Vec::new();
    stream.extend_from_slice(&[0xFF; 4]);
    stream.extend_from_slice(&1000u32.to_le_bytes());
    stream.extend_from_slice(&meta);
    assert!(parse_arrow_ipc(&stream).is_err());
}
