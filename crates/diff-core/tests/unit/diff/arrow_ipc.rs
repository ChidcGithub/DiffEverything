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
    List,
    LargeList,
    ListView,
    LargeListView,
    FixedSizeList {
        list_size: i32,
    },
    Struct,
    Union {
        dense: bool,
        type_ids: Option<Vec<i32>>,
    },
    Map {
        keys_sorted: bool,
    },
    RunEndEncoded,
    BinaryView,
    Utf8View,
    Unsupported,
}

#[derive(Clone)]
struct FieldSpec {
    name: String,
    nullable: bool,
    type_spec: TypeSpec,
    dictionary: Option<i64>,
    children: Vec<FieldSpec>,
}

fn add_type(fb: &mut Fb, spec: &TypeSpec) -> Table {
    match spec {
        TypeSpec::Int { bits, signed } => fb.table(&[Cell::I32(*bits), Cell::Bool(*signed)]),
        TypeSpec::Float { precision } => fb.table(&[Cell::I16(*precision)]),
        TypeSpec::Bool
        | TypeSpec::Utf8
        | TypeSpec::Binary
        | TypeSpec::LargeUtf8
        | TypeSpec::List
        | TypeSpec::LargeList
        | TypeSpec::ListView
        | TypeSpec::LargeListView
        | TypeSpec::Struct
        | TypeSpec::RunEndEncoded
        | TypeSpec::BinaryView
        | TypeSpec::Utf8View
        | TypeSpec::Unsupported => fb.table(&[]),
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
        TypeSpec::FixedSizeList { list_size } => fb.table(&[Cell::I32(*list_size)]),
        TypeSpec::Union { dense, type_ids } => {
            let table = fb.table(&[
                Cell::I16(if *dense { 1 } else { 0 }),
                if type_ids.is_some() {
                    Cell::Offset
                } else {
                    Cell::None
                },
            ]);
            if let Some(ids) = type_ids {
                let mut bytes = Vec::new();
                for id in ids {
                    bytes.extend_from_slice(&id.to_le_bytes());
                }
                let vector = fb.vector_bytes(ids.len(), &bytes);
                fb.set_offset(&table, 1, vector);
            }
            table
        }
        TypeSpec::Map { keys_sorted } => fb.table(&[Cell::Bool(*keys_sorted)]),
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
        TypeSpec::List => 12u8,
        TypeSpec::Struct => 13u8,
        TypeSpec::Union { .. } => 14u8,
        TypeSpec::FixedSizeBinary { .. } => 15u8,
        TypeSpec::FixedSizeList { .. } => 16u8,
        TypeSpec::Map { .. } => 17u8,
        TypeSpec::LargeUtf8 => 20u8,
        TypeSpec::LargeList => 21u8,
        TypeSpec::RunEndEncoded => 22u8,
        TypeSpec::BinaryView => 23u8,
        TypeSpec::Utf8View => 24u8,
        TypeSpec::ListView => 25u8,
        TypeSpec::LargeListView => 26u8,
        TypeSpec::Unsupported => 250u8,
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
        if spec.children.is_empty() {
            Cell::None
        } else {
            Cell::Offset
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
    if !spec.children.is_empty() {
        let (vector_pos, elements) = fb.vector_offsets(spec.children.len());
        fb.set_offset(&field, 5, vector_pos);
        for (child_spec, element) in spec.children.iter().zip(elements) {
            let child = add_field(fb, child_spec);
            fb.set_vector_offset(element, child.pos);
        }
    }
    field
}

fn add_schema_with_endianness(fb: &mut Fb, fields: &[FieldSpec], endianness: i16) -> Table {
    let schema = fb.table(&[Cell::I16(endianness), Cell::Offset, Cell::None, Cell::None]);
    let (vector_pos, elements) = fb.vector_offsets(fields.len());
    fb.set_offset(&schema, 1, vector_pos);
    for (spec, element) in fields.iter().zip(elements) {
        let field = add_field(fb, spec);
        fb.set_vector_offset(element, field.pos);
    }
    schema
}

fn add_record_batch_options(
    fb: &mut Fb,
    length: i64,
    nodes: &[(i64, i64)],
    buffers: &[(i64, i64)],
    compression: Option<(u8, u8)>,
    variadic: Option<&[i64]>,
) -> Table {
    let batch = fb.table(&[
        Cell::I64(length),
        Cell::Offset,
        Cell::Offset,
        if compression.is_some() {
            Cell::Offset
        } else {
            Cell::None
        },
        if variadic.is_some() {
            Cell::Offset
        } else {
            Cell::None
        },
    ]);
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
    if let Some((codec, method)) = compression {
        let compression_table = fb.table(&[Cell::U8(codec), Cell::U8(method)]);
        fb.set_offset(&batch, 3, compression_table.pos);
    }
    if let Some(counts) = variadic {
        let mut bytes = Vec::new();
        for count in counts {
            bytes.extend_from_slice(&count.to_le_bytes());
        }
        let variadic_pos = fb.vector_bytes(counts.len(), &bytes);
        fb.set_offset(&batch, 4, variadic_pos);
    }
    batch
}

#[allow(clippy::too_many_arguments)]
fn build_message_options(
    version: i16,
    header_type: u8,
    body_len: i64,
    dictionary: Option<(i64, bool)>,
    length: i64,
    nodes: &[(i64, i64)],
    buffers: &[(i64, i64)],
    fields: &[FieldSpec],
    compression: Option<(u8, u8)>,
    schema_endianness: i16,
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
            let schema = add_schema_with_endianness(&mut fb, fields, schema_endianness);
            fb.set_offset(&message, 2, schema.pos);
        }
        2 => {
            let (dict_id, is_delta) = dictionary.expect("dictionary id");
            let dict_batch = fb.table(&[Cell::I64(dict_id), Cell::Offset, Cell::Bool(is_delta)]);
            let batch =
                add_record_batch_options(&mut fb, length, nodes, buffers, compression, None);
            fb.set_offset(&dict_batch, 1, batch.pos);
            fb.set_offset(&message, 2, dict_batch.pos);
        }
        3 => {
            let batch =
                add_record_batch_options(&mut fb, length, nodes, buffers, compression, None);
            fb.set_offset(&message, 2, batch.pos);
        }
        _ => {}
    }
    fb.finish()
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
    build_message_options(
        version,
        header_type,
        body_len,
        dictionary,
        length,
        nodes,
        buffers,
        fields,
        None,
        0,
    )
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

fn build_footer_with_endianness(
    version: i16,
    fields: &[FieldSpec],
    dictionaries: &[(i64, i32, i64)],
    batches: &[(i64, i32, i64)],
    endianness: i16,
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
    let schema = add_schema_with_endianness(&mut fb, fields, endianness);
    fb.set_offset(&footer, 1, schema.pos);
    let dict_blocks = add_blocks(&mut fb, dictionaries);
    fb.set_offset(&footer, 2, dict_blocks);
    let record_blocks = add_blocks(&mut fb, batches);
    fb.set_offset(&footer, 3, record_blocks);
    fb.finish()
}

fn build_footer(
    version: i16,
    fields: &[FieldSpec],
    dictionaries: &[(i64, i32, i64)],
    batches: &[(i64, i32, i64)],
) -> Vec<u8> {
    build_footer_with_endianness(version, fields, dictionaries, batches, 0)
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
            children: Vec::new(),
        },
        FieldSpec {
            name: "name".to_string(),
            nullable: true,
            type_spec: TypeSpec::Utf8,
            dictionary: None,
            children: Vec::new(),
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

#[allow(clippy::too_many_arguments)]
fn build_file_with_options(
    fields: &[FieldSpec],
    rows: i64,
    nodes: &[(i64, i64)],
    buffers: &[(i64, i64)],
    body: &[u8],
    compression: Option<(u8, u8)>,
    schema_endianness: i16,
) -> Vec<u8> {
    let meta = build_message_options(
        4,
        3,
        body.len() as i64,
        None,
        rows,
        nodes,
        buffers,
        fields,
        compression,
        schema_endianness,
    );
    let (message, metadata_length) = encapsulate(&meta, body, true);
    let block_offset = 8i64;
    let mut file = b"ARROW1\0\0".to_vec();
    file.extend_from_slice(&message);
    let footer = build_footer_with_endianness(
        4,
        fields,
        &[],
        &[(block_offset, metadata_length as i32, body.len() as i64)],
        schema_endianness,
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
    build_file_with_options(fields, rows, nodes, buffers, body, None, 0)
}

type DictionaryBlockSpec = (i64, bool, i64, Vec<(i64, i64)>, Vec<(i64, i64)>, Vec<u8>);

#[allow(clippy::too_many_arguments)]
fn build_file_with_dictionary_blocks_options(
    fields: &[FieldSpec],
    dictionary_blocks: &[DictionaryBlockSpec],
    rows: i64,
    nodes: &[(i64, i64)],
    buffers: &[(i64, i64)],
    body: &[u8],
    dictionary_compression: Option<(u8, u8)>,
    record_compression: Option<(u8, u8)>,
    schema_endianness: i16,
) -> Vec<u8> {
    let mut file = b"ARROW1\0\0".to_vec();
    let mut dictionary_block_metadata = Vec::new();
    for (id, is_delta, length, block_nodes, block_buffers, block_body) in dictionary_blocks {
        let meta = build_message_options(
            4,
            2,
            block_body.len() as i64,
            Some((*id, *is_delta)),
            *length,
            block_nodes,
            block_buffers,
            &[],
            dictionary_compression,
            schema_endianness,
        );
        let (message, metadata_length) = encapsulate(&meta, block_body, true);
        let offset = file.len() as i64;
        file.extend_from_slice(&message);
        dictionary_block_metadata.push((offset, metadata_length as i32, block_body.len() as i64));
    }
    let meta = build_message_options(
        4,
        3,
        body.len() as i64,
        None,
        rows,
        nodes,
        buffers,
        fields,
        record_compression,
        schema_endianness,
    );
    let (message, metadata_length) = encapsulate(&meta, body, true);
    let block_offset = file.len() as i64;
    file.extend_from_slice(&message);
    let footer = build_footer_with_endianness(
        4,
        fields,
        &dictionary_block_metadata,
        &[(block_offset, metadata_length as i32, body.len() as i64)],
        schema_endianness,
    );
    file.extend_from_slice(&footer);
    file.extend_from_slice(&(footer.len() as u32).to_le_bytes());
    file.extend_from_slice(b"ARROW1");
    file
}

fn build_file_with_dictionary_blocks(
    fields: &[FieldSpec],
    dictionary_blocks: &[DictionaryBlockSpec],
    rows: i64,
    nodes: &[(i64, i64)],
    buffers: &[(i64, i64)],
    body: &[u8],
) -> Vec<u8> {
    build_file_with_dictionary_blocks_options(
        fields,
        dictionary_blocks,
        rows,
        nodes,
        buffers,
        body,
        None,
        None,
        0,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_stream_with_options(
    fields: &[FieldSpec],
    rows: i64,
    nodes: &[(i64, i64)],
    buffers: &[(i64, i64)],
    body: &[u8],
    compression: Option<(u8, u8)>,
    schema_endianness: i16,
) -> Vec<u8> {
    let schema_meta =
        build_message_options(4, 1, 0, None, 0, &[], &[], fields, None, schema_endianness);
    let (schema_msg, _) = encapsulate(&schema_meta, &[], true);
    let mut padded_body = body.to_vec();
    pad8(&mut padded_body);
    let batch_meta = build_message_options(
        4,
        3,
        padded_body.len() as i64,
        None,
        rows,
        nodes,
        buffers,
        fields,
        compression,
        schema_endianness,
    );
    let (batch_msg, _) = encapsulate(&batch_meta, &padded_body, true);
    let mut stream = schema_msg;
    stream.extend_from_slice(&batch_msg);
    stream.extend_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF, 0, 0, 0, 0]);
    stream
}

#[allow(clippy::too_many_arguments)]
fn build_stream_with_dictionary_options(
    fields: &[FieldSpec],
    dictionary_blocks: &[DictionaryBlockSpec],
    rows: i64,
    nodes: &[(i64, i64)],
    buffers: &[(i64, i64)],
    body: &[u8],
    dictionary_compression: Option<(u8, u8)>,
    record_compression: Option<(u8, u8)>,
    schema_endianness: i16,
) -> Vec<u8> {
    let schema_meta =
        build_message_options(4, 1, 0, None, 0, &[], &[], fields, None, schema_endianness);
    let (schema_msg, _) = encapsulate(&schema_meta, &[], true);
    let mut stream = schema_msg;
    for (id, is_delta, length, block_nodes, block_buffers, block_body) in dictionary_blocks {
        let mut padded_block = block_body.clone();
        pad8(&mut padded_block);
        let meta = build_message_options(
            4,
            2,
            padded_block.len() as i64,
            Some((*id, *is_delta)),
            *length,
            block_nodes,
            block_buffers,
            &[],
            dictionary_compression,
            schema_endianness,
        );
        let (message, _) = encapsulate(&meta, &padded_block, true);
        stream.extend_from_slice(&message);
    }
    let mut padded_body = body.to_vec();
    pad8(&mut padded_body);
    let batch_meta = build_message_options(
        4,
        3,
        padded_body.len() as i64,
        None,
        rows,
        nodes,
        buffers,
        fields,
        record_compression,
        schema_endianness,
    );
    let (batch_msg, _) = encapsulate(&batch_meta, &padded_body, true);
    stream.extend_from_slice(&batch_msg);
    stream.extend_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF, 0, 0, 0, 0]);
    stream
}

fn add_record_batch_variadic(
    fb: &mut Fb,
    length: i64,
    nodes: &[(i64, i64)],
    buffers: &[(i64, i64)],
    variadic: Option<&[i64]>,
) -> Table {
    let batch = fb.table(&[
        Cell::I64(length),
        Cell::Offset,
        Cell::Offset,
        Cell::None,
        if variadic.is_some() {
            Cell::Offset
        } else {
            Cell::None
        },
    ]);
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
    if let Some(counts) = variadic {
        let mut bytes = Vec::new();
        for count in counts {
            bytes.extend_from_slice(&count.to_le_bytes());
        }
        let variadic_pos = fb.vector_bytes(counts.len(), &bytes);
        fb.set_offset(&batch, 4, variadic_pos);
    }
    batch
}

fn build_file_with_variadic(
    fields: &[FieldSpec],
    rows: i64,
    nodes: &[(i64, i64)],
    buffers: &[(i64, i64)],
    variadic: &[i64],
    body: &[u8],
) -> Vec<u8> {
    let mut fb = Fb::new();
    let message = fb.table(&[
        Cell::I16(4),
        Cell::U8(3),
        Cell::Offset,
        Cell::I64(body.len() as i64),
        Cell::None,
    ]);
    fb.root(&message);
    let batch = add_record_batch_variadic(&mut fb, rows, nodes, buffers, Some(variadic));
    fb.set_offset(&message, 2, batch.pos);
    let meta = fb.finish();
    let (message_bytes, metadata_length) = encapsulate(&meta, body, true);
    let block_offset = 8i64;
    let mut file = b"ARROW1\0\0".to_vec();
    file.extend_from_slice(&message_bytes);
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

#[derive(Clone, Copy)]
enum TestCompression {
    Lz4Frame,
    Zstd,
}

impl TestCompression {
    fn wire_codec(self) -> u8 {
        match self {
            Self::Lz4Frame => 0,
            Self::Zstd => 1,
        }
    }

    fn compress(self, data: &[u8]) -> Vec<u8> {
        match self {
            Self::Lz4Frame => {
                use std::io::Write;
                let mut encoder = lz4_flex::frame::FrameEncoder::new(Vec::new());
                encoder.write_all(data).expect("lz4 frame encode");
                encoder.finish().expect("lz4 frame finish")
            }
            Self::Zstd => zstd::stream::encode_all(data, 3).expect("zstd encode"),
        }
    }
}

struct BodyBuilder {
    bytes: Vec<u8>,
    buffers: Vec<(i64, i64)>,
    compression: Option<TestCompression>,
}

impl BodyBuilder {
    fn new() -> Self {
        Self {
            bytes: Vec::new(),
            buffers: Vec::new(),
            compression: None,
        }
    }

    fn new_compressed(compression: TestCompression) -> Self {
        Self {
            bytes: Vec::new(),
            buffers: Vec::new(),
            compression: Some(compression),
        }
    }

    fn raw_buffer(&mut self, data: &[u8]) {
        pad8(&mut self.bytes);
        let offset = self.bytes.len() as i64;
        self.bytes.extend_from_slice(data);
        self.buffers.push((offset, data.len() as i64));
    }

    fn buffer(&mut self, data: &[u8]) {
        match self.compression {
            None => self.raw_buffer(data),
            Some(codec) => {
                if data.is_empty() {
                    self.raw_buffer(&[]);
                } else {
                    let compressed = codec.compress(data);
                    let mut stored = Vec::with_capacity(8 + compressed.len());
                    stored.extend_from_slice(&(data.len() as i64).to_le_bytes());
                    stored.extend_from_slice(&compressed);
                    self.raw_buffer(&stored);
                }
            }
        }
    }

    fn uncompressed_buffer(&mut self, data: &[u8]) {
        match self.compression {
            None => self.raw_buffer(data),
            Some(_) => {
                let mut stored = Vec::with_capacity(8 + data.len());
                stored.extend_from_slice(&(-1i64).to_le_bytes());
                stored.extend_from_slice(data);
                self.raw_buffer(&stored);
            }
        }
    }

    fn stored_buffer(&mut self, stored: &[u8]) {
        self.raw_buffer(stored);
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
        children: Vec::new(),
    }
}

fn field_with_children(
    name: &str,
    nullable: bool,
    type_spec: TypeSpec,
    children: Vec<FieldSpec>,
) -> FieldSpec {
    FieldSpec {
        name: name.to_string(),
        nullable,
        type_spec,
        dictionary: None,
        children,
    }
}

fn write_i32_endian(out: &mut Vec<u8>, value: i32, big_endian: bool) {
    if big_endian {
        out.extend_from_slice(&value.to_be_bytes());
    } else {
        out.extend_from_slice(&value.to_le_bytes());
    }
}

fn write_i64_endian(out: &mut Vec<u8>, value: i64, big_endian: bool) {
    if big_endian {
        out.extend_from_slice(&value.to_be_bytes());
    } else {
        out.extend_from_slice(&value.to_le_bytes());
    }
}

fn interval_fields() -> Vec<FieldSpec> {
    vec![
        field("ym", true, TypeSpec::Interval { unit: 0 }),
        field("dt", true, TypeSpec::Interval { unit: 1 }),
        field("mdn", true, TypeSpec::Interval { unit: 2 }),
    ]
}

fn interval_expected_values() -> (Value, Value, Value) {
    (
        serde_json::json!([{"months": 12}, null, {"months": -7}]),
        serde_json::json!([
            {"days": 4, "milliseconds": 1500},
            null,
            {"days": -2, "milliseconds": 250}
        ]),
        serde_json::json!([
            {"months": 1, "days": 2, "nanoseconds": 3_000_000_000i64},
            null,
            {"months": -1, "days": -5, "nanoseconds": -123_456_789i64}
        ]),
    )
}

fn build_interval_body(
    big_endian: bool,
    compression: Option<TestCompression>,
) -> (Vec<(i64, i64)>, Vec<u8>) {
    let mut body = match compression {
        Some(codec) => BodyBuilder::new_compressed(codec),
        None => BodyBuilder::new(),
    };
    let validity = [0b0000_0101u8];
    // YearMonth: [12, null, -7] (row 1 is masked garbage).
    body.buffer(&validity);
    let mut ym = Vec::new();
    for value in [12i32, 999, -7] {
        write_i32_endian(&mut ym, value, big_endian);
    }
    body.buffer(&ym);
    // DayTime: [(4, 1500), null, (-2, 250)].
    body.buffer(&validity);
    let mut dt = Vec::new();
    for (days, milliseconds) in [(4i32, 1500i32), (99, 99), (-2, 250)] {
        write_i32_endian(&mut dt, days, big_endian);
        write_i32_endian(&mut dt, milliseconds, big_endian);
    }
    body.buffer(&dt);
    // MonthDayNano: [(1, 2, 3_000_000_000), null, (-1, -5, -123_456_789)].
    body.buffer(&validity);
    let mut mdn = Vec::new();
    for (months, days, nanoseconds) in [
        (1i32, 2i32, 3_000_000_000i64),
        (99, 99, 99),
        (-1, -5, -123_456_789),
    ] {
        write_i32_endian(&mut mdn, months, big_endian);
        write_i32_endian(&mut mdn, days, big_endian);
        write_i64_endian(&mut mdn, nanoseconds, big_endian);
    }
    body.buffer(&mdn);
    body.finish()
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
            children: Vec::new(),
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
        field("future", false, TypeSpec::Unsupported),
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
    assert_eq!(columns[1]["decoded"], true);
    assert_eq!(columns[1]["type"], "interval");
    assert_eq!(
        columns[1]["values"],
        serde_json::json!([{"months": 0}, {"months": 0}])
    );
    assert_eq!(columns[2]["decoded"], true);
    assert_eq!(columns[2]["values"], serde_json::json!([11, 22]));
    assert_eq!(columns[3]["decoded"], false);
    assert_eq!(columns[3]["type"], "unknown");
    assert_eq!(columns[3]["type_id"], 250);
    assert!(
        columns[3]["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("unsupported"))
    );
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

#[test]
fn decodes_list_and_struct_columns() {
    let fields = vec![
        field_with_children(
            "items",
            true,
            TypeSpec::List,
            vec![field(
                "item",
                true,
                TypeSpec::Int {
                    bits: 32,
                    signed: true,
                },
            )],
        ),
        field_with_children(
            "record",
            true,
            TypeSpec::Struct,
            vec![
                field(
                    "a",
                    false,
                    TypeSpec::Int {
                        bits: 32,
                        signed: true,
                    },
                ),
                field("b", true, TypeSpec::Utf8),
            ],
        ),
    ];
    let mut body = BodyBuilder::new();
    // items: [[10, 20], null]
    body.buffer(&[0b0000_0001]);
    let mut list_offsets = Vec::new();
    for value in [0i32, 2, 2] {
        list_offsets.extend_from_slice(&value.to_le_bytes());
    }
    body.buffer(&list_offsets);
    body.empty_buffer();
    let mut item_values = Vec::new();
    for value in [10i32, 20] {
        item_values.extend_from_slice(&value.to_le_bytes());
    }
    body.buffer(&item_values);
    // record: [{"a": 1, "b": "x"}, null]
    body.buffer(&[0b0000_0001]);
    body.empty_buffer();
    let mut a_values = Vec::new();
    for value in [1i32, 2] {
        a_values.extend_from_slice(&value.to_le_bytes());
    }
    body.buffer(&a_values);
    body.empty_buffer();
    let mut b_offsets = Vec::new();
    for value in [0i32, 1, 2] {
        b_offsets.extend_from_slice(&value.to_le_bytes());
    }
    body.buffer(&b_offsets);
    body.buffer(b"xy");
    let (buffers, bytes) = body.finish();
    let nodes = vec![(2, 1), (2, 0), (2, 1), (2, 0), (2, 0)];
    let file = build_file(&fields, 2, &nodes, &buffers, &bytes);
    let value = parse_arrow_ipc(&file).expect("valid nested arrow file");
    let columns = value["record_batches"][0]["columns"]
        .as_array()
        .expect("columns array");
    assert_eq!(columns.len(), 2);

    assert_eq!(columns[0]["decoded"], true);
    assert_eq!(columns[0]["type"], "list");
    assert_eq!(columns[0]["values"], serde_json::json!([[10, 20], null]));
    assert_eq!(columns[0]["decoded_count"], 2);
    assert_eq!(columns[0]["decoded_null_count"], 1);
    assert_eq!(columns[0]["children"][0]["decoded"], true);
    assert_eq!(
        columns[0]["children"][0]["values"],
        serde_json::json!([10, 20])
    );

    assert_eq!(columns[1]["decoded"], true);
    assert_eq!(columns[1]["type"], "struct");
    assert_eq!(
        columns[1]["values"],
        serde_json::json!([{"a": 1, "b": "x"}, null])
    );
    assert_eq!(columns[1]["decoded_null_count"], 1);
    assert_eq!(
        columns[1]["children"][0]["values"],
        serde_json::json!([1, 2])
    );
    assert_eq!(
        columns[1]["children"][1]["values"],
        serde_json::json!(["x", "y"])
    );
    assert_eq!(value["summary"]["total_rows"], 2);
    assert_eq!(value["summary"]["field_count"], 5);
}

#[test]
fn decodes_dictionary_columns_and_delta_batches() {
    let fields = vec![FieldSpec {
        name: "cat".to_string(),
        nullable: false,
        type_spec: TypeSpec::Utf8,
        dictionary: Some(9),
        children: Vec::new(),
    }];
    let mut first_dict = BodyBuilder::new();
    first_dict.empty_buffer();
    let mut first_offsets = Vec::new();
    for value in [0i32, 3, 7] {
        first_offsets.extend_from_slice(&value.to_le_bytes());
    }
    first_dict.buffer(&first_offsets);
    first_dict.buffer(b"redblue");
    let (first_buffers, first_body) = first_dict.finish();

    let mut delta_dict = BodyBuilder::new();
    delta_dict.empty_buffer();
    let mut delta_offsets = Vec::new();
    for value in [0i32, 5] {
        delta_offsets.extend_from_slice(&value.to_le_bytes());
    }
    delta_dict.buffer(&delta_offsets);
    delta_dict.buffer(b"green");
    let (delta_buffers, delta_body) = delta_dict.finish();

    let mut indexes = BodyBuilder::new();
    indexes.empty_buffer();
    let mut index_bytes = Vec::new();
    for value in [0i32, 1, 2] {
        index_bytes.extend_from_slice(&value.to_le_bytes());
    }
    indexes.buffer(&index_bytes);
    let (index_buffers, index_body) = indexes.finish();

    let dictionary_blocks: Vec<DictionaryBlockSpec> = vec![
        (9, false, 2, vec![(2, 0)], first_buffers, first_body),
        (9, true, 1, vec![(1, 0)], delta_buffers, delta_body),
    ];
    let file = build_file_with_dictionary_blocks(
        &fields,
        &dictionary_blocks,
        3,
        &[(3, 0)],
        &index_buffers,
        &index_body,
    );
    let value = parse_arrow_ipc(&file).expect("valid dictionary file");
    let dictionaries = value["dictionaries"]
        .as_array()
        .expect("dictionaries array");
    assert_eq!(dictionaries.len(), 2);
    assert_eq!(dictionaries[0]["dictionary_decoded"], true);
    assert_eq!(dictionaries[0]["dictionary_length"], 2);
    assert_eq!(
        dictionaries[0]["dictionary_values"],
        serde_json::json!(["red", "blue"])
    );
    assert_eq!(dictionaries[1]["dictionary_decoded"], true);
    assert_eq!(dictionaries[1]["dictionary_is_delta"], true);
    assert_eq!(dictionaries[1]["dictionary_action"], "delta");
    assert_eq!(dictionaries[1]["dictionary_length"], 3);
    assert_eq!(
        dictionaries[1]["dictionary_values"],
        serde_json::json!(["red", "blue", "green"])
    );
    assert_eq!(dictionaries[1]["dictionary_truncated"], false);

    let column = &value["record_batches"][0]["columns"][0];
    assert_eq!(column["decoded"], true);
    assert_eq!(column["type"], "utf8");
    assert_eq!(column["dictionary_id"], 9);
    assert_eq!(column["dictionary_encoded"], true);
    assert_eq!(column["dictionary_length"], 3);
    assert_eq!(
        column["values"],
        serde_json::json!(["red", "blue", "green"])
    );
    assert_eq!(column["decoded_count"], 3);
    assert_eq!(
        value["summary"]["dictionary_ids"],
        serde_json::json!([9, 9])
    );
}

#[test]
fn decodes_stream_dictionary_batches_before_record_batches() {
    let fields = vec![FieldSpec {
        name: "cat".to_string(),
        nullable: false,
        type_spec: TypeSpec::Utf8,
        dictionary: Some(4),
        children: Vec::new(),
    }];
    let schema_meta = build_message(4, 1, 0, None, 0, &[], &[], &fields);
    let (schema_message, _) = encapsulate(&schema_meta, &[], true);

    let mut dict_body = BodyBuilder::new();
    dict_body.empty_buffer();
    let mut dict_offsets = Vec::new();
    for value in [0i32, 8] {
        dict_offsets.extend_from_slice(&value.to_le_bytes());
    }
    dict_body.buffer(&dict_offsets);
    dict_body.buffer(b"redcolor");
    let (dict_buffers, dict_bytes) = dict_body.finish();
    let dict_meta = build_message(
        4,
        2,
        dict_bytes.len() as i64,
        Some((4, false)),
        1,
        &[(1, 0)],
        &dict_buffers,
        &[],
    );
    let (dict_message, _) = encapsulate(&dict_meta, &dict_bytes, true);

    let mut record_body = BodyBuilder::new();
    record_body.empty_buffer();
    let mut indices = Vec::new();
    for value in [0i32, 0] {
        indices.extend_from_slice(&value.to_le_bytes());
    }
    record_body.buffer(&indices);
    let (record_buffers, record_bytes) = record_body.finish();
    let record_meta = build_message(
        4,
        3,
        record_bytes.len() as i64,
        None,
        2,
        &[(2, 0)],
        &record_buffers,
        &[],
    );
    let (record_message, _) = encapsulate(&record_meta, &record_bytes, true);

    let mut stream = schema_message;
    stream.extend_from_slice(&dict_message);
    stream.extend_from_slice(&record_message);
    stream.extend_from_slice(&[0xFF, 0xFF, 0xFF, 0xFF, 0, 0, 0, 0]);
    let value = parse_arrow_ipc(&stream).expect("valid dictionary stream");
    assert_eq!(value["messages"][1]["dictionary_decoded"], true);
    assert_eq!(
        value["messages"][1]["dictionary_values"],
        serde_json::json!(["redcolor"])
    );
    assert_eq!(
        value["messages"][2]["columns"][0]["values"],
        serde_json::json!(["redcolor", "redcolor"])
    );
}

#[test]
fn decodes_fixed_size_list_map_list_view_and_run_end_encoded_columns() {
    let fields = vec![
        field_with_children(
            "fixed",
            false,
            TypeSpec::FixedSizeList { list_size: 2 },
            vec![field(
                "item",
                false,
                TypeSpec::Int {
                    bits: 32,
                    signed: true,
                },
            )],
        ),
        field_with_children(
            "map",
            false,
            TypeSpec::Map { keys_sorted: true },
            vec![field_with_children(
                "entries",
                false,
                TypeSpec::Struct,
                vec![
                    field("key", false, TypeSpec::Utf8),
                    field(
                        "value",
                        true,
                        TypeSpec::Int {
                            bits: 32,
                            signed: true,
                        },
                    ),
                ],
            )],
        ),
        field_with_children(
            "lv",
            true,
            TypeSpec::ListView,
            vec![field(
                "item",
                false,
                TypeSpec::Int {
                    bits: 32,
                    signed: true,
                },
            )],
        ),
        field_with_children(
            "ree",
            false,
            TypeSpec::RunEndEncoded,
            vec![
                field(
                    "run_ends",
                    false,
                    TypeSpec::Int {
                        bits: 32,
                        signed: true,
                    },
                ),
                field(
                    "values",
                    false,
                    TypeSpec::Int {
                        bits: 32,
                        signed: true,
                    },
                ),
            ],
        ),
    ];
    let mut body = BodyBuilder::new();
    // fixed-size list(2): [[1, 2], [3, 4]]
    body.empty_buffer();
    body.empty_buffer();
    let mut fixed_data = Vec::new();
    for value in [1i32, 2, 3, 4] {
        fixed_data.extend_from_slice(&value.to_le_bytes());
    }
    body.buffer(&fixed_data);
    // map: [{"key": "a", "value": 10}, {"key": "b", "value": 20}]
    body.empty_buffer();
    let mut map_offsets = Vec::new();
    for value in [0i32, 1, 2] {
        map_offsets.extend_from_slice(&value.to_le_bytes());
    }
    body.buffer(&map_offsets);
    body.empty_buffer();
    body.empty_buffer();
    let mut key_offsets = Vec::new();
    for value in [0i32, 1, 2] {
        key_offsets.extend_from_slice(&value.to_le_bytes());
    }
    body.buffer(&key_offsets);
    body.buffer(b"ab");
    body.empty_buffer();
    let mut map_values = Vec::new();
    for value in [10i32, 20] {
        map_values.extend_from_slice(&value.to_le_bytes());
    }
    body.buffer(&map_values);
    // list view: [[8, 9], null]
    body.buffer(&[0b0000_0001]);
    let mut lv_offsets = Vec::new();
    for value in [1i32, 0] {
        lv_offsets.extend_from_slice(&value.to_le_bytes());
    }
    body.buffer(&lv_offsets);
    let mut lv_sizes = Vec::new();
    for value in [2i32, 0] {
        lv_sizes.extend_from_slice(&value.to_le_bytes());
    }
    body.buffer(&lv_sizes);
    body.empty_buffer();
    let mut lv_values = Vec::new();
    for value in [7i32, 8, 9] {
        lv_values.extend_from_slice(&value.to_le_bytes());
    }
    body.buffer(&lv_values);
    // run-end encoded: [42, 99]
    body.empty_buffer();
    let mut run_ends = Vec::new();
    for value in [1i32, 2] {
        run_ends.extend_from_slice(&value.to_le_bytes());
    }
    body.buffer(&run_ends);
    body.empty_buffer();
    let mut ree_values = Vec::new();
    for value in [42i32, 99] {
        ree_values.extend_from_slice(&value.to_le_bytes());
    }
    body.buffer(&ree_values);
    let (buffers, bytes) = body.finish();
    let nodes = vec![
        (2, 0),
        (4, 0),
        (2, 0),
        (2, 0),
        (2, 0),
        (2, 0),
        (2, 1),
        (3, 0),
        (2, 0),
        (2, 0),
        (2, 0),
    ];
    let file = build_file(&fields, 2, &nodes, &buffers, &bytes);
    let value = parse_arrow_ipc(&file).expect("valid complex arrow file");
    let columns = value["record_batches"][0]["columns"]
        .as_array()
        .expect("columns array");
    assert_eq!(columns.len(), 4);
    assert_eq!(columns[0]["type"], "fixed_size_list");
    assert_eq!(columns[0]["values"], serde_json::json!([[1, 2], [3, 4]]));
    assert_eq!(columns[1]["type"], "map");
    assert_eq!(
        columns[1]["values"],
        serde_json::json!([
            [{"key": "a", "value": 10}],
            [{"key": "b", "value": 20}]
        ])
    );
    assert_eq!(columns[2]["type"], "list_view");
    assert_eq!(columns[2]["values"], serde_json::json!([[8, 9], null]));
    assert_eq!(columns[2]["decoded_null_count"], 1);
    assert_eq!(columns[3]["type"], "run_end_encoded");
    assert_eq!(columns[3]["values"], serde_json::json!([42, 99]));
    assert_eq!(
        columns[3]["children"][0]["values"],
        serde_json::json!([1, 2])
    );
    assert_eq!(
        columns[3]["children"][1]["values"],
        serde_json::json!([42, 99])
    );
}

#[test]
fn decodes_unions_views_and_large_list_view_columns() {
    let fields = vec![
        field_with_children(
            "sparse",
            false,
            TypeSpec::Union {
                dense: false,
                type_ids: Some(vec![5, 7]),
            },
            vec![
                field(
                    "ints",
                    false,
                    TypeSpec::Int {
                        bits: 32,
                        signed: true,
                    },
                ),
                field("text", true, TypeSpec::Utf8),
            ],
        ),
        field_with_children(
            "dense",
            false,
            TypeSpec::Union {
                dense: true,
                type_ids: None,
            },
            vec![
                field(
                    "ints",
                    false,
                    TypeSpec::Int {
                        bits: 32,
                        signed: true,
                    },
                ),
                field("text", true, TypeSpec::Utf8),
            ],
        ),
        field("inline_view", false, TypeSpec::Utf8View),
    ];
    let mut body = BodyBuilder::new();
    // sparse union: [11, "hi"]
    body.buffer(&[5u8, 7u8]);
    body.empty_buffer();
    let mut sparse_ints = Vec::new();
    for value in [11i32, 0] {
        sparse_ints.extend_from_slice(&value.to_le_bytes());
    }
    body.buffer(&sparse_ints);
    body.empty_buffer();
    let mut sparse_offsets = Vec::new();
    for value in [0i32, 0, 2] {
        sparse_offsets.extend_from_slice(&value.to_le_bytes());
    }
    body.buffer(&sparse_offsets);
    body.buffer(b"hi");
    // dense union: [5, "ok"]
    body.buffer(&[0u8, 1u8]);
    let mut dense_offsets = Vec::new();
    for value in [0i32, 0] {
        dense_offsets.extend_from_slice(&value.to_le_bytes());
    }
    body.buffer(&dense_offsets);
    body.empty_buffer();
    body.buffer(&5i32.to_le_bytes());
    body.empty_buffer();
    let mut dense_text_offsets = Vec::new();
    for value in [0i32, 2] {
        dense_text_offsets.extend_from_slice(&value.to_le_bytes());
    }
    body.buffer(&dense_text_offsets);
    body.buffer(b"ok");
    // inline utf8 view: ["abc", "hello"]
    body.empty_buffer();
    let mut views = Vec::new();
    for text in ["abc", "hello"] {
        let mut view = [0u8; 16];
        view[..4].copy_from_slice(&(text.len() as i32).to_le_bytes());
        view[4..4 + text.len()].copy_from_slice(text.as_bytes());
        views.extend_from_slice(&view);
    }
    body.buffer(&views);
    let (buffers, bytes) = body.finish();
    let nodes = vec![(2, 0), (2, 0), (2, 0), (2, 0), (1, 0), (1, 0), (2, 0)];
    let file = build_file(&fields, 2, &nodes, &buffers, &bytes);
    let value = parse_arrow_ipc(&file).expect("valid union and view arrow file");
    let columns = value["record_batches"][0]["columns"]
        .as_array()
        .expect("columns array");
    assert_eq!(columns.len(), 3);
    assert_eq!(columns[0]["type"], "union");
    assert_eq!(columns[0]["values"], serde_json::json!([11, "hi"]));
    assert_eq!(columns[1]["type"], "union");
    assert_eq!(columns[1]["values"], serde_json::json!([5, "ok"]));
    assert_eq!(columns[2]["type"], "utf8_view");
    assert_eq!(columns[2]["values"], serde_json::json!(["abc", "hello"]));
    assert_eq!(columns[2]["variadic_buffer_count"], 0);

    // Variadic BinaryView and 64-bit LargeListView.
    let fields = vec![
        field("bin_view", false, TypeSpec::BinaryView),
        field_with_children(
            "llv",
            false,
            TypeSpec::LargeListView,
            vec![field(
                "item",
                false,
                TypeSpec::Int {
                    bits: 32,
                    signed: true,
                },
            )],
        ),
    ];
    let mut body = BodyBuilder::new();
    body.empty_buffer();
    let mut view = [0u8; 16];
    view[..4].copy_from_slice(&13i32.to_le_bytes());
    view[4..8].copy_from_slice(b"hell");
    view[8..12].copy_from_slice(&0i32.to_le_bytes());
    view[12..16].copy_from_slice(&0i32.to_le_bytes());
    body.buffer(&view);
    body.buffer(b"hello world!!");
    body.empty_buffer();
    body.buffer(&0i64.to_le_bytes());
    body.buffer(&1i64.to_le_bytes());
    body.empty_buffer();
    body.buffer(&5i32.to_le_bytes());
    let (buffers, bytes) = body.finish();
    let nodes = vec![(1, 0), (1, 0), (1, 0)];
    let file = build_file_with_variadic(&fields, 1, &nodes, &buffers, &[1], &bytes);
    let value = parse_arrow_ipc(&file).expect("valid variadic view arrow file");
    let columns = value["record_batches"][0]["columns"]
        .as_array()
        .expect("columns array");
    assert_eq!(columns[0]["type"], "binary_view");
    assert_eq!(columns[0]["encoding"], "hex");
    assert_eq!(
        columns[0]["values"],
        serde_json::json!([hex_lower(b"hello world!!")])
    );
    assert_eq!(columns[0]["variadic_buffer_count"], 1);
    assert_eq!(columns[1]["type"], "large_list_view");
    assert_eq!(columns[1]["values"], serde_json::json!([[5]]));
}

#[test]
fn marks_nested_truncation_and_summarizes_malformed_offsets() {
    let item_type = || {
        field(
            "item",
            false,
            TypeSpec::Int {
                bits: 32,
                signed: true,
            },
        )
    };
    let fields = vec![field_with_children(
        "items",
        false,
        TypeSpec::LargeList,
        vec![item_type()],
    )];
    let rows = 1500usize;
    let mut offsets = Vec::with_capacity((rows + 1) * 8);
    for index in 0..=rows {
        offsets.extend_from_slice(&(index as i64).to_le_bytes());
    }
    let mut child_data = Vec::with_capacity(rows * 4);
    for index in 0..rows {
        child_data.extend_from_slice(&(index as i32).to_le_bytes());
    }
    let mut body = BodyBuilder::new();
    body.empty_buffer();
    body.buffer(&offsets);
    body.empty_buffer();
    body.buffer(&child_data);
    let (buffers, bytes) = body.finish();
    let nodes = vec![(rows as i64, 0), (rows as i64, 0)];
    let file = build_file(&fields, rows as i64, &nodes, &buffers, &bytes);
    let value = parse_arrow_ipc(&file).expect("valid sampled list file");
    let column = &value["record_batches"][0]["columns"][0];
    assert_eq!(column["decoded"], true);
    assert_eq!(column["length"], 1500);
    assert_eq!(column["decoded_count"], 1024);
    assert_eq!(column["sampled"], true);
    assert_eq!(column["truncated"], true);
    let values = column["values"].as_array().expect("values");
    assert_eq!(values.len(), 1024);
    assert_eq!(values[0], serde_json::json!([0]));
    assert_eq!(values[1023], serde_json::json!([1023]));
    assert_eq!(column["children"][0]["decoded_count"], 1500);

    // Long child string is capped and marks both child and parent truncated.
    let long = vec![b'a'; 300];
    let fields = vec![field_with_children(
        "texts",
        false,
        TypeSpec::List,
        vec![field("item", false, TypeSpec::Utf8)],
    )];
    let mut body = BodyBuilder::new();
    body.empty_buffer();
    let mut offsets = Vec::new();
    for value in [0i32, 1] {
        offsets.extend_from_slice(&value.to_le_bytes());
    }
    body.buffer(&offsets);
    body.empty_buffer();
    let mut child_offsets = Vec::new();
    for value in [0i32, 300] {
        child_offsets.extend_from_slice(&value.to_le_bytes());
    }
    body.buffer(&child_offsets);
    body.buffer(&long);
    let (buffers, bytes) = body.finish();
    let nodes = vec![(1, 0), (1, 0)];
    let file = build_file(&fields, 1, &nodes, &buffers, &bytes);
    let value = parse_arrow_ipc(&file).expect("valid long nested text file");
    let column = &value["record_batches"][0]["columns"][0];
    assert_eq!(column["decoded"], true);
    assert_eq!(column["truncated"], true);
    assert_eq!(column["children"][0]["truncated"], true);
    let text = column["values"][0][0].as_str().expect("nested string");
    assert_eq!(text.len(), MAX_DECODED_VALUE_BYTES);

    // Malformed list offsets (end past child length) summarize without panic.
    let fields = vec![field_with_children(
        "bad",
        false,
        TypeSpec::List,
        vec![item_type()],
    )];
    let mut body = BodyBuilder::new();
    body.empty_buffer();
    let mut offsets = Vec::new();
    for value in [0i32, 3] {
        offsets.extend_from_slice(&value.to_le_bytes());
    }
    body.buffer(&offsets);
    body.empty_buffer();
    let mut child_data = Vec::new();
    for value in [1i32, 2] {
        child_data.extend_from_slice(&value.to_le_bytes());
    }
    body.buffer(&child_data);
    let (buffers, bytes) = body.finish();
    let nodes = vec![(1, 0), (2, 0)];
    let file = build_file(&fields, 1, &nodes, &buffers, &bytes);
    let value = parse_arrow_ipc(&file).expect("malformed nested column is summarized");
    let column = &value["record_batches"][0]["columns"][0];
    assert_eq!(column["decoded"], false);
    assert!(column["error"].is_string());
    assert!(
        column["reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("decoding failed"))
    );

    // Truncated list offsets buffer also summarizes safely.
    let mut body = BodyBuilder::new();
    body.empty_buffer();
    body.buffer(&0i32.to_le_bytes());
    body.empty_buffer();
    body.empty_buffer();
    let (buffers, bytes) = body.finish();
    let nodes = vec![(1, 0), (0, 0)];
    let file = build_file(&fields, 1, &nodes, &buffers, &bytes);
    let value = parse_arrow_ipc(&file).expect("truncated nested offsets are summarized");
    let column = &value["record_batches"][0]["columns"][0];
    assert_eq!(column["decoded"], false);
    assert!(
        column["error"]
            .as_str()
            .is_some_and(|error| error.contains("offsets buffer is truncated"))
    );
}

#[test]
fn truncates_large_dictionary_payloads() {
    let fields = vec![FieldSpec {
        name: "dict".to_string(),
        nullable: false,
        type_spec: TypeSpec::Int {
            bits: 32,
            signed: true,
        },
        dictionary: Some(3),
        children: Vec::new(),
    }];
    let dictionary_rows = MAX_DECODED_DICTIONARY_VALUES + 4;
    let mut dict_body = BodyBuilder::new();
    dict_body.empty_buffer();
    let mut dict_values = Vec::with_capacity(dictionary_rows * 4);
    for index in 0..dictionary_rows {
        dict_values.extend_from_slice(&(index as i32).to_le_bytes());
    }
    dict_body.buffer(&dict_values);
    let (dict_buffers, dict_bytes) = dict_body.finish();
    let dictionary_blocks: Vec<DictionaryBlockSpec> = vec![(
        3,
        false,
        dictionary_rows as i64,
        vec![(dictionary_rows as i64, 0)],
        dict_buffers,
        dict_bytes,
    )];
    let mut record_body = BodyBuilder::new();
    record_body.empty_buffer();
    record_body.buffer(&0i32.to_le_bytes());
    let (record_buffers, record_bytes) = record_body.finish();
    let file = build_file_with_dictionary_blocks(
        &fields,
        &dictionary_blocks,
        1,
        &[(1, 0)],
        &record_buffers,
        &record_bytes,
    );
    let value = parse_arrow_ipc(&file).expect("valid bounded dictionary file");
    let dictionary = &value["dictionaries"][0];
    assert_eq!(dictionary["dictionary_decoded"], true);
    assert_eq!(dictionary["dictionary_length"], dictionary_rows as u64);
    assert_eq!(
        dictionary["dictionary_decoded_count"],
        MAX_DECODED_DICTIONARY_VALUES as u64
    );
    assert_eq!(dictionary["dictionary_truncated"], true);
    assert_eq!(
        dictionary["dictionary_values"]
            .as_array()
            .expect("dictionary values")
            .len(),
        MAX_DECODED_DICTIONARY_VALUES
    );
    let column = &value["record_batches"][0]["columns"][0];
    assert_eq!(column["decoded"], true);
    assert_eq!(column["dictionary_id"], 3);
    assert_eq!(column["dictionary_truncated"], true);
    assert_eq!(column["values"], serde_json::json!([0]));
}

#[test]
fn accepts_forward_shared_vtable_with_negative_soffset() {
    // FlatBuffers deduplicates identical vtables and may place the shared copy
    // after the table, which encodes as a negative soffset (pyarrow emits this
    // for multi-column and nested schemas).
    let mut buf = Vec::new();
    buf.extend_from_slice(&4u32.to_le_bytes()); // root table at offset 4
    buf.extend_from_slice(&(-16i32).to_le_bytes()); // table at 4 -> vtable at 20
    buf.extend_from_slice(&[0u8; 12]); // table slots 8..20
    buf.extend_from_slice(&8u16.to_le_bytes()); // vtable length
    buf.extend_from_slice(&20u16.to_le_bytes()); // table object length
    buf.extend_from_slice(&0u16.to_le_bytes()); // field 0 absent
    buf.extend_from_slice(&4u16.to_le_bytes()); // field 1 at table + 4

    let fb = super::Fb { data: &buf };
    let root = fb.root().expect("negative vtable soffset must be accepted");
    assert_eq!(root, 4);
    assert_eq!(fb.field(root, 0).expect("field 0"), None);
    assert_eq!(fb.field(root, 1).expect("field 1"), Some(8));

    let mut out_of_bounds = buf.clone();
    out_of_bounds[4..8].copy_from_slice(&i32::MIN.to_le_bytes());
    let bad = super::Fb {
        data: &out_of_bounds,
    };
    assert!(bad.root().is_err());
}

#[test]
fn decodes_compressed_primitive_columns_in_files_and_streams() {
    let fields = vec![
        field(
            "id",
            false,
            TypeSpec::Int {
                bits: 32,
                signed: true,
            },
        ),
        field("name", true, TypeSpec::Utf8),
    ];
    let nodes = [(3i64, 0i64), (3, 1)];
    let expected_id = serde_json::json!([1, -2, 3]);
    let expected_name = serde_json::json!(["hi", null, "héllo"]);
    for (compression, codec_name) in [
        (TestCompression::Lz4Frame, "lz4_frame"),
        (TestCompression::Zstd, "zstd"),
    ] {
        let mut body_builder = BodyBuilder::new_compressed(compression);
        // id: all valid [1, -2, 3]
        body_builder.empty_buffer();
        let mut ints = Vec::new();
        for value in [1i32, -2, 3] {
            ints.extend_from_slice(&value.to_le_bytes());
        }
        body_builder.buffer(&ints);
        // name: rows 0 and 2 valid, ["hi", null, "héllo"]
        body_builder.buffer(&[0b0000_0101]);
        let mut offsets = Vec::new();
        for value in [0i32, 2, 2, 8] {
            offsets.extend_from_slice(&value.to_le_bytes());
        }
        body_builder.buffer(&offsets);
        if matches!(compression, TestCompression::Lz4Frame) {
            // Exercise the -1 "stored uncompressed" per-buffer fallback too.
            body_builder.uncompressed_buffer(b"hih\xc3\xa9llo");
        } else {
            body_builder.buffer(b"hih\xc3\xa9llo");
        }
        let (buffers, bytes) = body_builder.finish();
        let file = build_file_with_options(
            &fields,
            3,
            &nodes,
            &buffers,
            &bytes,
            Some((compression.wire_codec(), 0)),
            0,
        );
        let value = parse_arrow_ipc(&file).expect("valid compressed arrow file");
        let batch = &value["record_batches"][0];
        assert_eq!(batch["record_batch"]["compression"]["codec"], codec_name);
        assert_eq!(batch["record_batch"]["compression"]["method"], "buffer");
        let columns = batch["columns"].as_array().expect("columns array");
        assert_eq!(columns.len(), 2);
        assert_eq!(columns[0]["decoded"], true);
        assert_eq!(columns[0]["values"], expected_id);
        assert_eq!(columns[1]["decoded"], true);
        assert_eq!(columns[1]["values"], expected_name);
        assert_eq!(batch["body_sha256"], hex_lower(&Sha256::digest(&bytes)));

        let stream = build_stream_with_options(
            &fields,
            3,
            &nodes,
            &buffers,
            &bytes,
            Some((compression.wire_codec(), 0)),
            0,
        );
        let value = parse_arrow_ipc(&stream).expect("valid compressed arrow stream");
        let message = &value["messages"][1];
        assert_eq!(message["record_batch"]["compression"]["codec"], codec_name);
        let columns = message["columns"].as_array().expect("columns array");
        assert_eq!(columns[0]["decoded"], true);
        assert_eq!(columns[0]["values"], expected_id);
        assert_eq!(columns[1]["decoded"], true);
        assert_eq!(columns[1]["values"], expected_name);
    }
}

#[test]
fn decodes_compressed_nested_and_dictionary_batches() {
    let list_fields = vec![field_with_children(
        "items",
        true,
        TypeSpec::List,
        vec![field(
            "item",
            true,
            TypeSpec::Int {
                bits: 32,
                signed: true,
            },
        )],
    )];
    let list_nodes = [(2i64, 1i64), (2, 0)];
    for (compression, codec_name) in [
        (TestCompression::Lz4Frame, "lz4_frame"),
        (TestCompression::Zstd, "zstd"),
    ] {
        let mut body_builder = BodyBuilder::new_compressed(compression);
        // items: [[10, 20], null]
        body_builder.buffer(&[0b0000_0001]);
        let mut list_offsets = Vec::new();
        for value in [0i32, 2, 2] {
            list_offsets.extend_from_slice(&value.to_le_bytes());
        }
        body_builder.buffer(&list_offsets);
        body_builder.empty_buffer();
        let mut item_values = Vec::new();
        for value in [10i32, 20] {
            item_values.extend_from_slice(&value.to_le_bytes());
        }
        body_builder.buffer(&item_values);
        let (buffers, bytes) = body_builder.finish();
        let file = build_file_with_options(
            &list_fields,
            2,
            &list_nodes,
            &buffers,
            &bytes,
            Some((compression.wire_codec(), 0)),
            0,
        );
        let value = parse_arrow_ipc(&file).expect("valid compressed nested file");
        let batch = &value["record_batches"][0];
        assert_eq!(batch["record_batch"]["compression"]["codec"], codec_name);
        let column = &batch["columns"][0];
        assert_eq!(column["decoded"], true);
        assert_eq!(column["values"], serde_json::json!([[10, 20], null]));
        assert_eq!(column["children"][0]["values"], serde_json::json!([10, 20]));
    }

    let dict_fields = vec![FieldSpec {
        name: "cat".to_string(),
        nullable: false,
        type_spec: TypeSpec::Utf8,
        dictionary: Some(9),
        children: Vec::new(),
    }];
    for (compression, codec_name) in [
        (TestCompression::Lz4Frame, "lz4_frame"),
        (TestCompression::Zstd, "zstd"),
    ] {
        let mut dict_builder = BodyBuilder::new_compressed(compression);
        dict_builder.empty_buffer();
        let mut dict_offsets = Vec::new();
        for value in [0i32, 3, 7] {
            dict_offsets.extend_from_slice(&value.to_le_bytes());
        }
        dict_builder.buffer(&dict_offsets);
        dict_builder.buffer(b"redblue");
        let (dict_buffers, dict_body) = dict_builder.finish();

        let mut index_builder = BodyBuilder::new_compressed(compression);
        index_builder.empty_buffer();
        let mut indices = Vec::new();
        for value in [0i32, 1, 0] {
            indices.extend_from_slice(&value.to_le_bytes());
        }
        index_builder.buffer(&indices);
        let (index_buffers, index_body) = index_builder.finish();
        let dictionary_blocks: Vec<DictionaryBlockSpec> =
            vec![(9, false, 2, vec![(2, 0)], dict_buffers, dict_body)];

        let file = build_file_with_dictionary_blocks_options(
            &dict_fields,
            &dictionary_blocks,
            3,
            &[(3, 0)],
            &index_buffers,
            &index_body,
            Some((compression.wire_codec(), 0)),
            Some((compression.wire_codec(), 0)),
            0,
        );
        let value = parse_arrow_ipc(&file).expect("valid compressed dictionary file");
        assert_eq!(value["dictionaries"][0]["dictionary_decoded"], true);
        assert_eq!(
            value["dictionaries"][0]["dictionary_values"],
            serde_json::json!(["red", "blue"])
        );
        assert_eq!(
            value["record_batches"][0]["record_batch"]["compression"]["codec"],
            codec_name
        );
        assert_eq!(
            value["record_batches"][0]["columns"][0]["values"],
            serde_json::json!(["red", "blue", "red"])
        );

        let stream = build_stream_with_dictionary_options(
            &dict_fields,
            &dictionary_blocks,
            3,
            &[(3, 0)],
            &index_buffers,
            &index_body,
            Some((compression.wire_codec(), 0)),
            Some((compression.wire_codec(), 0)),
            0,
        );
        let value = parse_arrow_ipc(&stream).expect("valid compressed dictionary stream");
        assert_eq!(value["messages"][1]["dictionary_decoded"], true);
        assert_eq!(
            value["messages"][1]["dictionary_values"],
            serde_json::json!(["red", "blue"])
        );
        assert_eq!(
            value["messages"][2]["columns"][0]["values"],
            serde_json::json!(["red", "blue", "red"])
        );
    }
}

#[test]
fn decodes_compressed_buffers_shared_between_columns() {
    let fields = vec![
        field(
            "a",
            false,
            TypeSpec::Int {
                bits: 32,
                signed: true,
            },
        ),
        field(
            "b",
            false,
            TypeSpec::Int {
                bits: 32,
                signed: true,
            },
        ),
    ];
    let compression = TestCompression::Zstd;
    let mut stored = Vec::new();
    stored.extend_from_slice(&4i64.to_le_bytes());
    stored.extend_from_slice(&compression.compress(&7i32.to_le_bytes()));
    let shared_len = stored.len() as i64;
    // Both columns share the same validity and data buffer descriptors.
    let buffers: Vec<(i64, i64)> = vec![(0, 0), (0, shared_len), (0, 0), (0, shared_len)];
    let file = build_file_with_options(
        &fields,
        1,
        &[(1, 0), (1, 0)],
        &buffers,
        &stored,
        Some((compression.wire_codec(), 0)),
        0,
    );
    let value = parse_arrow_ipc(&file).expect("valid shared compressed buffer file");
    let columns = value["record_batches"][0]["columns"]
        .as_array()
        .expect("columns array");
    assert_eq!(columns[0]["decoded"], true);
    assert_eq!(columns[0]["values"], serde_json::json!([7]));
    assert_eq!(columns[1]["decoded"], true);
    assert_eq!(columns[1]["values"], serde_json::json!([7]));
}

#[test]
fn summarizes_malformed_and_oversized_compressed_buffers() {
    let compression = TestCompression::Zstd;
    let fields = vec![
        field(
            "oversized",
            false,
            TypeSpec::Int {
                bits: 32,
                signed: true,
            },
        ),
        field(
            "over_limit",
            false,
            TypeSpec::Int {
                bits: 32,
                signed: true,
            },
        ),
        field(
            "mismatch",
            false,
            TypeSpec::Int {
                bits: 32,
                signed: true,
            },
        ),
        field(
            "short",
            false,
            TypeSpec::Int {
                bits: 32,
                signed: true,
            },
        ),
        field(
            "negative",
            false,
            TypeSpec::Int {
                bits: 32,
                signed: true,
            },
        ),
        field(
            "garbage",
            false,
            TypeSpec::Int {
                bits: 32,
                signed: true,
            },
        ),
        field(
            "good",
            false,
            TypeSpec::Int {
                bits: 32,
                signed: true,
            },
        ),
    ];
    let mut body = BodyBuilder::new_compressed(compression);
    let mut oversized = Vec::new();
    oversized.extend_from_slice(&i64::MAX.to_le_bytes());
    body.empty_buffer();
    body.stored_buffer(&oversized);

    let mut over_limit = Vec::new();
    over_limit.extend_from_slice(&((MAX_DECOMPRESSED_BUFFER_BYTES as i64) + 1).to_le_bytes());
    body.empty_buffer();
    body.stored_buffer(&over_limit);

    let mut mismatch = Vec::new();
    mismatch.extend_from_slice(&8i64.to_le_bytes());
    mismatch.extend_from_slice(&compression.compress(&1i32.to_le_bytes()));
    body.empty_buffer();
    body.stored_buffer(&mismatch);

    body.empty_buffer();
    body.stored_buffer(&[0u8; 4]);

    let mut negative = Vec::new();
    negative.extend_from_slice(&(-2i64).to_le_bytes());
    negative.push(0);
    body.empty_buffer();
    body.stored_buffer(&negative);

    let mut garbage = Vec::new();
    garbage.extend_from_slice(&4i64.to_le_bytes());
    garbage.extend_from_slice(b"not a zstd frame");
    body.empty_buffer();
    body.stored_buffer(&garbage);

    body.empty_buffer();
    body.buffer(&42i32.to_le_bytes());
    let (buffers, bytes) = body.finish();
    let file = build_file_with_options(
        &fields,
        1,
        &[(1i64, 0i64); 7],
        &buffers,
        &bytes,
        Some((compression.wire_codec(), 0)),
        0,
    );
    let value = parse_arrow_ipc(&file).expect("malformed compressed columns are summarized");
    let columns = value["record_batches"][0]["columns"]
        .as_array()
        .expect("columns array");
    for (index, column) in columns.iter().take(6).enumerate() {
        assert_eq!(column["decoded"], false, "column {index}");
        assert!(
            column["error"]
                .as_str()
                .is_some_and(|error| error.contains("compressed buffer decompression failed")),
            "column {index}: {:?}",
            column["error"]
        );
        assert!(
            column["reason"]
                .as_str()
                .is_some_and(|reason| reason.contains("decoding failed")),
            "column {index}: {:?}",
            column["reason"]
        );
    }
    assert_eq!(columns[6]["decoded"], true);
    assert_eq!(columns[6]["values"], serde_json::json!([42]));
    assert_eq!(
        value["record_batches"][0]["body_sha256"],
        hex_lower(&Sha256::digest(&bytes))
    );

    // A malformed compressed dictionary payload is reported without failing the file.
    let dict_fields = vec![FieldSpec {
        name: "cat".to_string(),
        nullable: false,
        type_spec: TypeSpec::Int {
            bits: 32,
            signed: true,
        },
        dictionary: Some(11),
        children: Vec::new(),
    }];
    let mut bad_dict_body = BodyBuilder::new_compressed(compression);
    bad_dict_body.empty_buffer();
    let mut bad_dictionary = Vec::new();
    bad_dictionary.extend_from_slice(&4i64.to_le_bytes());
    bad_dictionary.extend_from_slice(b"broken dictionary");
    bad_dict_body.stored_buffer(&bad_dictionary);
    let (bad_dict_buffers, bad_dict_bytes) = bad_dict_body.finish();
    let mut index_body = BodyBuilder::new_compressed(compression);
    index_body.empty_buffer();
    index_body.buffer(&0i32.to_le_bytes());
    let (index_buffers, index_bytes) = index_body.finish();
    let dictionary_blocks: Vec<DictionaryBlockSpec> =
        vec![(11, false, 1, vec![(1, 0)], bad_dict_buffers, bad_dict_bytes)];
    let file = build_file_with_dictionary_blocks_options(
        &dict_fields,
        &dictionary_blocks,
        1,
        &[(1, 0)],
        &index_buffers,
        &index_bytes,
        Some((compression.wire_codec(), 0)),
        Some((compression.wire_codec(), 0)),
        0,
    );
    let value = parse_arrow_ipc(&file).expect("malformed compressed dictionary is summarized");
    assert_eq!(value["dictionaries"][0]["dictionary_decoded"], false);
    assert!(
        value["dictionaries"][0]["dictionary_reason"]
            .as_str()
            .is_some_and(|reason| reason.contains("compressed buffer decompression failed")),
        "dictionary_reason: {:?}",
        value["dictionaries"][0]["dictionary_reason"]
    );
}

#[test]
fn decodes_interval_columns_with_validity_and_endianness() {
    let fields = interval_fields();
    let nodes = [(3i64, 1i64); 3];
    let (expected_ym, expected_dt, expected_mdn) = interval_expected_values();

    let (buffers, bytes) = build_interval_body(false, None);
    let file = build_file_with_options(&fields, 3, &nodes, &buffers, &bytes, None, 0);
    let value = parse_arrow_ipc(&file).expect("valid little-endian interval file");
    assert_eq!(value["schema"]["endianness"], "little");
    let columns = value["record_batches"][0]["columns"]
        .as_array()
        .expect("columns array");
    assert_eq!(columns.len(), 3);
    assert_eq!(columns[0]["decoded"], true);
    assert_eq!(columns[0]["type"], "interval");
    assert_eq!(columns[0]["type_id"], 11);
    assert_eq!(columns[0]["values"], expected_ym);
    assert_eq!(columns[0]["decoded_null_count"], 1);
    assert_eq!(columns[0]["null_count"], 1);
    assert_eq!(columns[0]["validity_present"], true);
    assert_eq!(columns[0]["decoded_count"], 3);
    assert_eq!(columns[1]["values"], expected_dt);
    assert_eq!(columns[1]["decoded_null_count"], 1);
    assert_eq!(columns[1]["decoded_count"], 3);
    assert_eq!(columns[2]["values"], expected_mdn);
    assert_eq!(columns[2]["decoded_null_count"], 1);
    assert_eq!(columns[2]["decoded_count"], 3);

    let (buffers, bytes) = build_interval_body(true, None);
    let file = build_file_with_options(&fields, 3, &nodes, &buffers, &bytes, None, 1);
    let value = parse_arrow_ipc(&file).expect("valid big-endian interval file");
    assert_eq!(value["schema"]["endianness"], "big");
    let columns = value["record_batches"][0]["columns"]
        .as_array()
        .expect("columns array");
    assert_eq!(columns[0]["values"], expected_ym);
    assert_eq!(columns[1]["values"], expected_dt);
    assert_eq!(columns[2]["values"], expected_mdn);

    for (compression, codec_name) in [
        (TestCompression::Lz4Frame, "lz4_frame"),
        (TestCompression::Zstd, "zstd"),
    ] {
        let (buffers, bytes) = build_interval_body(true, Some(compression));
        let file = build_file_with_options(
            &fields,
            3,
            &nodes,
            &buffers,
            &bytes,
            Some((compression.wire_codec(), 0)),
            1,
        );
        let value = parse_arrow_ipc(&file).expect("valid compressed big-endian interval file");
        assert_eq!(value["schema"]["endianness"], "big");
        assert_eq!(
            value["record_batches"][0]["record_batch"]["compression"]["codec"],
            codec_name
        );
        let columns = value["record_batches"][0]["columns"]
            .as_array()
            .expect("columns array");
        assert_eq!(columns[0]["values"], expected_ym);
        assert_eq!(columns[1]["values"], expected_dt);
        assert_eq!(columns[2]["values"], expected_mdn);
    }
}

#[test]
fn samples_interval_columns_and_rejects_unknown_interval_units() {
    let rows = MAX_DECODED_ROWS_PER_BATCH + 76;
    let fields = vec![field("months", false, TypeSpec::Interval { unit: 0 })];
    let mut body = BodyBuilder::new();
    body.empty_buffer();
    let mut data = Vec::with_capacity(rows * 4);
    for index in 0..rows {
        data.extend_from_slice(&(index as i32).to_le_bytes());
    }
    body.buffer(&data);
    let (buffers, bytes) = body.finish();
    let file = build_file(&fields, rows as i64, &[(rows as i64, 0)], &buffers, &bytes);
    let value = parse_arrow_ipc(&file).expect("valid sampled interval file");
    let column = &value["record_batches"][0]["columns"][0];
    assert_eq!(column["decoded"], true);
    assert_eq!(column["length"], rows as u64);
    assert_eq!(column["decoded_count"], MAX_DECODED_ROWS_PER_BATCH as u64);
    assert_eq!(column["sampled"], true);
    assert_eq!(column["truncated"], true);
    let values = column["values"].as_array().expect("values array");
    assert_eq!(values.len(), MAX_DECODED_ROWS_PER_BATCH);
    assert_eq!(values[0], serde_json::json!({"months": 0}));
    assert_eq!(
        values[MAX_DECODED_ROWS_PER_BATCH - 1],
        serde_json::json!({"months": (MAX_DECODED_ROWS_PER_BATCH - 1) as i32})
    );

    let fields = vec![field("bad", false, TypeSpec::Interval { unit: 9 })];
    let mut body = BodyBuilder::new();
    body.empty_buffer();
    body.buffer(&[0u8; 4]);
    let (buffers, bytes) = body.finish();
    let file = build_file(&fields, 1, &[(1, 0)], &buffers, &bytes);
    let value = parse_arrow_ipc(&file).expect("unknown interval unit is summarized");
    let column = &value["record_batches"][0]["columns"][0];
    assert_eq!(column["decoded"], false);
    assert!(
        column["error"]
            .as_str()
            .is_some_and(|error| error.contains("unsupported interval unit")),
        "error: {:?}",
        column["error"]
    );
}
