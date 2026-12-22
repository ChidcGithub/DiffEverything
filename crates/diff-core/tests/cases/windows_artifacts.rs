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

fn put16(buf: &mut [u8], pos: usize, value: u16) {
    buf[pos..pos + 2].copy_from_slice(&value.to_le_bytes());
}

fn put32(buf: &mut [u8], pos: usize, value: u32) {
    buf[pos..pos + 4].copy_from_slice(&value.to_le_bytes());
}

fn put64(buf: &mut [u8], pos: usize, value: u64) {
    buf[pos..pos + 8].copy_from_slice(&value.to_le_bytes());
}

fn utf16le(value: &str) -> Vec<u8> {
    value
        .encode_utf16()
        .flat_map(|unit| unit.to_le_bytes())
        .collect()
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = if crc & 1 != 0 { 0xEDB8_8320 } else { 0 };
            crc = (crc >> 1) ^ mask;
        }
    }
    !crc
}

// ---------------------------------------------------------------------------
// Minimal REGF hive: one root key with one REG_SZ value.
// ---------------------------------------------------------------------------

fn regf_alloc(data: &mut Vec<u8>, payload: &[u8]) -> u32 {
    let start = data.len();
    let total = (4 + payload.len() + 7) & !7;
    let mut cell = vec![0u8; total];
    cell[0..4].copy_from_slice(&(-(total as i32)).to_le_bytes());
    cell[4..4 + payload.len()].copy_from_slice(payload);
    data.extend_from_slice(&cell);
    start as u32
}

fn regf_file(setting: &str) -> Vec<u8> {
    let mut data = vec![0u8; 32];
    data[0..4].copy_from_slice(b"hbin");
    put32(&mut data, 8, 4096);
    let string_data = utf16le(&format!("{setting}\0"));
    let data_offset = regf_alloc(&mut data, &string_data);

    let name = b"Setting";
    let mut vk = vec![0u8; 20 + name.len()];
    vk[0..2].copy_from_slice(b"vk");
    put16(&mut vk, 2, name.len() as u16);
    put32(&mut vk, 4, string_data.len() as u32);
    put32(&mut vk, 8, data_offset);
    put32(&mut vk, 12, 1);
    put16(&mut vk, 16, 1);
    vk[20..].copy_from_slice(name);
    let vk_offset = regf_alloc(&mut data, &vk);

    let value_list_offset = regf_alloc(&mut data, &vk_offset.to_le_bytes());

    let root_name = b"ROOT";
    let mut nk = vec![0u8; 76 + root_name.len()];
    nk[0..2].copy_from_slice(b"nk");
    put16(&mut nk, 2, 0x20);
    put64(&mut nk, 4, 116_444_736_000_000_000);
    put32(&mut nk, 16, u32::MAX);
    put32(&mut nk, 20, 0);
    put32(&mut nk, 28, u32::MAX);
    put32(&mut nk, 32, u32::MAX);
    put32(&mut nk, 36, 1);
    put32(&mut nk, 40, value_list_offset);
    put32(&mut nk, 44, u32::MAX);
    put32(&mut nk, 48, u32::MAX);
    put16(&mut nk, 72, root_name.len() as u16);
    nk[76..].copy_from_slice(root_name);
    let root_offset = regf_alloc(&mut data, &nk);

    let remaining = 4096usize.saturating_sub(data.len());
    if remaining >= 8 {
        let mut filler = vec![0u8; remaining];
        filler[0..4].copy_from_slice(&(remaining as i32).to_le_bytes());
        data.extend_from_slice(&filler);
    }

    let mut file = vec![0u8; 4096 + 4096];
    file[0..4].copy_from_slice(b"regf");
    put32(&mut file, 0x04, 3);
    put32(&mut file, 0x08, 3);
    put64(&mut file, 0x0C, 116_444_736_000_000_000);
    put32(&mut file, 0x14, 1);
    put32(&mut file, 0x18, 5);
    put32(&mut file, 0x20, 1);
    put32(&mut file, 0x24, root_offset);
    put32(&mut file, 0x28, 4096);
    put32(&mut file, 0x2C, 1);
    let file_name = utf16le("SYSTEM");
    file[0x30..0x30 + file_name.len()].copy_from_slice(&file_name);
    let mut checksum = 0u32;
    for chunk in file[..0x1FC].as_chunks::<4>().0 {
        checksum ^= u32::from_le_bytes(*chunk);
    }
    put32(&mut file, 0x1FC, checksum);
    file[4096..8192].copy_from_slice(&data);
    file
}

// ---------------------------------------------------------------------------
// Minimal Shell Link with one Unicode argument string.
// ---------------------------------------------------------------------------

fn lnk_file(arguments: &str) -> Vec<u8> {
    const CLSID: [u8; 16] = [
        0x01, 0x14, 0x02, 0x00, 0, 0, 0, 0, 0xC0, 0, 0, 0, 0, 0, 0, 0x46,
    ];
    let mut file = vec![0u8; 0x4C];
    put32(&mut file, 0, 0x4C);
    file[4..20].copy_from_slice(&CLSID);
    put32(&mut file, 0x14, 0x20 | 0x80); // HasArguments | IsUnicode
    put32(&mut file, 0x18, 0x20);
    put64(&mut file, 0x1C, 116_444_736_000_000_000);
    put32(&mut file, 0x34, 512);
    put32(&mut file, 0x3C, 1);
    let units: Vec<u16> = arguments.encode_utf16().collect();
    file.extend_from_slice(&(units.len() as u16).to_le_bytes());
    for unit in units {
        file.extend_from_slice(&unit.to_le_bytes());
    }
    file.extend_from_slice(&[0, 0, 0, 0]);
    file
}

// ---------------------------------------------------------------------------
// Minimal EVTX file with one direct-fragment BinXML event record.
// ---------------------------------------------------------------------------

struct XmlBuilder {
    code: Vec<u8>,
    patches: Vec<(usize, u32)>,
}

impl XmlBuilder {
    fn new() -> Self {
        Self {
            code: vec![0x0F, 0x01, 0x01, 0x00],
            patches: Vec::new(),
        }
    }

    fn inline_name(&mut self, name: &str) -> u32 {
        let units: Vec<u16> = name.encode_utf16().collect();
        let relative = self.code.len() as u32;
        let mut encoded = vec![0u8; 8 + units.len() * 2 + 2];
        put16(&mut encoded, 6, units.len() as u16);
        for (index, unit) in units.iter().enumerate() {
            encoded[8 + index * 2..8 + index * 2 + 2].copy_from_slice(&unit.to_le_bytes());
        }
        self.code.extend_from_slice(&encoded);
        relative
    }

    fn open(&mut self, name: &str, with_attrs: bool) {
        self.code.push(if with_attrs { 0x41 } else { 0x01 });
        self.code.extend_from_slice(&0xFFFFu16.to_le_bytes());
        self.code.extend_from_slice(&0u32.to_le_bytes());
        let field_pos = self.code.len();
        self.code.extend_from_slice(&0u32.to_le_bytes());
        if with_attrs {
            self.code.extend_from_slice(&0u32.to_le_bytes());
        }
        let name_rel = self.inline_name(name);
        self.patches.push((field_pos, name_rel));
    }

    fn attribute_literal(&mut self, name: &str, value: &str) {
        self.code.push(0x06);
        let field_pos = self.code.len();
        self.code.extend_from_slice(&0u32.to_le_bytes());
        let name_rel = self.inline_name(name);
        self.patches.push((field_pos, name_rel));
        self.code.push(0x05);
        self.code.push(0x01);
        let units: Vec<u16> = value.encode_utf16().collect();
        self.code
            .extend_from_slice(&(units.len() as u16).to_le_bytes());
        for unit in units {
            self.code.extend_from_slice(&unit.to_le_bytes());
        }
    }

    fn text_literal(&mut self, value: &str) {
        self.code.push(0x05);
        self.code.push(0x01);
        let units: Vec<u16> = value.encode_utf16().collect();
        self.code
            .extend_from_slice(&(units.len() as u16).to_le_bytes());
        for unit in units {
            self.code.extend_from_slice(&unit.to_le_bytes());
        }
    }

    fn close_start(&mut self) {
        self.code.push(0x02);
    }

    fn close_empty(&mut self) {
        self.code.push(0x03);
    }

    fn end(&mut self) {
        self.code.push(0x04);
    }

    fn finish(mut self) -> (Vec<u8>, Vec<(usize, u32)>) {
        self.code.push(0x00);
        (self.code, self.patches)
    }
}

fn evtx_file(message: &str) -> Vec<u8> {
    let mut xml = XmlBuilder::new();
    xml.open("Event", false);
    xml.close_start();
    xml.open("System", false);
    xml.close_start();
    xml.open("Provider", true);
    xml.attribute_literal("Name", "TestProvider");
    xml.close_empty();
    xml.open("EventID", false);
    xml.close_start();
    xml.text_literal("100");
    xml.end();
    xml.open("Level", false);
    xml.close_start();
    xml.text_literal("4");
    xml.end();
    xml.open("Channel", false);
    xml.close_start();
    xml.text_literal("Application");
    xml.end();
    xml.open("Computer", false);
    xml.close_start();
    xml.text_literal("HOST");
    xml.end();
    xml.end();
    xml.open("EventData", false);
    xml.close_start();
    xml.open("Data", true);
    xml.attribute_literal("Name", "Message");
    xml.close_start();
    xml.text_literal(message);
    xml.end();
    xml.end();
    xml.end();
    let (binxml, patches) = xml.finish();

    let mut chunk = vec![0u8; 65536];
    let offset = 0x200usize;
    let binxml_start = offset + 24;
    let mut padded = binxml.clone();
    while (24 + padded.len() + 4) % 4 != 0 {
        padded.push(0);
    }
    let record_size = 24 + padded.len() + 4;
    put32(&mut chunk, offset, 0x0000_2A2A);
    put32(&mut chunk, offset + 4, record_size as u32);
    put64(&mut chunk, offset + 8, 1);
    put64(&mut chunk, offset + 16, 116_444_736_000_000_000);
    chunk[binxml_start..binxml_start + padded.len()].copy_from_slice(&padded);
    for (field_pos, name_rel) in patches {
        put32(
            &mut chunk,
            binxml_start + field_pos,
            (binxml_start + name_rel as usize) as u32,
        );
    }
    put32(&mut chunk, offset + record_size - 4, record_size as u32);
    let free_space = offset + record_size;

    chunk[0..8].copy_from_slice(b"ElfChnk\0");
    put64(&mut chunk, 8, 1);
    put64(&mut chunk, 16, 1);
    put64(&mut chunk, 24, offset as u64);
    put64(&mut chunk, 32, offset as u64);
    put32(&mut chunk, 40, 128);
    put32(&mut chunk, 44, (offset + 24) as u32);
    put32(&mut chunk, 48, free_space as u32);
    let data_checksum = crc32(&chunk[512..free_space]);
    put32(&mut chunk, 52, data_checksum);
    let mut header_bytes = Vec::new();
    header_bytes.extend_from_slice(&chunk[..120]);
    header_bytes.extend_from_slice(&chunk[128..512]);
    put32(&mut chunk, 124, crc32(&header_bytes));

    let mut file = vec![0u8; 4096];
    file[0..8].copy_from_slice(b"ElfFile\0");
    put64(&mut file, 24, 2);
    put32(&mut file, 32, 128);
    put16(&mut file, 36, 1);
    put16(&mut file, 38, 3);
    put16(&mut file, 40, 4096);
    put16(&mut file, 42, 1);
    let file_checksum = crc32(&file[..120]);
    put32(&mut file, 124, file_checksum);
    file.extend_from_slice(&chunk);
    file
}

fn assert_windows_case(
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
    assert_eq!(
        diff_core::detect::detect_file(&left).label(),
        expected_format,
        "{name} detection"
    );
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
    assert!(
        matches!(equal.root.body, DiffBody::Equal(_)),
        "{name}: self compare body {:?}",
        equal.root.body
    );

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
fn compares_regf_lnk_and_evtx_semantically_and_lazily() {
    let dir = tempfile::tempdir().unwrap();

    let hive_old = regf_file("old-value");
    let hive_new = regf_file("new-value");
    let malformed_hive_old = hive_old[..4096 + 100].to_vec();
    let mut malformed_hive_new = malformed_hive_old.clone();
    malformed_hive_new[4096 + 50] ^= 0xFF;
    assert_windows_case(
        dir.path(),
        "hive.hiv",
        &hive_old,
        &hive_new,
        &malformed_hive_old,
        &malformed_hive_new,
        "regf",
    );

    let lnk_old = lnk_file("--old");
    let lnk_new = lnk_file("--new");
    let malformed_lnk_old = lnk_old[..30].to_vec();
    let malformed_lnk_new = lnk_old[..31].to_vec();
    assert_windows_case(
        dir.path(),
        "shortcut.lnk",
        &lnk_old,
        &lnk_new,
        &malformed_lnk_old,
        &malformed_lnk_new,
        "lnk",
    );

    let evtx_old = evtx_file("old message");
    let evtx_new = evtx_file("new message");
    let malformed_evtx_old = evtx_old[..4096 + 100].to_vec();
    let mut malformed_evtx_new = malformed_evtx_old.clone();
    malformed_evtx_new[4096 + 50] ^= 0xFF;
    assert_windows_case(
        dir.path(),
        "System.evtx",
        &evtx_old,
        &evtx_new,
        &malformed_evtx_old,
        &malformed_evtx_new,
        "evtx",
    );
}
