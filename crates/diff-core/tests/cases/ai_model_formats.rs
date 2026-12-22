use diff_core::model::{DiffBody, DiffStatus, FileKind};
use diff_core::{DiffEngine, DiffOptions};
use std::io::Write as _;
use std::path::PathBuf;

fn engine() -> DiffEngine {
    DiffEngine::new(DiffOptions::default())
}

fn lazy_engine() -> DiffEngine {
    let mut options = DiffOptions::default();
    options.lazy = true;
    options.jobs = 1;
    DiffEngine::new(options)
}

fn write_pair(
    dir: &tempfile::TempDir,
    old_name: &str,
    new_name: &str,
    old: &[u8],
    new: &[u8],
) -> (PathBuf, PathBuf) {
    let old_path = dir.path().join(old_name);
    let new_path = dir.path().join(new_name);
    std::fs::write(&old_path, old).unwrap();
    std::fs::write(&new_path, new).unwrap();
    (old_path, new_path)
}

/* ------------------------------ PyTorch -------------------------------- */

fn zip_entries(entries: &[(&str, &[u8])]) -> Vec<u8> {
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

fn p_x(value: &str) -> Vec<u8> {
    let mut out = vec![b'X'];
    out.extend_from_slice(&(value.len() as u32).to_le_bytes());
    out.extend_from_slice(value.as_bytes());
    out
}

fn p_global(module: &str, name: &str) -> Vec<u8> {
    let mut out = vec![b'c'];
    out.extend_from_slice(module.as_bytes());
    out.push(b'\n');
    out.extend_from_slice(name.as_bytes());
    out.push(b'\n');
    out
}

fn p_tuple(items: &[Vec<u8>]) -> Vec<u8> {
    let mut out = vec![b'('];
    for item in items {
        out.extend_from_slice(item);
    }
    out.push(b't');
    out
}

fn p_k(value: u8) -> Vec<u8> {
    vec![b'K', value]
}

fn torch_zip(shape: &[u8], storage: &[u8]) -> Vec<u8> {
    let mut storage_id = p_tuple(&[
        p_x("storage"),
        p_global("torch", "FloatStorage"),
        p_x("0"),
        p_x("cpu"),
        p_k(shape
            .iter()
            .copied()
            .try_fold(1u8, |acc, dim| acc.checked_mul(dim))
            .unwrap_or(1)),
    ]);
    storage_id.push(b'Q');
    let size = p_tuple(&shape.iter().map(|dim| p_k(*dim)).collect::<Vec<_>>());
    let stride = p_tuple(
        &shape
            .iter()
            .enumerate()
            .map(|(index, _)| p_k(u8::try_from(shape.len() - index).unwrap_or(1)))
            .collect::<Vec<_>>(),
    );
    let mut hooks = p_global("collections", "OrderedDict");
    hooks.push(b')');
    hooks.push(b'R');
    let mut tensor = p_global("torch._utils", "_rebuild_tensor_v2");
    tensor.extend(p_tuple(&[
        storage_id,
        p_k(0),
        size,
        stride,
        vec![0x89],
        hooks,
    ]));
    tensor.push(b'R');

    let mut pickle = vec![0x80, 2, b'}', b'('];
    pickle.extend(p_x("state_dict"));
    pickle.push(b'}');
    pickle.push(b'(');
    pickle.extend(p_x("weight"));
    pickle.extend(tensor);
    pickle.push(b'u');
    pickle.extend(p_x("epoch"));
    pickle.extend(p_k(3));
    pickle.push(b'u');
    pickle.push(b'.');

    zip_entries(&[
        ("archive/data.pkl", &pickle),
        ("archive/version", b"3\n"),
        ("archive/byteorder", b"little"),
        ("archive/data/0", storage),
    ])
}

/* ------------------------------- TFLite -------------------------------- */

#[derive(Clone)]
enum Cell {
    None,
    U8(u8),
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

    fn root(&mut self, table: &BTable) {
        self.write_u32(0, table.pos as u32);
    }

    fn finish(self) -> Vec<u8> {
        self.buf
    }
}

fn tflite_model(version: u32, description: &str, payload: &[u8], tensor_name: &str) -> Vec<u8> {
    let mut fb = FbOut::new();
    let model = fb.table(&[
        Cell::U32(version),
        Cell::Offset,
        Cell::Offset,
        Cell::Offset,
        Cell::Offset,
    ]);
    let description_pos = fb.string(description);
    fb.set_offset(&model, 3, description_pos);

    let (opcode_vec, _opcode_elements) = fb.vector_offsets(0);
    fb.set_offset(&model, 1, opcode_vec);

    let (buffer_vec, buffer_elements) = fb.vector_offsets(2);
    let empty_buffer = fb.table(&[Cell::None]);
    let data_buffer = fb.table(&[Cell::Offset]);
    let payload_pos = fb.vector_bytes(payload);
    fb.set_offset(&data_buffer, 0, payload_pos);
    fb.set_vector_offset(buffer_elements[0], empty_buffer.pos);
    fb.set_vector_offset(buffer_elements[1], data_buffer.pos);
    fb.set_offset(&model, 4, buffer_vec);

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
    let outputs_pos = fb.vector_i32(&[0]);
    fb.set_offset(&subgraph, 2, outputs_pos);

    let (tensor_vec, tensor_elements) = fb.vector_offsets(1);
    let tensor = fb.table(&[
        Cell::Offset,
        Cell::U8(0),
        Cell::U32(1),
        Cell::Offset,
        Cell::None,
        Cell::None,
    ]);
    let shape_pos = fb.vector_i32(&[1, 2]);
    fb.set_offset(&tensor, 0, shape_pos);
    let tensor_name_pos = fb.string(tensor_name);
    fb.set_offset(&tensor, 3, tensor_name_pos);
    fb.set_vector_offset(tensor_elements[0], tensor.pos);
    fb.set_offset(&subgraph, 0, tensor_vec);

    let (operator_vec, _operator_elements) = fb.vector_offsets(0);
    fb.set_offset(&subgraph, 3, operator_vec);
    fb.set_vector_offset(subgraph_elements[0], subgraph.pos);
    fb.set_offset(&model, 2, subgraph_vec);

    fb.root(&model);
    fb.finish()
}

/* ----------------------------- FlatBuffers ------------------------------ */

fn flatbuffer_binary(value: u32, identifier: &[u8; 4]) -> Vec<u8> {
    let mut buf = vec![0u8; 4];
    buf.extend_from_slice(identifier);
    let vtable_pos = buf.len();
    buf.extend_from_slice(&6u16.to_le_bytes());
    buf.extend_from_slice(&16u16.to_le_bytes());
    buf.extend_from_slice(&8u16.to_le_bytes());
    while !buf.len().is_multiple_of(8) {
        buf.push(0);
    }
    let table_pos = buf.len();
    let soffset = (table_pos - vtable_pos) as i32;
    buf.extend_from_slice(&soffset.to_le_bytes());
    buf.extend_from_slice(&[0; 4]);
    buf.extend_from_slice(&value.to_le_bytes());
    buf.extend_from_slice(&[0; 4]);
    buf[0..4].copy_from_slice(&(table_pos as u32).to_le_bytes());
    buf
}

#[test]
fn compares_pytorch_checkpoints_and_handles_equality_lazy_and_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let old_storage: Vec<u8> = (0u8..16).collect();
    let new_storage: Vec<u8> = (1u8..17).collect();
    let old = torch_zip(&[2, 2], &old_storage);
    let new = torch_zip(&[4], &new_storage);
    let (old_path, new_path) = write_pair(&dir, "old.pt", "new.pth", &old, &new);

    let report = engine().compare(&old_path, &new_path).unwrap();
    assert_eq!(report.status, DiffStatus::Different);
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    assert_eq!(report.left.kind, FileKind::PyTorch);
    match &report.root.body {
        DiffBody::Structured(diff) => {
            assert_eq!(diff.format, "pytorch");
            assert!(diff.changes.iter().any(|change| {
                change.path.contains("pickle.tensors") || change.path.contains("sha256")
            }));
        }
        other => panic!("expected structured pytorch diff, got {other:?}"),
    }

    let equal = engine().compare(&old_path, &old_path).unwrap();
    assert_eq!(equal.status, DiffStatus::Equal);

    let lazy = lazy_engine().compare(&old_path, &new_path).unwrap();
    assert_eq!(lazy.status, DiffStatus::Different);
    assert!(lazy.warnings.is_empty(), "{:?}", lazy.warnings);
    match &lazy.root.body {
        DiffBody::Structured(diff) => assert_eq!(diff.format, "pytorch"),
        other => panic!("expected structured pytorch diff in lazy mode, got {other:?}"),
    }

    // Truncated ZIP with a PyTorch extension: detected as PyTorch, parser
    // rejects and the engine falls back to binary diff.
    let malformed_old = b"PK\x03\x04truncated-checkpoint".to_vec();
    let malformed_new = b"PK\x03\x04different-truncated".to_vec();
    let (bad_old, bad_new) = write_pair(
        &dir,
        "bad-old.ckpt",
        "bad-new.ckpt",
        &malformed_old,
        &malformed_new,
    );
    let report = engine().compare(&bad_old, &bad_new).unwrap();
    assert_eq!(report.status, DiffStatus::Different);
    assert_eq!(report.left.kind, FileKind::PyTorch);
    assert!(matches!(report.root.body, DiffBody::Binary(_)));
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains("falling back to binary diff")),
        "{:?}",
        report.warnings
    );
}

#[test]
fn compares_tflite_models_and_handles_equality_lazy_and_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let old = tflite_model(3, "old model", &[1, 2, 3, 4], "input");
    let new = tflite_model(4, "new model", &[1, 2, 3, 5], "dense_out");
    let (old_path, new_path) = write_pair(&dir, "old.tflite", "new.tflite", &old, &new);

    let report = engine().compare(&old_path, &new_path).unwrap();
    assert_eq!(report.status, DiffStatus::Different);
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    assert_eq!(report.left.kind, FileKind::Tflite);
    match &report.root.body {
        DiffBody::Structured(diff) => {
            assert_eq!(diff.format, "tflite");
            assert!(diff.changes.iter().any(|change| {
                change.path.contains("buffers")
                    || change.path.contains("description")
                    || change.path.contains("subgraphs")
            }));
        }
        other => panic!("expected structured tflite diff, got {other:?}"),
    }

    let equal = engine().compare(&old_path, &old_path).unwrap();
    assert_eq!(equal.status, DiffStatus::Equal);

    let lazy = lazy_engine().compare(&old_path, &new_path).unwrap();
    assert_eq!(lazy.status, DiffStatus::Different);
    assert!(lazy.warnings.is_empty(), "{:?}", lazy.warnings);
    match &lazy.root.body {
        DiffBody::Structured(diff) => assert_eq!(diff.format, "tflite"),
        other => panic!("expected structured tflite diff in lazy mode, got {other:?}"),
    }

    let malformed_old = b"\x10\x00\x00\x00TFL3truncated".to_vec();
    let malformed_new = b"\x10\x00\x00\x00TFL3different".to_vec();
    let (bad_old, bad_new) = write_pair(
        &dir,
        "bad-old.tflite",
        "bad-new.tflite",
        &malformed_old,
        &malformed_new,
    );
    let report = engine().compare(&bad_old, &bad_new).unwrap();
    assert_eq!(report.status, DiffStatus::Different);
    assert_eq!(report.left.kind, FileKind::Tflite);
    assert!(matches!(report.root.body, DiffBody::Binary(_)));
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains("falling back to binary diff")),
        "{:?}",
        report.warnings
    );
}

#[test]
fn compares_flatbuffers_schemas_and_binaries_with_equality_lazy_and_fallback() {
    let dir = tempfile::tempdir().unwrap();

    let old_schema = br#"
        namespace Demo;
        enum Color : byte { Red = 0, Blue = 1 }
        table Item (force_align: 4) {
            name: string (required);
            color: Color = Red;
        }
        root_type Item;
        file_identifier "ITEM";
    "#;
    let new_schema = br#"
        namespace Demo.V2;
        enum Color : byte { Red = 0, Green = 1, Blue = 2 }
        table Item (force_align: 8) {
            name: string (key);
            color: Color = Green;
            count: int = 5;
        }
        root_type Item;
        file_identifier "ITEM";
    "#;
    let (old_schema_path, new_schema_path) =
        write_pair(&dir, "old.fbs", "new.fbs", old_schema, new_schema);
    let report = engine()
        .compare(&old_schema_path, &new_schema_path)
        .unwrap();
    assert_eq!(report.status, DiffStatus::Different);
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    assert_eq!(report.left.kind, FileKind::FlatBuffers);
    match &report.root.body {
        DiffBody::Structured(diff) => {
            assert_eq!(diff.format, "flatbuffers");
            assert!(!diff.changes.is_empty());
            assert!(diff.changes.iter().any(|change| {
                change.path.contains("tables") || change.path.contains("namespace")
            }));
        }
        other => panic!("expected structured flatbuffers schema diff, got {other:?}"),
    }
    assert_eq!(
        engine()
            .compare(&old_schema_path, &old_schema_path)
            .unwrap()
            .status,
        DiffStatus::Equal
    );
    let lazy = lazy_engine()
        .compare(&old_schema_path, &new_schema_path)
        .unwrap();
    assert_eq!(lazy.status, DiffStatus::Different);
    assert!(lazy.warnings.is_empty(), "{:?}", lazy.warnings);
    match &lazy.root.body {
        DiffBody::Structured(diff) => assert_eq!(diff.format, "flatbuffers"),
        other => panic!("expected structured schema diff in lazy mode, got {other:?}"),
    }

    let old_binary = flatbuffer_binary(7, b"BIN1");
    let new_binary = flatbuffer_binary(9, b"BIN1");
    let (old_bin_path, new_bin_path) =
        write_pair(&dir, "old.fb", "new.flatbuffer", &old_binary, &new_binary);
    let report = engine().compare(&old_bin_path, &new_bin_path).unwrap();
    assert_eq!(report.status, DiffStatus::Different);
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    assert_eq!(report.left.kind, FileKind::FlatBuffers);
    match &report.root.body {
        DiffBody::Structured(diff) => {
            assert_eq!(diff.format, "flatbuffers");
            assert!(diff.changes.iter().any(|change| change.path == "$.sha256"));
        }
        other => panic!("expected structured flatbuffers binary diff, got {other:?}"),
    }
    assert_eq!(
        engine()
            .compare(&old_bin_path, &old_bin_path)
            .unwrap()
            .status,
        DiffStatus::Equal
    );
    let lazy = lazy_engine().compare(&old_bin_path, &new_bin_path).unwrap();
    assert_eq!(lazy.status, DiffStatus::Different);
    assert!(lazy.warnings.is_empty(), "{:?}", lazy.warnings);
    match &lazy.root.body {
        DiffBody::Structured(diff) => assert_eq!(diff.format, "flatbuffers"),
        other => panic!("expected structured binary diff in lazy mode, got {other:?}"),
    }

    let malformed_schema_old = b"table Broken { a: int }".to_vec();
    let malformed_schema_new = b"table Broken { a: string }".to_vec();
    let (bad_schema_old, bad_schema_new) = write_pair(
        &dir,
        "bad-old.fbs",
        "bad-new.fbs",
        &malformed_schema_old,
        &malformed_schema_new,
    );
    let report = engine().compare(&bad_schema_old, &bad_schema_new).unwrap();
    assert_eq!(report.status, DiffStatus::Different);
    assert_eq!(report.left.kind, FileKind::FlatBuffers);
    assert!(matches!(report.root.body, DiffBody::Binary(_)));
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains("falling back to binary diff")),
        "{:?}",
        report.warnings
    );

    let malformed_binary_old = b"\xff\xff\xff\xffnot-flatbuffers".to_vec();
    let malformed_binary_new = b"\xfe\xff\xff\xffnot-flatbuffers".to_vec();
    let (bad_bin_old, bad_bin_new) = write_pair(
        &dir,
        "bad-old.fb",
        "bad-new.fb",
        &malformed_binary_old,
        &malformed_binary_new,
    );
    let report = engine().compare(&bad_bin_old, &bad_bin_new).unwrap();
    assert_eq!(report.status, DiffStatus::Different);
    assert_eq!(report.left.kind, FileKind::FlatBuffers);
    assert!(matches!(report.root.body, DiffBody::Binary(_)));
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains("falling back to binary diff")),
        "{:?}",
        report.warnings
    );
}
