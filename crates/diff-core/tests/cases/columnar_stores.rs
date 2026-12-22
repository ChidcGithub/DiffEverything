use diff_core::model::{DiffBody, DiffStatus};
use diff_core::{DiffEngine, DiffOptions};
use std::path::PathBuf;

fn engine() -> DiffEngine {
    DiffEngine::new(DiffOptions::default())
}

fn write_pair(
    dir: &std::path::Path,
    left_name: &str,
    left: &[u8],
    right_name: &str,
    right: &[u8],
) -> (PathBuf, PathBuf) {
    let left_path = dir.join(left_name);
    let right_path = dir.join(right_name);
    std::fs::write(&left_path, left).unwrap();
    std::fs::write(&right_path, right).unwrap();
    (left_path, right_path)
}

// ---------------------------------------------------------------------------
// Minimal Arrow IPC file builder (schema + one record batch block)
// ---------------------------------------------------------------------------

enum Cell {
    None,
    U8(u8),
    I16(i16),
    I32(i32),
    I64(i64),
    Offset,
}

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
    fn table(&mut self, cells: &[Cell]) -> Table {
        self.pad(2);
        let vtable = self.buf.len();
        self.buf
            .extend_from_slice(&((4 + cells.len() * 2) as u16).to_le_bytes());
        self.buf
            .extend_from_slice(&((8 + cells.len() * 8) as u16).to_le_bytes());
        for (index, cell) in cells.iter().enumerate() {
            let offset = match cell {
                Cell::None => 0u16,
                _ => (8 + index * 8) as u16,
            };
            self.buf.extend_from_slice(&offset.to_le_bytes());
        }
        self.pad(8);
        let pos = self.buf.len();
        self.buf
            .extend_from_slice(&((pos - vtable) as i32).to_le_bytes());
        self.buf.extend_from_slice(&[0; 4]);
        let mut slots = Vec::new();
        for cell in cells {
            let slot = self.buf.len();
            slots.push(slot);
            let mut bytes = [0u8; 8];
            match cell {
                Cell::None | Cell::Offset => {}
                Cell::U8(v) => bytes[0] = *v,
                Cell::I16(v) => bytes[..2].copy_from_slice(&v.to_le_bytes()),
                Cell::I32(v) => bytes[..4].copy_from_slice(&v.to_le_bytes()),
                Cell::I64(v) => bytes.copy_from_slice(&v.to_le_bytes()),
            }
            self.buf.extend_from_slice(&bytes);
        }
        Table { pos, slots }
    }
    fn set_offset(&mut self, table: &Table, index: usize, target: usize) {
        let slot = table.slots[index];
        self.buf[slot..slot + 4].copy_from_slice(&((target - slot) as u32).to_le_bytes());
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
        let mut elements = Vec::new();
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
        self.buf[0..4].copy_from_slice(&(table.pos as u32).to_le_bytes());
    }
    fn finish(self) -> Vec<u8> {
        self.buf
    }
}

fn add_schema(fb: &mut Fb) -> Table {
    let schema = fb.table(&[Cell::I16(0), Cell::Offset, Cell::None, Cell::None]);
    let (vector, elements) = fb.vector_offsets(1);
    fb.set_offset(&schema, 1, vector);
    let field = fb.table(&[
        Cell::Offset,
        Cell::U8(0),
        Cell::U8(2),
        Cell::Offset,
        Cell::None,
    ]);
    let name = fb.string("value");
    fb.set_offset(&field, 0, name);
    let int_type = fb.table(&[Cell::I32(64), Cell::U8(1)]);
    fb.set_offset(&field, 3, int_type.pos);
    let element = elements[0];
    fb.buf[element..element + 4].copy_from_slice(&((field.pos - element) as u32).to_le_bytes());
    schema
}

fn arrow_file(body: &[u8]) -> Vec<u8> {
    let mut msg = Fb::new();
    let message = msg.table(&[
        Cell::I16(4),
        Cell::U8(3),
        Cell::Offset,
        Cell::I64(body.len() as i64),
        Cell::None,
    ]);
    msg.root(&message);
    let batch = msg.table(&[Cell::I64(1), Cell::Offset, Cell::Offset]);
    msg.set_offset(&message, 2, batch.pos);
    let mut nodes = Vec::new();
    nodes.extend_from_slice(&1i64.to_le_bytes());
    nodes.extend_from_slice(&0i64.to_le_bytes());
    let nodes_pos = msg.vector_bytes(1, &nodes);
    msg.set_offset(&batch, 1, nodes_pos);
    let mut buffers = Vec::new();
    buffers.extend_from_slice(&0i64.to_le_bytes());
    buffers.extend_from_slice(&0i64.to_le_bytes());
    buffers.extend_from_slice(&0i64.to_le_bytes());
    buffers.extend_from_slice(&(body.len() as i64).to_le_bytes());
    let buffers_pos = msg.vector_bytes(2, &buffers);
    msg.set_offset(&batch, 2, buffers_pos);
    let mut meta = msg.finish();
    while !meta.len().is_multiple_of(8) {
        meta.push(0);
    }
    let mut message_bytes = vec![0xFF, 0xFF, 0xFF, 0xFF];
    message_bytes.extend_from_slice(&(meta.len() as u32).to_le_bytes());
    message_bytes.extend_from_slice(&meta);
    message_bytes.extend_from_slice(body);
    let metadata_length = message_bytes.len() - body.len();

    let mut footer_fb = Fb::new();
    let footer = footer_fb.table(&[
        Cell::I16(4),
        Cell::Offset,
        Cell::Offset,
        Cell::Offset,
        Cell::None,
    ]);
    footer_fb.root(&footer);
    let schema = add_schema(&mut footer_fb);
    footer_fb.set_offset(&footer, 1, schema.pos);
    let empty_dicts = footer_fb.vector_bytes(0, &[]);
    footer_fb.set_offset(&footer, 2, empty_dicts);
    let mut block = [0u8; 24];
    block[..8].copy_from_slice(&8i64.to_le_bytes());
    block[8..12].copy_from_slice(&(metadata_length as i32).to_le_bytes());
    block[16..].copy_from_slice(&(body.len() as i64).to_le_bytes());
    let batches = footer_fb.vector_bytes(1, &block);
    footer_fb.set_offset(&footer, 3, batches);
    let footer_bytes = footer_fb.finish();

    let mut file = b"ARROW1\0\0".to_vec();
    file.extend_from_slice(&message_bytes);
    file.extend_from_slice(&footer_bytes);
    file.extend_from_slice(&(footer_bytes.len() as u32).to_le_bytes());
    file.extend_from_slice(b"ARROW1");
    file
}

// ---------------------------------------------------------------------------
// Minimal HDF5 v0 superblock + v1 object header with one attribute
// ---------------------------------------------------------------------------

fn put16(buf: &mut Vec<u8>, value: u16) {
    buf.extend_from_slice(&value.to_le_bytes());
}
fn put32(buf: &mut Vec<u8>, value: u32) {
    buf.extend_from_slice(&value.to_le_bytes());
}
fn put64(buf: &mut Vec<u8>, value: u64) {
    buf.extend_from_slice(&value.to_le_bytes());
}

fn hdf5_file(attribute_value: &[u8]) -> Vec<u8> {
    // Attribute v1 message data.
    let name = b"tag\0";
    let datatype: [u8; 8] = [0x13, 0x10, 0, 0, 8, 0, 0, 0];
    let mut dataspace = vec![1u8, 1, 0, 0, 0, 0, 0, 0];
    dataspace.extend_from_slice(&1u64.to_le_bytes());
    let name_padded_len = 8usize;
    let mut attr = Vec::new();
    attr.push(1u8);
    attr.push(0u8);
    put16(&mut attr, name.len() as u16);
    put16(&mut attr, datatype.len() as u16);
    put16(&mut attr, dataspace.len() as u16);
    attr.extend_from_slice(name);
    attr.resize(8 + name_padded_len, 0);
    attr.extend_from_slice(&datatype);
    attr.extend_from_slice(&dataspace);
    attr.extend_from_slice(attribute_value);
    while attr.len() % 8 != 0 {
        attr.push(0);
    }
    let mut root_header = vec![1u8, 0];
    put16(&mut root_header, 1);
    put32(&mut root_header, 1);
    let message_body_len = 8 + attr.len();
    put32(&mut root_header, message_body_len as u32);
    root_header.extend_from_slice(&[0; 4]);
    put16(&mut root_header, 12); // Attribute message type
    put16(&mut root_header, attr.len() as u16);
    root_header.push(0); // flags
    root_header.extend_from_slice(&[0, 0, 0]);
    root_header.extend_from_slice(&attr);

    let root_addr = 96u64;
    let total_len = root_addr as usize + root_header.len();
    // Superblock v0 (96 bytes).
    let mut sb = vec![0x89, b'H', b'D', b'F', 0x0d, 0x0a, 0x1a, 0x0a];
    sb.extend_from_slice(&[0, 0, 0, 0, 0, 8, 8, 0]);
    put16(&mut sb, 4);
    put16(&mut sb, 16);
    put32(&mut sb, 0);
    put64(&mut sb, 0);
    put64(&mut sb, u64::MAX);
    put64(&mut sb, total_len as u64);
    put64(&mut sb, u64::MAX);
    put64(&mut sb, 0);
    put64(&mut sb, root_addr);
    put32(&mut sb, 0);
    put32(&mut sb, 0);
    sb.extend_from_slice(&[0u8; 16]);
    sb.extend_from_slice(&root_header);
    sb
}

fn hdf5_message_v1(msg_type: u16, data: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; 8];
    out[0..2].copy_from_slice(&msg_type.to_le_bytes());
    out[2..4].copy_from_slice(&(data.len() as u16).to_le_bytes());
    out.extend_from_slice(data);
    out
}

fn hdf5_compact_i32_dataset(value: i32) -> Vec<u8> {
    // Dataspace v1: rank 1, one dimension of length 1.
    let mut dataspace = vec![1u8, 1, 0, 0, 0, 0, 0, 0];
    dataspace.extend_from_slice(&1u64.to_le_bytes());
    // Fixed-point little-endian signed 32-bit datatype.
    let datatype: [u8; 12] = [0x10, 0x08, 0, 0, 4, 0, 0, 0, 0, 0, 32, 0];
    // Data layout v3 compact with one 4-byte value.
    let mut layout = vec![3u8, 0u8, 4, 0];
    layout.extend_from_slice(&value.to_le_bytes());
    let messages = [
        hdf5_message_v1(1, &dataspace),
        hdf5_message_v1(3, &datatype),
        hdf5_message_v1(8, &layout),
    ];
    let mut body = Vec::new();
    for message in &messages {
        body.extend_from_slice(message);
    }
    let mut root_header = vec![1u8, 0];
    put16(&mut root_header, messages.len() as u16);
    put32(&mut root_header, 1);
    put32(&mut root_header, body.len() as u32);
    root_header.extend_from_slice(&[0; 4]);
    root_header.extend_from_slice(&body);

    let root_addr = 96u64;
    let total_len = root_addr as usize + root_header.len();
    let mut sb = vec![0x89, b'H', b'D', b'F', 0x0d, 0x0a, 0x1a, 0x0a];
    sb.extend_from_slice(&[0, 0, 0, 0, 0, 8, 8, 0]);
    put16(&mut sb, 4);
    put16(&mut sb, 16);
    put32(&mut sb, 0);
    put64(&mut sb, 0);
    put64(&mut sb, u64::MAX);
    put64(&mut sb, total_len as u64);
    put64(&mut sb, u64::MAX);
    put64(&mut sb, 0);
    put64(&mut sb, root_addr);
    put32(&mut sb, 0);
    put32(&mut sb, 0);
    sb.extend_from_slice(&[0u8; 16]);
    sb.extend_from_slice(&root_header);
    sb
}

// ---------------------------------------------------------------------------
// Minimal DuckDB header file
// ---------------------------------------------------------------------------

fn duckdb_slot(iteration: u64, meta_block: u64, block_count: u64) -> Vec<u8> {
    let mut slot = vec![0u8; 4096];
    let fields = [
        iteration,
        meta_block,
        u64::MAX,
        block_count,
        16_384,
        2048,
        69,
    ];
    for (index, value) in fields.iter().enumerate() {
        slot[8 + index * 8..16 + index * 8].copy_from_slice(&value.to_le_bytes());
    }
    slot
}

fn duckdb_file(version: u64, block_count: u64) -> Vec<u8> {
    let mut bytes = vec![0u8; 12288];
    bytes[8..12].copy_from_slice(b"DUCK");
    bytes[12..20].copy_from_slice(&version.to_le_bytes());
    bytes[52..56].copy_from_slice(b"v1.1");
    bytes[84..88].copy_from_slice(b"hash");
    let h1 = duckdb_slot(2, 7, block_count);
    let h2 = duckdb_slot(1, 5, block_count);
    bytes[4096..8192].copy_from_slice(&h1);
    bytes[8192..12288].copy_from_slice(&h2);
    bytes.resize(12288 + (block_count * 16_384) as usize, 0);
    bytes
}

// ---------------------------------------------------------------------------
// Minimal Redis RDB file
// ---------------------------------------------------------------------------

fn rdb_len(value: u64) -> Vec<u8> {
    if value < 64 {
        vec![value as u8]
    } else {
        let mut out = vec![0x40 | ((value >> 8) as u8)];
        out.push((value & 0xff) as u8);
        out
    }
}

fn rdb_string(value: &[u8]) -> Vec<u8> {
    let mut out = rdb_len(value.len() as u64);
    out.extend_from_slice(value);
    out
}

fn rdb_file(value: &str) -> Vec<u8> {
    let mut rdb = b"REDIS0011".to_vec();
    rdb.push(250);
    rdb.extend_from_slice(&rdb_string(b"redis-ver"));
    rdb.extend_from_slice(&rdb_string(b"7.0.0"));
    rdb.push(254);
    rdb.extend_from_slice(&rdb_len(0));
    rdb.push(251);
    rdb.extend_from_slice(&rdb_len(1));
    rdb.extend_from_slice(&rdb_len(0));
    rdb.push(0);
    rdb.extend_from_slice(&rdb_string(b"greeting"));
    rdb.extend_from_slice(&rdb_string(value.as_bytes()));
    rdb.push(255);
    rdb.extend_from_slice(&[0u8; 8]);
    rdb
}

// ---------------------------------------------------------------------------
// Minimal LMDB file (64-bit little endian, two meta pages + one leaf page)
// ---------------------------------------------------------------------------

fn lmdb_db_record(root: u64, entries: u64) -> Vec<u8> {
    let mut db = vec![0u8; 48];
    db[6..8].copy_from_slice(&1u16.to_le_bytes());
    db[16..24].copy_from_slice(&1u64.to_le_bytes());
    db[32..40].copy_from_slice(&entries.to_le_bytes());
    db[40..48].copy_from_slice(&root.to_le_bytes());
    db
}

fn lmdb_meta(
    page_index: u64,
    page_size: usize,
    map_size: u64,
    txnid: u64,
    root: u64,
    entries: u64,
) -> Vec<u8> {
    let mut page = vec![0u8; page_size];
    page[0..8].copy_from_slice(&page_index.to_le_bytes());
    page[10..12].copy_from_slice(&8u16.to_le_bytes());
    let meta = 16usize;
    page[meta..meta + 4].copy_from_slice(&0xBEEFC0DEu32.to_le_bytes());
    page[meta + 4..meta + 8].copy_from_slice(&1u32.to_le_bytes());
    page[meta + 16..meta + 24].copy_from_slice(&map_size.to_le_bytes());
    let free = meta + 24;
    page[free..free + 4].copy_from_slice(&(page_size as u32).to_le_bytes());
    let main = free + 48;
    page[main..main + 48].copy_from_slice(&lmdb_db_record(root, entries));
    page[main + 48..main + 56].copy_from_slice(&(2u64).to_le_bytes());
    page[main + 56..main + 64].copy_from_slice(&txnid.to_le_bytes());
    page
}

fn lmdb_leaf(page_size: usize, key: &[u8], value: &[u8]) -> Vec<u8> {
    let mut page = vec![0u8; page_size];
    page[0..8].copy_from_slice(&2u64.to_le_bytes());
    page[10..12].copy_from_slice(&2u16.to_le_bytes());
    let mut node = Vec::new();
    node.extend_from_slice(&(value.len() as u16).to_le_bytes());
    node.extend_from_slice(&0u16.to_le_bytes());
    node.extend_from_slice(&0u16.to_le_bytes());
    node.extend_from_slice(&(key.len() as u16).to_le_bytes());
    node.extend_from_slice(key);
    node.extend_from_slice(value);
    let offset = page_size - node.len();
    page[offset..offset + node.len()].copy_from_slice(&node);
    let lower = 16u16 + 2;
    page[12..14].copy_from_slice(&lower.to_le_bytes());
    page[14..16].copy_from_slice(&(offset as u16).to_le_bytes());
    page[16..18].copy_from_slice(&(offset as u16).to_le_bytes());
    page
}

fn lmdb_file(value: &str, txnid: u64) -> Vec<u8> {
    let page_size = 1024;
    let meta0 = lmdb_meta(0, page_size, 1 << 20, txnid, 2, 1);
    let meta1 = lmdb_meta(1, page_size, 1 << 20, txnid.saturating_sub(1), 2, 1);
    let leaf = lmdb_leaf(page_size, b"k", value.as_bytes());
    let mut file = Vec::new();
    file.extend_from_slice(&meta0);
    file.extend_from_slice(&meta1);
    file.extend_from_slice(&leaf);
    file
}

// ---------------------------------------------------------------------------
// Minimal Berkeley DB btree file (meta + one leaf page)
// ---------------------------------------------------------------------------

fn bdb_meta(entry_count: u32) -> Vec<u8> {
    let mut page = vec![0u8; 512];
    page[12..16].copy_from_slice(&0x0005_3162u32.to_le_bytes());
    page[16..20].copy_from_slice(&9u32.to_le_bytes());
    page[20..24].copy_from_slice(&512u32.to_le_bytes());
    page[25] = 9;
    page[32..36].copy_from_slice(&1u32.to_le_bytes());
    page[40..44].copy_from_slice(&entry_count.to_le_bytes());
    page[44..48].copy_from_slice(&entry_count.to_le_bytes());
    page[52..72].fill(0x33);
    page[88..92].copy_from_slice(&1u32.to_le_bytes());
    page
}

fn bdb_leaf(value: &[u8]) -> Vec<u8> {
    let mut page = vec![0u8; 512];
    page[8..12].copy_from_slice(&1u32.to_le_bytes());
    page[24] = 1;
    page[25] = 5;
    let key = b"k";
    let mut key_item = Vec::new();
    key_item.extend_from_slice(&(key.len() as u16).to_le_bytes());
    key_item.push(1);
    key_item.extend_from_slice(key);
    let mut value_item = Vec::new();
    value_item.extend_from_slice(&(value.len() as u16).to_le_bytes());
    value_item.push(1);
    value_item.extend_from_slice(value);
    let key_offset = 512 - key_item.len();
    page[key_offset..512].copy_from_slice(&key_item);
    let value_offset = key_offset - value_item.len();
    page[value_offset..key_offset].copy_from_slice(&value_item);
    page[20..22].copy_from_slice(&2u16.to_le_bytes());
    page[22..24].copy_from_slice(&(value_offset as u16).to_le_bytes());
    page[26..28].copy_from_slice(&(key_offset as u16).to_le_bytes());
    page[28..30].copy_from_slice(&(value_offset as u16).to_le_bytes());
    page
}

fn bdb_file(value: &str) -> Vec<u8> {
    let mut file = bdb_meta(1);
    file.extend_from_slice(&bdb_leaf(value.as_bytes()));
    file
}

fn assert_format_case(
    dir: &std::path::Path,
    name: &str,
    old: &[u8],
    new: &[u8],
    malformed_old: &[u8],
    malformed_new: &[u8],
    expected_format: &str,
) {
    let old_name = format!("old-{name}");
    let new_name = format!("new-{name}");
    let (left, right) = write_pair(dir, &old_name, old, &new_name, new);
    let report = engine().compare(&left, &right).unwrap();
    assert_eq!(
        report.status,
        DiffStatus::Different,
        "{name}: warnings={:?}",
        report.warnings
    );
    assert!(
        report.warnings.is_empty(),
        "{name}: unexpected warnings {:?}",
        report.warnings
    );
    match &report.root.body {
        DiffBody::Structured(diff) => {
            assert_eq!(diff.format, expected_format, "{name}");
            assert!(!diff.changes.is_empty(), "{name}");
        }
        other => panic!("{name}: expected structured diff, got {other:?}"),
    }
    let equal = engine().compare(&left, &left).unwrap();
    assert_eq!(equal.status, DiffStatus::Equal, "{name}: self compare");
    assert!(matches!(equal.root.body, DiffBody::Equal(_)), "{name}");

    let mut lazy_options = DiffOptions::default();
    lazy_options.lazy = true;
    lazy_options.jobs = 1;
    let lazy = DiffEngine::new(lazy_options);
    let lazy_report = lazy.compare(&left, &right).unwrap();
    assert_eq!(lazy_report.status, DiffStatus::Different, "{name}: lazy");
    assert!(
        lazy_report.warnings.is_empty(),
        "{name}: lazy warnings {:?}",
        lazy_report.warnings
    );
    assert!(matches!(lazy_report.root.body, DiffBody::Structured(_)));

    let bad_left = dir.join(format!("bad-old-{name}"));
    let bad_right = dir.join(format!("bad-new-{name}"));
    std::fs::write(&bad_left, malformed_old).unwrap();
    std::fs::write(&bad_right, malformed_new).unwrap();
    let fallback = engine().compare(&bad_left, &bad_right).unwrap();
    assert_eq!(fallback.status, DiffStatus::Different, "{name}: malformed");
    assert!(
        fallback
            .warnings
            .iter()
            .any(|warning| warning.contains("falling back to binary")),
        "{name}: expected binary fallback warning, got {:?}",
        fallback.warnings
    );
    assert!(
        matches!(fallback.root.body, DiffBody::Binary(_)),
        "{name}: expected binary fallback body, got {:?}",
        fallback.root.body
    );
}

#[test]
fn compares_arrow_ipc_hdf5_duckdb_redis_lmdb_and_berkeley_db() {
    let dir = tempfile::tempdir().unwrap();

    // Arrow IPC (file magic / .arrow extension).
    assert_format_case(
        dir.path(),
        "arrow.arrow",
        &arrow_file(&[1u8, 2, 3, 4, 5, 6, 7, 8]),
        &arrow_file(&[1u8, 2, 3, 4, 5, 6, 7, 9]),
        b"ARROW1\0\0broken",
        b"ARROW1\0\0broken2",
        "arrow-ipc",
    );

    // HDF5 (signature detection / .h5 extension).
    assert_format_case(
        dir.path(),
        "hdf5.h5",
        &hdf5_file(b"one"),
        &hdf5_file(b"two"),
        b"\x89HDF\r\n\x1a\nbroken",
        b"\x89HDF\r\n\x1a\nbroken2",
        "hdf5",
    );

    // DuckDB (extension-backed case; magic-over-.db detection is tested below).
    assert_format_case(
        dir.path(),
        "duck.duckdb",
        &duckdb_file(64, 1),
        &duckdb_file(65, 2),
        b"\0\0\0\0\0\0\0\0DUCKbroken",
        b"\0\0\0\0\0\0\0\0DUCKbroken2",
        "duckdb",
    );

    // Redis RDB.
    assert_format_case(
        dir.path(),
        "dump.rdb",
        &rdb_file("old"),
        &rdb_file("new"),
        b"REDIS0011broken",
        b"REDIS0011broken2",
        "redis-rdb",
    );

    // LMDB (extension-backed case; magic-over-.mdb detection is tested below).
    assert_format_case(
        dir.path(),
        "data.lmdb",
        &lmdb_file("old", 5),
        &lmdb_file("new", 5),
        b"not an lmdb file",
        b"not an lmdb file 2",
        "lmdb",
    );

    // Berkeley DB (extension-backed case; magic-over-.db detection is tested below).
    assert_format_case(
        dir.path(),
        "bdb.bdb",
        &bdb_file("old"),
        &bdb_file("new"),
        b"not a berkeley db",
        b"not a berkeley db 2",
        "berkeley-db",
    );
}

#[test]
fn lmdb_and_berkeley_db_compare_logical_entries_across_layouts() {
    let dir = tempfile::tempdir().unwrap();
    // Different txnid / mapsize / meta page content but identical logical entries.
    let lmdb_left = lmdb_file("same", 5);
    let lmdb_right = lmdb_file("same", 99);
    let (left, right) = write_pair(
        dir.path(),
        "left.lmdb",
        &lmdb_left,
        "right.lmdb",
        &lmdb_right,
    );
    let report = engine().compare(&left, &right).unwrap();
    assert_eq!(
        report.status,
        DiffStatus::Equal,
        "warnings={:?}",
        report.warnings
    );
    assert!(matches!(report.root.body, DiffBody::Structured(_)));

    let bdb_left = bdb_file("same");
    let bdb_right = bdb_file("same");
    let (left, right) = write_pair(dir.path(), "left.bdb", &bdb_left, "right.bdb", &bdb_right);
    let report = engine().compare(&left, &right).unwrap();
    assert_eq!(report.status, DiffStatus::Equal);
}

#[test]
fn compares_decoded_arrow_and_hdf5_column_values() {
    let dir = tempfile::tempdir().unwrap();
    let arrow_left = arrow_file(&1i64.to_le_bytes());
    let arrow_right = arrow_file(&2i64.to_le_bytes());
    let (left, right) = write_pair(
        dir.path(),
        "left.arrow",
        &arrow_left,
        "right.arrow",
        &arrow_right,
    );
    let report = engine().compare(&left, &right).unwrap();
    assert_eq!(report.status, DiffStatus::Different);
    assert!(report.warnings.is_empty());
    match &report.root.body {
        DiffBody::Structured(diff) => {
            assert_eq!(diff.format, "arrow-ipc");
            assert!(diff.changes.iter().any(|change| {
                change.path.contains("columns[0].values")
                    && change.left == Some(serde_json::json!(1))
                    && change.right == Some(serde_json::json!(2))
            }));
        }
        other => panic!("expected structured arrow diff, got {other:?}"),
    }
    let equal = engine().compare(&left, &left).unwrap();
    assert_eq!(equal.status, DiffStatus::Equal);

    let hdf5_left = hdf5_compact_i32_dataset(11);
    let hdf5_right = hdf5_compact_i32_dataset(22);
    let (left, right) = write_pair(
        dir.path(),
        "left-dataset.h5",
        &hdf5_left,
        "right-dataset.h5",
        &hdf5_right,
    );
    let report = engine().compare(&left, &right).unwrap();
    assert_eq!(report.status, DiffStatus::Different);
    assert!(report.warnings.is_empty());
    match &report.root.body {
        DiffBody::Structured(diff) => {
            assert_eq!(diff.format, "hdf5");
            assert!(diff.changes.iter().any(|change| {
                change.path.contains("dataset_data.values")
                    && change.left == Some(serde_json::json!(11))
                    && change.right == Some(serde_json::json!(22))
            }));
        }
        other => panic!("expected structured hdf5 diff, got {other:?}"),
    }
    let equal = engine().compare(&left, &left).unwrap();
    assert_eq!(equal.status, DiffStatus::Equal);
}

#[test]
fn columnar_store_formats_are_detected_by_magic() {
    let dir = tempfile::tempdir().unwrap();
    let cases = [
        ("arrow.arrow", arrow_file(&[0; 8]), "arrow-ipc"),
        ("file.h5", hdf5_file(b"x"), "hdf5"),
        ("duck.db", duckdb_file(64, 1), "duckdb"),
        ("dump.rdb", rdb_file("x"), "redis-rdb"),
        ("data.mdb", lmdb_file("x", 1), "lmdb"),
        ("bdb.db", bdb_file("x"), "berkeley-db"),
    ];
    for (name, bytes, expected) in cases {
        let path = dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        let kind = diff_core::detect::detect_file(&path);
        assert_eq!(kind.label(), expected, "{name}");
    }
}
