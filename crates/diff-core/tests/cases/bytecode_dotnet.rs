use diff_core::model::{DiffBody, DiffStatus, FileKind};
use diff_core::{DiffEngine, DiffOptions};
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

fn short_ascii(out: &mut Vec<u8>, text: &str) {
    out.push(b'z');
    out.push(u8::try_from(text.len()).unwrap());
    out.extend_from_slice(text.as_bytes());
}

fn bytes_object(out: &mut Vec<u8>, bytes: &[u8]) {
    out.push(b's');
    out.extend_from_slice(&u32::try_from(bytes.len()).unwrap().to_le_bytes());
    out.extend_from_slice(bytes);
}

fn small_tuple(out: &mut Vec<u8>, items: &[Vec<u8>]) {
    out.push(b')');
    out.push(u8::try_from(items.len()).unwrap());
    for item in items {
        out.extend_from_slice(item);
    }
}

fn string_item(text: &str) -> Vec<u8> {
    let mut item = Vec::new();
    short_ascii(&mut item, text);
    item
}

fn pyc_311(bytecode: &[u8], value: i32) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&3495u16.to_le_bytes());
    out.extend_from_slice(b"\r\n");
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0x1234_5678u32.to_le_bytes());
    out.extend_from_slice(&100u32.to_le_bytes());
    // code object
    out.push(b'c');
    for field in [1i32, 0, 0, 2, 3] {
        out.extend_from_slice(&field.to_le_bytes());
    }
    bytes_object(&mut out, bytecode);
    let mut int_constant = vec![b'i'];
    int_constant.extend_from_slice(&value.to_le_bytes());
    small_tuple(&mut out, &[vec![b'N'], int_constant]);
    small_tuple(&mut out, &[string_item("print")]);
    small_tuple(&mut out, &[string_item("x")]);
    bytes_object(&mut out, &[0x20]);
    short_ascii(&mut out, "demo.py");
    short_ascii(&mut out, "demo");
    short_ascii(&mut out, "demo");
    out.extend_from_slice(&1i32.to_le_bytes());
    bytes_object(&mut out, &[0x80]);
    bytes_object(&mut out, &[]);
    out
}

struct LuaWriter {
    bytes: Vec<u8>,
}

impl LuaWriter {
    fn new() -> Self {
        Self { bytes: Vec::new() }
    }

    fn u8(&mut self, value: u8) {
        self.bytes.push(value);
    }

    fn u32(&mut self, value: u32) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn i32(&mut self, value: i32) {
        self.u32(value as u32);
    }

    fn u64(&mut self, value: u64) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn f64(&mut self, value: f64) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn string(&mut self, value: &[u8]) {
        self.u64((value.len() + 1) as u64);
        self.bytes.extend_from_slice(value);
        self.u8(0);
    }
}

fn lua_51(number: f64, text: &str) -> Vec<u8> {
    let mut out = LuaWriter::new();
    out.bytes.extend_from_slice(b"\x1bLua");
    out.u8(0x51);
    out.u8(0);
    out.u8(1);
    out.u8(4);
    out.u8(8);
    out.u8(4);
    out.u8(8);
    out.u8(0);
    out.string(b"main.lua");
    out.i32(1);
    out.i32(2);
    out.u8(0);
    out.u8(1);
    out.u8(0);
    out.u8(2);
    out.i32(1);
    out.u32(0x0000_4001);
    out.i32(2);
    out.u8(3);
    out.f64(number);
    out.u8(4);
    out.string(text.as_bytes());
    out.i32(0);
    out.i32(1);
    out.i32(1);
    out.i32(1);
    out.string(b"x");
    out.i32(0);
    out.i32(1);
    out.i32(1);
    out.string(b"_ENV");
    out.bytes
}

fn push_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn dotnet_dll(method_name: &str, version: [u16; 4], return_int: bool) -> Vec<u8> {
    let mut strings = vec![0u8];
    let mut blobs = vec![0u8];
    let mut guids = Vec::new();
    let mut add_string = |text: &str| -> u16 {
        let index = u16::try_from(strings.len()).unwrap();
        strings.extend_from_slice(text.as_bytes());
        strings.push(0);
        index
    };
    let mut add_blob = |bytes: &[u8]| -> u16 {
        let index = u16::try_from(blobs.len()).unwrap();
        blobs.push(u8::try_from(bytes.len()).unwrap());
        blobs.extend_from_slice(bytes);
        index
    };
    let module_name = add_string("Demo.dll");
    guids.extend_from_slice(&[
        0x78, 0x56, 0x34, 0x12, 0xbc, 0x9a, 0xde, 0xf0, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77,
        0x88,
    ]);
    let type_name = add_string("Program");
    let type_ns = add_string("Demo");
    let field_name = add_string("Counter");
    let field_sig = add_blob(&[0x06, 0x08]);
    let method_name_idx = add_string(method_name);
    let method_sig = add_blob(if return_int {
        &[0x00, 0x00, 0x08]
    } else {
        &[0x00, 0x00, 0x01]
    });
    let assembly_name = add_string("DemoAssembly");

    let mut tables = Vec::new();
    push_u32(&mut tables, 0);
    tables.push(2);
    tables.push(0);
    tables.push(0);
    tables.push(1);
    let valid: u64 = (1 << 0) | (1 << 2) | (1 << 4) | (1 << 6) | (1 << 32);
    push_u64(&mut tables, valid);
    push_u64(&mut tables, 0);
    for rows in [1u32, 1, 1, 1, 1] {
        push_u32(&mut tables, rows);
    }
    // Module
    push_u16(&mut tables, 0);
    push_u16(&mut tables, module_name);
    push_u16(&mut tables, 1);
    push_u16(&mut tables, 0);
    push_u16(&mut tables, 0);
    // TypeDef
    push_u32(&mut tables, 0x0010_0001);
    push_u16(&mut tables, type_name);
    push_u16(&mut tables, type_ns);
    push_u16(&mut tables, 0);
    push_u16(&mut tables, 1);
    push_u16(&mut tables, 1);
    // Field
    push_u16(&mut tables, 0x0016);
    push_u16(&mut tables, field_name);
    push_u16(&mut tables, field_sig);
    // MethodDef
    push_u32(&mut tables, 0x1234);
    push_u16(&mut tables, 0);
    push_u16(&mut tables, 0x0096);
    push_u16(&mut tables, method_name_idx);
    push_u16(&mut tables, method_sig);
    push_u16(&mut tables, 1);
    // Assembly
    push_u32(&mut tables, 0x8004);
    for value in version {
        push_u16(&mut tables, value);
    }
    push_u32(&mut tables, 0);
    push_u16(&mut tables, 0);
    push_u16(&mut tables, assembly_name);
    push_u16(&mut tables, 0);

    let us = [0u8];
    let streams: [(&str, &[u8]); 5] = [
        ("#~", &tables),
        ("#Strings", &strings),
        ("#US", &us),
        ("#GUID", &guids),
        ("#Blob", &blobs),
    ];
    let version_bytes = b"v4.0.30319\0\0";
    let fixed_header = 16 + version_bytes.len() + 4;
    let mut header_size = fixed_header;
    for (name, _) in streams {
        header_size += 8 + name.len() + 1;
        header_size = (header_size + 3) & !3;
    }
    let mut entries = Vec::new();
    let mut cursor = header_size;
    for (name, data) in streams {
        cursor = (cursor + 3) & !3;
        entries.push((name, cursor, data));
        cursor += data.len();
    }
    let mut metadata = Vec::new();
    push_u32(&mut metadata, 0x424a_5342);
    push_u16(&mut metadata, 1);
    push_u16(&mut metadata, 1);
    push_u32(&mut metadata, 0);
    push_u32(&mut metadata, version_bytes.len() as u32);
    metadata.extend_from_slice(version_bytes);
    push_u16(&mut metadata, 0);
    push_u16(&mut metadata, streams.len() as u16);
    for (name, offset, data) in &entries {
        push_u32(&mut metadata, *offset as u32);
        push_u32(&mut metadata, data.len() as u32);
        metadata.extend_from_slice(name.as_bytes());
        metadata.push(0);
        while metadata.len() % 4 != 0 {
            metadata.push(0);
        }
    }
    for (_, offset, data) in entries {
        metadata.resize(offset, 0);
        metadata.extend_from_slice(data);
    }

    let section_rva = 0x2000u32;
    let mut cli = Vec::new();
    push_u32(&mut cli, 72);
    push_u16(&mut cli, 2);
    push_u16(&mut cli, 5);
    push_u32(&mut cli, section_rva + 72);
    push_u32(&mut cli, metadata.len() as u32);
    push_u32(&mut cli, 1);
    push_u32(&mut cli, 0x0600_0001);
    cli.resize(72, 0);
    let mut section_data = cli;
    section_data.extend_from_slice(&metadata);

    let mut file = vec![0u8; 0x200];
    file[0..2].copy_from_slice(b"MZ");
    file[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
    file[0x80..0x84].copy_from_slice(b"PE\0\0");
    let coff = 0x84usize;
    write_u16_at(&mut file, coff, 0x14c);
    write_u16_at(&mut file, coff + 2, 1);
    write_u16_at(&mut file, coff + 16, 0xe0);
    write_u16_at(&mut file, coff + 18, 0x2102);
    let optional = 0x98usize;
    write_u16_at(&mut file, optional, 0x10b);
    write_u32_at(&mut file, optional + 92, 16);
    let cli_dir = optional + 96 + 14 * 8;
    write_u32_at(&mut file, cli_dir, section_rva);
    write_u32_at(&mut file, cli_dir + 4, 72);
    let section_table = optional + 0xe0;
    file[section_table..section_table + 8].copy_from_slice(b".text\0\0\0");
    write_u32_at(&mut file, section_table + 8, section_data.len() as u32);
    write_u32_at(&mut file, section_table + 12, section_rva);
    write_u32_at(&mut file, section_table + 16, section_data.len() as u32);
    write_u32_at(&mut file, section_table + 20, 0x200);
    file.extend_from_slice(&section_data);
    file
}

fn write_u16_at(out: &mut [u8], offset: usize, value: u16) {
    out[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

fn write_u32_at(out: &mut [u8], offset: usize, value: u32) {
    out[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

#[test]
fn compares_bytecode_and_dotnet_formats_semantically() {
    let dir = tempfile::tempdir().unwrap();
    let (pyc_old, pyc_new) = write_pair(
        &dir,
        "old.pyc",
        "new.pyc",
        &pyc_311(&[0x64, 0x00], 1),
        &pyc_311(&[0x64, 0x01], 2),
    );
    let report = engine().compare(&pyc_old, &pyc_new).unwrap();
    assert_eq!(report.status, DiffStatus::Different);
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    assert_eq!(report.left.kind, FileKind::Pyc);
    assert_eq!(report.right.kind, FileKind::Pyc);
    match &report.root.body {
        DiffBody::Structured(diff) => {
            assert_eq!(diff.format, "pyc");
            assert!(diff.changes.iter().any(|change| {
                change.path == "$.code.constants.digest" || change.path == "$.code.code.digest"
            }));
        }
        other => panic!("expected structured pyc diff, got {other:?}"),
    }
    assert_eq!(
        engine().compare(&pyc_old, &pyc_old).unwrap().status,
        DiffStatus::Equal
    );

    let (lua_old, lua_new) = write_pair(
        &dir,
        "old.luac",
        "new.luac",
        &lua_51(1.5, "alpha"),
        &lua_51(2.5, "beta"),
    );
    let report = engine().compare(&lua_old, &lua_new).unwrap();
    assert_eq!(report.status, DiffStatus::Different);
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    assert_eq!(report.left.kind, FileKind::LuaBytecode);
    match &report.root.body {
        DiffBody::Structured(diff) => {
            assert_eq!(diff.format, "lua-bytecode");
            assert!(
                diff.changes
                    .iter()
                    .any(|change| change.path.starts_with("$.main.constants"))
            );
        }
        other => panic!("expected structured Lua diff, got {other:?}"),
    }
    assert_eq!(
        engine().compare(&lua_old, &lua_old).unwrap().status,
        DiffStatus::Equal
    );

    let (dotnet_old, dotnet_new) = write_pair(
        &dir,
        "old.dll",
        "new.dll",
        &dotnet_dll("Run", [1, 0, 0, 0], false),
        &dotnet_dll("RunFast", [1, 1, 0, 0], true),
    );
    let report = engine().compare(&dotnet_old, &dotnet_new).unwrap();
    assert_eq!(report.status, DiffStatus::Different);
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    assert_eq!(report.left.kind, FileKind::DotNetMetadata);
    match &report.root.body {
        DiffBody::Structured(diff) => {
            assert_eq!(diff.format, "dotnet-metadata");
            assert!(diff.changes.iter().any(|change| {
                change.path == "$.methods[0].name"
                    || change.path == "$.assembly.version"
                    || change.path == "$.methods[0].signature.return_type"
            }));
        }
        other => panic!("expected structured .NET diff, got {other:?}"),
    }
    assert_eq!(
        engine().compare(&dotnet_old, &dotnet_old).unwrap().status,
        DiffStatus::Equal
    );
}

#[test]
fn bytecode_and_dotnet_work_in_lazy_mode() {
    let dir = tempfile::tempdir().unwrap();
    let (pyc_old, pyc_new) = write_pair(
        &dir,
        "old.pyc",
        "new.pyc",
        &pyc_311(&[0x64, 0x00], 1),
        &pyc_311(&[0x64, 0x01], 2),
    );
    let (lua_old, lua_new) = write_pair(
        &dir,
        "old.luac",
        "new.luac",
        &lua_51(1.5, "alpha"),
        &lua_51(2.5, "beta"),
    );
    let (dotnet_old, dotnet_new) = write_pair(
        &dir,
        "old.dll",
        "new.dll",
        &dotnet_dll("Run", [1, 0, 0, 0], false),
        &dotnet_dll("RunFast", [1, 1, 0, 0], true),
    );
    for (old, new, format) in [
        (&pyc_old, &pyc_new, "pyc"),
        (&lua_old, &lua_new, "lua-bytecode"),
        (&dotnet_old, &dotnet_new, "dotnet-metadata"),
    ] {
        let report = lazy_engine().compare(old, new).unwrap();
        assert_eq!(report.status, DiffStatus::Different, "{format}");
        assert!(
            report.warnings.is_empty(),
            "{format}: {:?}",
            report.warnings
        );
        match &report.root.body {
            DiffBody::Structured(diff) => assert_eq!(diff.format, format),
            other => panic!("expected structured {format} diff in lazy mode, got {other:?}"),
        }
    }
}

#[test]
fn malformed_bytecode_and_dotnet_fallback_to_binary() {
    let dir = tempfile::tempdir().unwrap();

    let mut bad_pyc_left = pyc_311(&[0x64, 0x00], 1);
    bad_pyc_left.truncate(bad_pyc_left.len() - 5);
    let mut bad_pyc_right = pyc_311(&[0x64, 0x01], 2);
    bad_pyc_right.truncate(bad_pyc_right.len() - 7);
    let (old_pyc, new_pyc) = write_pair(
        &dir,
        "bad-old.pyc",
        "bad-new.pyc",
        &bad_pyc_left,
        &bad_pyc_right,
    );
    let report = engine().compare(&old_pyc, &new_pyc).unwrap();
    assert_eq!(report.status, DiffStatus::Different);
    assert!(matches!(report.root.body, DiffBody::Binary(_)));
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains("falling back to binary diff")),
        "{:?}",
        report.warnings
    );

    let bad_lua_left = b"\x1bLua\x51\x00\x01\x04\x08\x04\x08\x00truncated".to_vec();
    let bad_lua_right = b"\x1bLua\x51\x00\x01\x04\x08\x04\x08\x00different".to_vec();
    let (old_lua, new_lua) = write_pair(
        &dir,
        "bad-old.luac",
        "bad-new.luac",
        &bad_lua_left,
        &bad_lua_right,
    );
    let report = engine().compare(&old_lua, &new_lua).unwrap();
    assert_eq!(report.status, DiffStatus::Different);
    assert!(matches!(report.root.body, DiffBody::Binary(_)));
    assert!(
        report
            .warnings
            .iter()
            .any(|warning| warning.contains("falling back to binary diff")),
        "{:?}",
        report.warnings
    );

    let valid_dotnet = dotnet_dll("Run", [1, 0, 0, 0], false);
    let mut bad_dotnet = valid_dotnet.clone();
    let bsjb = bad_dotnet
        .windows(4)
        .position(|window| window == b"BSJB")
        .unwrap();
    bad_dotnet[bsjb] = b'X';
    bad_dotnet[bsjb + 3] = b'Y';
    let (old_dotnet, new_dotnet) =
        write_pair(&dir, "old.dll", "bad.dll", &valid_dotnet, &bad_dotnet);
    let report = engine().compare(&old_dotnet, &new_dotnet).unwrap();
    assert_eq!(report.status, DiffStatus::Different);
    assert_eq!(report.right.kind, FileKind::DotNetMetadata);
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
