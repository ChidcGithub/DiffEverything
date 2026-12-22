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
    Int {
        bits: i32,
        signed: bool,
    },
    Float {
        precision: i16,
    },
    Bool,
    Utf8,
    Binary,
    LargeUtf8,
    FixedSizeBinary {
        byte_width: i32,
    },
    Decimal {
        precision: i32,
        scale: i32,
        bit_width: i32,
    },
    Date {
        unit: i16,
    },
    Time {
        unit: i16,
        bit_width: i32,
    },
    Timestamp {
        unit: i16,
    },
    Interval {
        unit: i16,
    },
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
        TypeSpec::Float { precision } => fb.table(&[Cell::I16(*precision)]),
        TypeSpec::Bool | TypeSpec::Utf8 | TypeSpec::Binary | TypeSpec::LargeUtf8 => fb.table(&[]),
        TypeSpec::FixedSizeBinary { byte_width } => fb.table(&[Cell::I32(*byte_width)]),
        TypeSpec::Decimal {
            precision,
            scale,
            bit_width,
        } => fb.table(&[
            Cell::I32(*precision),
            Cell::I32(*scale),
            Cell::I32(*bit_width),
        ]),
        TypeSpec::Date { unit } => fb.table(&[Cell::I16(*unit)]),
        TypeSpec::Time { unit, bit_width } => fb.table(&[Cell::I16(*unit), Cell::I32(*bit_width)]),
        TypeSpec::Timestamp { unit } => fb.table(&[Cell::I16(*unit)]),
        TypeSpec::Interval { unit } => fb.table(&[Cell::I16(*unit)]),
    }
}

fn add_field(fb: &mut Fb, spec: &FieldSpec) -> Table {
    let type_id = match spec.type_spec {
        TypeSpec::Int { .. } => 2u8,
        TypeSpec::Float { .. } => 3u8,
        TypeSpec::Binary => 4u8,
        TypeSpec::Utf8 => 5u8,
        TypeSpec::Bool => 6u8,
        TypeSpec::Decimal { .. } => 7u8,
        TypeSpec::Date { .. } => 8u8,
        TypeSpec::Time { .. } => 9u8,
        TypeSpec::Timestamp { .. } => 10u8,
        TypeSpec::Interval { .. } => 11u8,
        TypeSpec::FixedSizeBinary { .. } => 15u8,
        TypeSpec::LargeUtf8 => 20u8,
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

fn build_file(
    fields: &[FieldSpec],
    rows: i64,
    nodes: &[(i64, i64)],
    buffers: &[(i64, i64)],
    body: &[u8],
) -> Vec<u8> {
    let meta = build_message(4, 3, body.len() as i64, None, rows, nodes, buffers, fields);
    let (message, metadata_length) = encapsulate(&meta, body, true);
    let block_offset = 8i64;
    let mut file = b"ARROW1\0\0".to_vec();
    file.extend_from_slice(&message);
    let footer = build_footer(
        4,
        fields,
        &[],
        &[(block_offset, metadata_length as i32, body.len() as i64)],
    );
    file.extend_from_slice(&footer);
    file.extend_from_slice(&(footer.len() as u32).to_le_bytes());
    file.extend_from_slice(b"ARROW1");
    file
}

fn pad8(bytes: &mut Vec<u8>) {
    while !bytes.len().is_multiple_of(8) {
        bytes.push(0);
    }
}

struct BodyBuilder {
    bytes: Vec<u8>,
    buffers: Vec<(i64, i64)>,
}

impl BodyBuilder {
    fn new() -> Self {
        Self {
            bytes: Vec::new(),
            buffers: Vec::new(),
        }
    }

    fn buffer(&mut self, data: &[u8]) {
        pad8(&mut self.bytes);
        let offset = self.bytes.len() as i64;
        self.bytes.extend_from_slice(data);
        self.buffers.push((offset, data.len() as i64));
    }

    fn empty_buffer(&mut self) {
        let offset = self.bytes.len() as i64;
        self.buffers.push((offset, 0));
    }

    fn finish(self) -> (Vec<(i64, i64)>, Vec<u8>) {
        (self.buffers, self.bytes)
    }
}

fn field(name: &str, nullable: bool, type_spec: TypeSpec) -> FieldSpec {
    FieldSpec {
        name: name.to_string(),
        nullable,
        type_spec,
        dictionary: None,
    }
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

#[test]
fn decodes_primitive_bool_and_utf8_columns() {
    let fields = vec![
        field(
            "id",
            false,
            TypeSpec::Int {
                bits: 32,
                signed: true,
            },
        ),
        field("score", true, TypeSpec::Float { precision: 2 }),
        field("active", false, TypeSpec::Bool),
        field("name", true, TypeSpec::Utf8),
    ];
    let mut body = BodyBuilder::new();
    // id: all valid, [1, -2, 3]
    body.empty_buffer();
    let mut ints = Vec::new();
    for value in [1i32, -2, 3] {
        ints.extend_from_slice(&value.to_le_bytes());
    }
    body.buffer(&ints);
    // score: rows 0 and 2 valid, [1.5, null, -2.25]
    body.buffer(&[0b0000_0101]);
    let mut floats = Vec::new();
    for value in [1.5f64, 0.0, -2.25] {
        floats.extend_from_slice(&value.to_le_bytes());
    }
    body.buffer(&floats);
    // active: all valid, [true, false, true]
    body.empty_buffer();
    body.buffer(&[0b0000_0101]);
    // name: rows 0 and 2 valid, ["hi", null, "héllo"]
    body.buffer(&[0b0000_0101]);
    let mut offsets = Vec::new();
    for value in [0i32, 2, 2, 8] {
        offsets.extend_from_slice(&value.to_le_bytes());
    }
    body.buffer(&offsets);
    body.buffer(b"hih\xc3\xa9llo");
    let (buffers, bytes) = body.finish();
    let file = build_file(
        &fields,
        3,
        &[(3, 0), (3, 1), (3, 0), (3, 1)],
        &buffers,
        &bytes,
    );
    let value = parse_arrow_ipc(&file).expect("valid arrow file");
    let columns = value["record_batches"][0]["columns"]
        .as_array()
        .expect("columns array");
    assert_eq!(columns.len(), 4);
    assert_eq!(columns[0]["decoded"], true);
    assert_eq!(columns[0]["values"], serde_json::json!([1, -2, 3]));
    assert_eq!(columns[0]["decoded_count"], 3);
    assert_eq!(columns[1]["decoded"], true);
    assert_eq!(columns[1]["values"], serde_json::json!([1.5, null, -2.25]));
    assert_eq!(columns[1]["decoded_null_count"], 1);
    assert_eq!(columns[1]["null_count"], 1);
    assert_eq!(columns[2]["values"], serde_json::json!([true, false, true]));
    assert_eq!(
        columns[3]["values"],
        serde_json::json!(["hi", null, "héllo"])
    );
    assert_eq!(
        value["record_batches"][0]["body_sha256"],
        hex_lower(&Sha256::digest(&bytes))
    );
    // Existing metadata remains intact alongside decoded columns.
    assert_eq!(value["record_batches"][0]["record_batch"]["length"], 3);
    assert_eq!(value["summary"]["total_rows"], 3);
}

#[test]
fn decodes_binary_decimal_temporal_and_large_utf8_columns() {
    let fields = vec![
        field("bin", false, TypeSpec::Binary),
        field("fixed", false, TypeSpec::FixedSizeBinary { byte_width: 3 }),
        field(
            "dec",
            false,
            TypeSpec::Decimal {
                precision: 10,
                scale: 2,
                bit_width: 128,
            },
        ),
        field("ts", false, TypeSpec::Timestamp { unit: 1 }),
        field("dt", false, TypeSpec::Date { unit: 0 }),
        field(
            "tm",
            false,
            TypeSpec::Time {
                unit: 1,
                bit_width: 32,
            },
        ),
        field("large", false, TypeSpec::LargeUtf8),
    ];
    let mut body = BodyBuilder::new();
    // binary: [dead, beef]
    body.empty_buffer();
    let mut offsets = Vec::new();
    for value in [0i32, 2, 4] {
        offsets.extend_from_slice(&value.to_le_bytes());
    }
    body.buffer(&offsets);
    body.buffer(&[0xde, 0xad, 0xbe, 0xef]);
    // fixed-size binary(3)
    body.empty_buffer();
    body.buffer(&[1, 2, 3, 4, 5, 6]);
    // decimal(10, 2) 128-bit
    body.empty_buffer();
    let mut decimals = Vec::new();
    for value in [-12345i128, 500] {
        decimals.extend_from_slice(&value.to_le_bytes());
    }
    body.buffer(&decimals);
    // timestamp millis
    body.empty_buffer();
    let mut timestamps = Vec::new();
    for value in [1000i64, -5] {
        timestamps.extend_from_slice(&value.to_le_bytes());
    }
    body.buffer(&timestamps);
    // date days
    body.empty_buffer();
    let mut dates = Vec::new();
    for value in [19000i32, 19001] {
        dates.extend_from_slice(&value.to_le_bytes());
    }
    body.buffer(&dates);
    // time32 millis
    body.empty_buffer();
    let mut times = Vec::new();
    for value in [123i32, 456] {
        times.extend_from_slice(&value.to_le_bytes());
    }
    body.buffer(&times);
    // large utf8: ["ab", "é"]
    body.empty_buffer();
    let mut large_offsets = Vec::new();
    for value in [0i64, 2, 4] {
        large_offsets.extend_from_slice(&value.to_le_bytes());
    }
    body.buffer(&large_offsets);
    body.buffer(b"ab\xc3\xa9");
    let (buffers, bytes) = body.finish();
    let nodes = vec![(2, 0); fields.len()];
    let file = build_file(&fields, 2, &nodes, &buffers, &bytes);
    let value = parse_arrow_ipc(&file).expect("valid arrow file");
    let columns = value["record_batches"][0]["columns"]
        .as_array()
        .expect("columns array");
    assert_eq!(columns.len(), fields.len());
    assert_eq!(columns[0]["values"], serde_json::json!(["dead", "beef"]));
    assert_eq!(columns[0]["encoding"], "hex");
    assert_eq!(
        columns[1]["values"],
        serde_json::json!(["010203", "040506"])
    );
    assert_eq!(columns[1]["encoding"], "hex");
    assert_eq!(columns[2]["values"], serde_json::json!(["-123.45", "5.00"]));
    assert_eq!(columns[3]["values"], serde_json::json!([1000, -5]));
    assert_eq!(columns[4]["values"], serde_json::json!([19000, 19001]));
    assert_eq!(columns[5]["values"], serde_json::json!([123, 456]));
    assert_eq!(columns[6]["values"], serde_json::json!(["ab", "é"]));
}

#[test]
fn samples_large_batches_and_truncates_long_values() {
    let fields = vec![field(
        "value",
        false,
        TypeSpec::Int {
            bits: 32,
            signed: true,
        },
    )];
    let rows = 1500usize;
    let mut data = Vec::with_capacity(rows * 4);
    for index in 0..rows {
        data.extend_from_slice(&(index as i32).to_le_bytes());
    }
    let mut body = BodyBuilder::new();
    body.empty_buffer();
    body.buffer(&data);
    let (buffers, bytes) = body.finish();
    let file = build_file(&fields, rows as i64, &[(rows as i64, 0)], &buffers, &bytes);
    let value = parse_arrow_ipc(&file).expect("valid arrow file");
    let column = &value["record_batches"][0]["columns"][0];
    assert_eq!(column["decoded"], true);
    assert_eq!(column["length"], 1500);
    assert_eq!(column["decoded_count"], 1024);
    assert_eq!(column["truncated"], true);
    assert_eq!(column["sampled"], true);
    let values = column["values"].as_array().expect("values");
    assert_eq!(values.len(), 1024);
    assert_eq!(values[0], 0);
    assert_eq!(values[1023], 1023);
    assert_eq!(
        value["record_batches"][0]["body_sha256"],
        hex_lower(&Sha256::digest(&bytes))
    );

    let long = vec![b'a'; 300];
    let fields = vec![field("text", false, TypeSpec::Utf8)];
    let mut body = BodyBuilder::new();
    body.empty_buffer();
    let mut offsets = Vec::new();
    offsets.extend_from_slice(&0i32.to_le_bytes());
    offsets.extend_from_slice(&(long.len() as i32).to_le_bytes());
    body.buffer(&offsets);
    body.buffer(&long);
    let (buffers, bytes) = body.finish();
    let file = build_file(&fields, 1, &[(1, 0)], &buffers, &bytes);
    let value = parse_arrow_ipc(&file).expect("valid long string file");
    let column = &value["record_batches"][0]["columns"][0];
    assert_eq!(column["decoded"], true);
    assert_eq!(column["truncated"], true);
    let text = column["values"][0].as_str().expect("string value");
    assert_eq!(text.len(), MAX_DECODED_VALUE_BYTES);
}

#[test]
fn summarizes_dictionary_nested_and_malformed_columns() {
    let fields = vec![
        FieldSpec {
            name: "dict".to_string(),
            nullable: false,
            type_spec: TypeSpec::Int {
                bits: 32,
                signed: true,
            },
            dictionary: Some(5),
        },
        field("iv", false, TypeSpec::Interval { unit: 0 }),
        field(
            "after",
            false,
            TypeSpec::Int {
                bits: 32,
                signed: true,
            },
        ),
    ];
    let mut body = BodyBuilder::new();
    // dictionary indices: validity + data
    body.empty_buffer();
    body.buffer(&[0u8; 8]);
    // interval column: validity + data
    body.empty_buffer();
    body.buffer(&[0u8; 8]);
    // trailing int32 column: [11, 22]
    body.empty_buffer();
    let mut ints = Vec::new();
    for value in [11i32, 22] {
        ints.extend_from_slice(&value.to_le_bytes());
    }
    body.buffer(&ints);
    let (buffers, bytes) = body.finish();
    let file = build_file(&fields, 2, &[(2, 0), (2, 0), (2, 0)], &buffers, &bytes);
    let value = parse_arrow_ipc(&file).expect("valid file with summarized columns");
    let columns = value["record_batches"][0]["columns"]
        .as_array()
        .expect("columns array");
    assert_eq!(columns[0]["decoded"], false);
    assert_eq!(columns[0]["dictionary_id"], 5);
    assert!(
        columns[0]["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("dictionary"))
    );
    assert_eq!(columns[1]["decoded"], false);
    assert!(
        columns[1]["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("unsupported"))
    );
    assert_eq!(columns[2]["decoded"], true);
    assert_eq!(columns[2]["values"], serde_json::json!([11, 22]));
    assert_eq!(
        value["record_batches"][0]["body_sha256"],
        hex_lower(&Sha256::digest(&bytes))
    );

    // Malformed column buffer (too short for two rows) summarizes safely.
    let fields = vec![field(
        "bad",
        false,
        TypeSpec::Int {
            bits: 32,
            signed: true,
        },
    )];
    let mut body = BodyBuilder::new();
    body.empty_buffer();
    body.buffer(&[0u8; 4]);
    let (buffers, bytes) = body.finish();
    let file = build_file(&fields, 2, &[(2, 0)], &buffers, &bytes);
    let value = parse_arrow_ipc(&file).expect("malformed column does not fail file");
    let column = &value["record_batches"][0]["columns"][0];
    assert_eq!(column["decoded"], false);
    assert!(column["error"].as_str().is_some());
    assert_eq!(
        value["record_batches"][0]["body_sha256"],
        hex_lower(&Sha256::digest(&bytes))
    );
}

#[test]
fn decodes_stream_record_batch_columns() {
    let fields = vec![field(
        "value",
        false,
        TypeSpec::Int {
            bits: 32,
            signed: true,
        },
    )];
    let schema_meta = build_message(4, 1, 0, None, 0, &[], &[], &fields);
    let (schema_msg, _) = encapsulate(&schema_meta, &[], true);
    let mut body = Vec::new();
    for value in [7i32, 8, 9] {
        body.extend_from_slice(&value.to_le_bytes());
    }
    let batch_meta = build_message(
        4,
        3,
        body.len() as i64,
        None,
        3,
        &[(3, 0)],
        &[(0, 0), (0, 12)],
        &[],
    );
    let (batch_msg, _) = encapsulate(&batch_meta, &body, true);
    let mut stream = schema_msg;
    stream.extend_from_slice(&batch_msg);
    stream.extend_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF, 0, 0, 0, 0]);
    let value = parse_arrow_ipc(&stream).expect("valid stream");
    assert_eq!(
        value["messages"][1]["columns"][0]["values"],
        serde_json::json!([7, 8, 9])
    );
    assert_eq!(
        value["messages"][1]["body_sha256"],
        hex_lower(&Sha256::digest(&body))
    );
}
