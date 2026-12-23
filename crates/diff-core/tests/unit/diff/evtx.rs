//! Unit tests for the Windows Event Log (EVTX) parser with synthesized files.
use super::*;

#[allow(clippy::duplicate_mod)]
#[path = "../../support/malicious.rs"]
mod malicious;
use crate::detect::detect_bytes;
use crate::model::FileKind;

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

fn name_struct(name: &str) -> Vec<u8> {
    let units: Vec<u16> = name.encode_utf16().collect();
    let mut out = vec![0u8; 8 + units.len() * 2 + 2];
    put16(&mut out, 6, units.len() as u16);
    for (index, unit) in units.iter().enumerate() {
        out[8 + index * 2..8 + index * 2 + 2].copy_from_slice(&unit.to_le_bytes());
    }
    out
}

struct TemplateData {
    code: Vec<u8>,
    name_patches: Vec<(usize, u32)>,
}

struct TemplateBuilder {
    code: Vec<u8>,
    name_patches: Vec<(usize, u32)>,
}

impl TemplateBuilder {
    fn new() -> Self {
        Self {
            code: vec![0x0F, 0x01, 0x01, 0x00],
            name_patches: Vec::new(),
        }
    }

    fn inline_name(&mut self, name: &str) -> u32 {
        let relative = self.code.len() as u32;
        self.code.extend_from_slice(&name_struct(name));
        relative
    }

    fn open(&mut self, name: &str, with_attributes: bool) {
        let token = if with_attributes { 0x41 } else { 0x01 };
        self.code.push(token);
        self.code.extend_from_slice(&0xFFFFu16.to_le_bytes());
        self.code.extend_from_slice(&0u32.to_le_bytes());
        let field_pos = self.code.len();
        self.code.extend_from_slice(&0u32.to_le_bytes());
        if with_attributes {
            self.code.extend_from_slice(&0u32.to_le_bytes());
        }
        let name_rel = self.inline_name(name);
        self.name_patches.push((field_pos, name_rel));
    }

    fn attribute_header(&mut self, name: &str) {
        self.code.push(0x06);
        let field_pos = self.code.len();
        self.code.extend_from_slice(&0u32.to_le_bytes());
        let name_rel = self.inline_name(name);
        self.name_patches.push((field_pos, name_rel));
    }

    fn attribute_literal(&mut self, name: &str, value: &str) {
        self.attribute_header(name);
        self.code.push(0x05);
        self.code.push(0x01);
        let units: Vec<u16> = value.encode_utf16().collect();
        self.code
            .extend_from_slice(&(units.len() as u16).to_le_bytes());
        for unit in units {
            self.code.extend_from_slice(&unit.to_le_bytes());
        }
    }

    fn attribute_substitution(&mut self, name: &str, index: u16, type_id: u8) {
        self.attribute_header(name);
        self.code.push(0x0D);
        self.code.extend_from_slice(&index.to_le_bytes());
        self.code.push(type_id);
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

    fn text_substitution(&mut self, index: u16, type_id: u8) {
        self.code.push(0x0D);
        self.code.extend_from_slice(&index.to_le_bytes());
        self.code.push(type_id);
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

    fn finish(mut self) -> TemplateData {
        self.code.push(0x00);
        TemplateData {
            code: self.code,
            name_patches: self.name_patches,
        }
    }
}

fn build_template() -> TemplateData {
    let mut t = TemplateBuilder::new();
    t.open("Event", true);
    t.attribute_literal(
        "xmlns",
        "http://schemas.microsoft.com/win/2004/08/events/event",
    );
    t.close_start();

    t.open("System", false);
    t.close_start();
    t.open("Provider", true);
    t.attribute_substitution("Name", 0, 0x01);
    t.attribute_substitution("Guid", 1, 0x0F);
    t.close_empty();
    t.open("EventID", false);
    t.close_start();
    t.text_substitution(2, 0x06);
    t.end();
    t.open("Level", false);
    t.close_start();
    t.text_substitution(3, 0x04);
    t.end();
    t.open("Task", false);
    t.close_start();
    t.text_substitution(4, 0x06);
    t.end();
    t.open("Opcode", false);
    t.close_start();
    t.text_substitution(5, 0x04);
    t.end();
    t.open("Keywords", false);
    t.close_start();
    t.text_substitution(6, 0x15);
    t.end();
    t.open("TimeCreated", true);
    t.attribute_substitution("SystemTime", 7, 0x11);
    t.close_empty();
    t.open("EventRecordID", false);
    t.close_start();
    t.text_substitution(8, 0x0A);
    t.end();
    t.open("Correlation", true);
    t.attribute_substitution("ActivityID", 9, 0x0F);
    t.attribute_substitution("RelatedActivityID", 10, 0x0F);
    t.close_empty();
    t.open("Execution", true);
    t.attribute_substitution("ProcessID", 11, 0x08);
    t.attribute_substitution("ThreadID", 12, 0x08);
    t.close_empty();
    t.open("Channel", false);
    t.close_start();
    t.text_substitution(13, 0x01);
    t.end();
    t.open("Computer", false);
    t.close_start();
    t.text_substitution(14, 0x01);
    t.end();
    t.open("Security", true);
    t.attribute_substitution("UserID", 15, 0x13);
    t.close_empty();
    t.end();

    t.open("EventData", false);
    t.close_start();
    for (name, index, type_id) in [
        ("StringVal", 16u16, 0x01u8),
        ("NumberVal", 17, 0x08),
        ("HexVal", 18, 0x14),
        ("GuidVal", 19, 0x0F),
        ("TimeVal", 20, 0x11),
        ("AnsiVal", 21, 0x02),
        ("MultiVal", 22, 0x81),
    ] {
        t.open("Data", true);
        t.attribute_literal("Name", name);
        t.close_start();
        t.text_substitution(index, type_id);
        t.end();
    }
    t.open("Data", true);
    t.attribute_literal("Name", "Literal");
    t.close_start();
    t.text_literal("literal-text");
    t.end();
    t.end();

    t.open("UserData", false);
    t.close_start();
    t.open("EventXML", false);
    t.close_start();
    t.open("Param1", false);
    t.close_start();
    t.text_substitution(23, 0x01);
    t.end();
    t.open("Nested", false);
    t.close_start();
    t.open("Param2", false);
    t.close_start();
    t.text_substitution(24, 0x07);
    t.end();
    t.end();
    t.end();
    t.end();
    t.end();
    t.end();
    t.finish()
}

struct InlineTemplateBuilder {
    code: Vec<u8>,
}

impl InlineTemplateBuilder {
    fn new() -> Self {
        Self {
            code: vec![0x0F, 0x01, 0x01, 0x00],
        }
    }

    fn open(&mut self, name: &str, with_attributes: bool) {
        let token = if with_attributes { 0x41 } else { 0x01 };
        self.code.push(token);
        self.code.extend_from_slice(&0xFFFFu16.to_le_bytes());
        self.code.extend_from_slice(&0u32.to_le_bytes());
        self.code.extend_from_slice(&u32::MAX.to_le_bytes());
        if with_attributes {
            self.code.extend_from_slice(&0u32.to_le_bytes());
        }
        self.code.extend_from_slice(&name_struct(name));
    }

    fn attribute_header(&mut self, name: &str) {
        self.code.push(0x06);
        self.code.extend_from_slice(&u32::MAX.to_le_bytes());
        self.code.extend_from_slice(&name_struct(name));
    }

    fn attribute_literal(&mut self, name: &str, value: &str) {
        self.attribute_header(name);
        self.code.push(0x05);
        self.code.push(0x01);
        let units: Vec<u16> = value.encode_utf16().collect();
        self.code
            .extend_from_slice(&(units.len() as u16).to_le_bytes());
        for unit in units {
            self.code.extend_from_slice(&unit.to_le_bytes());
        }
    }

    fn text_substitution(&mut self, index: u16, type_id: u8) {
        self.code.push(0x0D);
        self.code.extend_from_slice(&index.to_le_bytes());
        self.code.push(type_id);
    }

    fn close_start(&mut self) {
        self.code.push(0x02);
    }

    fn end(&mut self) {
        self.code.push(0x04);
    }

    fn finish(mut self) -> TemplateData {
        self.code.push(0x00);
        TemplateData {
            code: self.code,
            name_patches: Vec::new(),
        }
    }
}

fn build_nested_binxml_evtx() -> Vec<u8> {
    let mut chunk = vec![0u8; 65536];
    let record_offset = 0x200usize;

    let mut outer = InlineTemplateBuilder::new();
    outer.open("Event", true);
    outer.attribute_literal(
        "xmlns",
        "http://schemas.microsoft.com/win/2004/08/events/event",
    );
    outer.attribute_literal("xmlns:p", "urn:outer");
    outer.close_start();
    outer.open("EventData", false);
    outer.close_start();
    outer.open("Data", true);
    outer.attribute_literal("Name", "Nested");
    outer.close_start();
    outer.text_substitution(0, 0x21);
    outer.end();
    outer.open("Data", true);
    outer.attribute_literal("Name", "Numbers");
    outer.close_start();
    outer.text_substitution(1, 0x86);
    outer.end();
    outer.end();
    outer.end();
    let outer_template = outer.finish();

    let mut inner = InlineTemplateBuilder::new();
    inner.open("Inner", true);
    inner.attribute_literal("xmlns:p", "urn:nested");
    inner.close_start();
    inner.open("p:Value", false);
    inner.close_start();
    inner.text_substitution(0, 0x01);
    inner.end();
    inner.end();
    let inner_template = inner.finish();

    let inner_values = vec![(0x01u8, utf16le("inner-value"))];
    let inner_substitutions = encode_substitutions(&inner_values);
    let substitutions_pos = record_offset + 38 + 24 + outer_template.code.len();
    let values_start = substitutions_pos + 4 + 4 * 2;
    let nested_template_offset = (values_start + 4 + 10) as u32;
    let mut nested_fragment = Vec::new();
    nested_fragment.extend_from_slice(&[0x0F, 0x01, 0x01, 0x00]);
    nested_fragment.push(0x0C);
    nested_fragment.push(0x01);
    nested_fragment.extend_from_slice(&1u32.to_le_bytes());
    nested_fragment.extend_from_slice(&nested_template_offset.to_le_bytes());
    nested_fragment.extend_from_slice(&0u32.to_le_bytes());
    nested_fragment.extend_from_slice(&[0xBBu8; 16]);
    nested_fragment.extend_from_slice(&(inner_template.code.len() as u32).to_le_bytes());
    nested_fragment.extend_from_slice(&inner_template.code);
    nested_fragment.extend_from_slice(&inner_substitutions);

    let mut number_bytes = Vec::new();
    for number in [1u16, 2, 3] {
        number_bytes.extend_from_slice(&number.to_le_bytes());
    }
    let values = vec![(0x21u8, nested_fragment), (0x86u8, number_bytes)];
    let (record_size, _) = write_binxml_record(
        &mut chunk,
        record_offset,
        5,
        116_444_736_000_000_000,
        &outer_template,
        &[0xCCu8; 16],
        &values,
        None,
    );
    let free_space = record_offset + record_size;
    finalize_chunk(
        &mut chunk,
        5,
        5,
        record_offset,
        record_offset,
        record_offset + 24,
        free_space,
    );
    finalize_file(&chunk)
}

fn build_array_cap_evtx() -> Vec<u8> {
    let mut chunk = vec![0u8; 65536];
    let record_offset = 0x200usize;
    let mut template = InlineTemplateBuilder::new();
    template.open("Event", true);
    template.attribute_literal(
        "xmlns",
        "http://schemas.microsoft.com/win/2004/08/events/event",
    );
    template.close_start();
    template.open("EventData", false);
    template.close_start();
    template.open("Data", true);
    template.attribute_literal("Name", "BigArray");
    template.close_start();
    template.text_substitution(0, 0x84);
    template.end();
    template.end();
    template.end();
    let template = template.finish();
    let values = vec![(0x84u8, vec![1u8; 4097])];
    let (record_size, _) = write_binxml_record(
        &mut chunk,
        record_offset,
        9,
        116_444_736_000_000_000,
        &template,
        &[0xDDu8; 16],
        &values,
        None,
    );
    let free_space = record_offset + record_size;
    finalize_chunk(
        &mut chunk,
        9,
        9,
        record_offset,
        record_offset,
        record_offset + 24,
        free_space,
    );
    finalize_file(&chunk)
}

fn build_malformed_nested_evtx() -> Vec<u8> {
    let mut chunk = vec![0u8; 65536];
    let record_offset = 0x200usize;
    let mut template = InlineTemplateBuilder::new();
    template.open("Event", false);
    template.close_start();
    template.open("EventData", false);
    template.close_start();
    template.open("Data", true);
    template.attribute_literal("Name", "Bad");
    template.close_start();
    template.text_substitution(0, 0x21);
    template.end();
    template.end();
    template.end();
    let template = template.finish();
    let values = vec![(0x21u8, vec![0xFFu8; 4])];
    let (record_size, _) = write_binxml_record(
        &mut chunk,
        record_offset,
        11,
        116_444_736_000_000_000,
        &template,
        &[0xEEu8; 16],
        &values,
        None,
    );
    let free_space = record_offset + record_size;
    finalize_chunk(
        &mut chunk,
        11,
        11,
        record_offset,
        record_offset,
        record_offset + 24,
        free_space,
    );
    finalize_file(&chunk)
}

fn guid_bytes(seed: u8) -> Vec<u8> {
    (0..16)
        .map(|index| seed.wrapping_add(index as u8))
        .collect()
}

fn sid_bytes() -> Vec<u8> {
    vec![1, 1, 0, 0, 0, 0, 0, 5, 18, 0, 0, 0]
}

fn substitution_values(
    record_id: u64,
    provider: &str,
    event_id: u16,
    string_val: &str,
    number_val: u32,
    param1: &str,
    param2: i32,
) -> Vec<(u8, Vec<u8>)> {
    vec![
        (0x01, utf16le(provider)),
        (0x0F, guid_bytes(1)),
        (0x06, event_id.to_le_bytes().to_vec()),
        (0x04, vec![4]),
        (0x06, 0u16.to_le_bytes().to_vec()),
        (0x04, vec![0]),
        (0x15, 0x8020_0000_0000_0000u64.to_le_bytes().to_vec()),
        (0x11, 116_444_736_000_000_000u64.to_le_bytes().to_vec()),
        (0x0A, record_id.to_le_bytes().to_vec()),
        (0x0F, guid_bytes(0x10)),
        (0x0F, guid_bytes(0x20)),
        (0x08, 1234u32.to_le_bytes().to_vec()),
        (0x08, 5678u32.to_le_bytes().to_vec()),
        (0x01, utf16le("Application")),
        (0x01, utf16le("HOST")),
        (0x13, sid_bytes()),
        (0x01, utf16le(string_val)),
        (0x08, number_val.to_le_bytes().to_vec()),
        (0x14, 0x1234_ABCDu32.to_le_bytes().to_vec()),
        (0x0F, guid_bytes(0x30)),
        (0x11, 116_444_736_000_000_000u64.to_le_bytes().to_vec()),
        (0x02, b"ansi-text".to_vec()),
        (0x81, utf16le("one\0two\0\0")),
        (0x01, utf16le(param1)),
        (0x07, param2.to_le_bytes().to_vec()),
    ]
}

fn encode_substitutions(values: &[(u8, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&(values.len() as u32).to_le_bytes());
    for (type_id, bytes) in values {
        out.extend_from_slice(&(bytes.len() as u16).to_le_bytes());
        out.push(*type_id);
        out.push(0);
    }
    for (_, bytes) in values {
        out.extend_from_slice(bytes);
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn write_binxml_record(
    chunk: &mut [u8],
    record_offset: usize,
    record_id: u64,
    written_time: u64,
    template: &TemplateData,
    template_guid: &[u8; 16],
    values: &[(u8, Vec<u8>)],
    resident_template_offset: Option<u32>,
) -> (usize, u32) {
    let template_offset = resident_template_offset.unwrap_or((record_offset + 38) as u32);
    let resident = resident_template_offset.is_none();
    let mut binxml = Vec::new();
    binxml.extend_from_slice(&[0x0F, 0x01, 0x01, 0x00]);
    binxml.push(0x0C);
    binxml.push(0x01);
    binxml.extend_from_slice(&1u32.to_le_bytes());
    binxml.extend_from_slice(&template_offset.to_le_bytes());
    let template_code_start = if resident {
        binxml.extend_from_slice(&0u32.to_le_bytes());
        binxml.extend_from_slice(template_guid);
        binxml.extend_from_slice(&(template.code.len() as u32).to_le_bytes());
        let start = binxml.len();
        binxml.extend_from_slice(&template.code);
        Some(start)
    } else {
        None
    };
    binxml.extend_from_slice(&encode_substitutions(values));
    while (24 + binxml.len() + 4) % 4 != 0 {
        binxml.push(0);
    }
    let record_size = 24 + binxml.len() + 4;
    put32(chunk, record_offset, 0x0000_2A2A);
    put32(chunk, record_offset + 4, record_size as u32);
    put64(chunk, record_offset + 8, record_id);
    put64(chunk, record_offset + 16, written_time);
    chunk[record_offset + 24..record_offset + 24 + binxml.len()].copy_from_slice(&binxml);
    put32(chunk, record_offset + record_size - 4, record_size as u32);
    if let Some(code_start_in_binxml) = template_code_start {
        let template_code_chunk = record_offset + 24 + code_start_in_binxml;
        for (field_pos, name_rel) in &template.name_patches {
            let absolute_name = (template_code_chunk + *name_rel as usize) as u32;
            put32(chunk, template_code_chunk + *field_pos, absolute_name);
        }
    }
    (record_size, template_offset)
}

fn finalize_chunk(
    chunk: &mut [u8],
    first_record_id: u64,
    last_record_id: u64,
    first_offset: usize,
    last_offset: usize,
    last_record_data_offset: usize,
    free_space: usize,
) {
    chunk[0..8].copy_from_slice(b"ElfChnk\0");
    put64(chunk, 8, first_record_id);
    put64(chunk, 16, last_record_id);
    put64(chunk, 24, first_offset as u64);
    put64(chunk, 32, last_offset as u64);
    put32(chunk, 40, 128);
    put32(chunk, 44, last_record_data_offset as u32);
    put32(chunk, 48, free_space as u32);
    let data_checksum = crc32(&chunk[512..free_space]);
    put32(chunk, 52, data_checksum);
    let mut header_bytes = Vec::with_capacity(504);
    header_bytes.extend_from_slice(&chunk[..120]);
    header_bytes.extend_from_slice(&chunk[128..512]);
    let header_checksum = crc32(&header_bytes);
    put32(chunk, 124, header_checksum);
}

fn finalize_file(chunk: &[u8]) -> Vec<u8> {
    let mut file = vec![0u8; 4096];
    file[0..8].copy_from_slice(b"ElfFile\0");
    put64(&mut file, 8, 0);
    put64(&mut file, 16, 0);
    put64(&mut file, 24, 3);
    put32(&mut file, 32, 128);
    put16(&mut file, 36, 1);
    put16(&mut file, 38, 3);
    put16(&mut file, 40, 4096);
    put16(&mut file, 42, 1);
    put32(&mut file, 120, 0);
    let checksum = crc32(&file[..120]);
    put32(&mut file, 124, checksum);
    file.extend_from_slice(chunk);
    file
}

fn build_sample_evtx() -> Vec<u8> {
    let mut chunk = vec![0u8; 65536];
    let template = build_template();
    let template_guid = [0xAAu8; 16];
    let first_offset = 0x200usize;
    let values1 = substitution_values(1, "TestProvider", 400, "alpha", 42, "nested-value", -7);
    let (size1, template_offset) = write_binxml_record(
        &mut chunk,
        first_offset,
        1,
        116_444_736_000_000_000,
        &template,
        &template_guid,
        &values1,
        None,
    );
    let second_offset = first_offset + size1;
    let values2 = substitution_values(2, "TestProvider", 401, "beta", 7, "second", -9);
    let (size2, _) = write_binxml_record(
        &mut chunk,
        second_offset,
        2,
        116_444_736_000_000_000,
        &template,
        &template_guid,
        &values2,
        Some(template_offset),
    );
    let free_space = second_offset + size2;
    finalize_chunk(
        &mut chunk,
        1,
        2,
        first_offset,
        second_offset,
        second_offset + 24,
        free_space,
    );
    finalize_file(&chunk)
}

fn build_unparseable_binxml_evtx() -> Vec<u8> {
    let mut chunk = vec![0u8; 65536];
    let offset = 0x200usize;
    let mut binxml = vec![0x0F, 0x01, 0x01, 0x00, 0x00];
    while (24 + binxml.len() + 4) % 4 != 0 {
        binxml.push(0);
    }
    let record_size = 24 + binxml.len() + 4;
    put32(&mut chunk, offset, 0x0000_2A2A);
    put32(&mut chunk, offset + 4, record_size as u32);
    put64(&mut chunk, offset + 8, 7);
    put64(&mut chunk, offset + 16, 0);
    chunk[offset + 24..offset + 24 + binxml.len()].copy_from_slice(&binxml);
    put32(&mut chunk, offset + record_size - 4, record_size as u32);
    let free_space = offset + record_size;
    finalize_chunk(&mut chunk, 7, 7, offset, offset, offset + 24, free_space);
    finalize_file(&chunk)
}

fn event_data_value<'a>(event: &'a Value, name: &str) -> &'a Value {
    event["event_data"]
        .as_array()
        .expect("event_data")
        .iter()
        .find(|item| item["name"].as_str() == Some(name))
        .unwrap_or_else(|| panic!("missing event data {name}"))
}

#[test]
fn parses_evtx_header_chunks_records_templates_and_event_fields() {
    let bytes = build_sample_evtx();
    let value = parse_evtx_file(&bytes).expect("valid evtx");
    assert_eq!(value["format"], "evtx");
    let header = &value["header"];
    assert_eq!(header["signature"], "ElfFile");
    assert_eq!(header["version"], "3.1");
    assert_eq!(header["header_size"], 128);
    assert_eq!(header["header_block_size"], 4096);
    assert_eq!(header["chunk_count"], 1);
    assert_eq!(header["checksum_valid"], true);
    assert_eq!(header["next_record_identifier"], 3);
    assert_eq!(header["dirty"], false);

    let chunks = value["chunks"].as_array().expect("chunks");
    assert_eq!(chunks.len(), 1);
    assert_eq!(chunks[0]["record_count"], 2);
    assert_eq!(chunks[0]["first_record_number"], 1);
    assert_eq!(chunks[0]["last_record_number"], 2);
    assert_eq!(chunks[0]["first_record_offset"], 0x200);
    assert_eq!(chunks[0]["data_checksum_valid"], true);
    assert_eq!(chunks[0]["header_checksum_valid"], true);

    let events = value["events"].as_array().expect("events");
    assert_eq!(events.len(), 2);
    let first = &events[0];
    assert_eq!(first["record_id"], 1);
    assert_eq!(first["written_time"], "1970-01-01T00:00:00Z");
    assert_eq!(first["template_guid"], format_guid(&[0xAAu8; 16]).unwrap());
    let system = &first["system"];
    assert_eq!(system["provider_name"], "TestProvider");
    assert_eq!(
        system["provider_guid"],
        format_guid(&guid_bytes(1)).unwrap()
    );
    assert_eq!(system["event_id"], 400);
    assert_eq!(system["level"], 4);
    assert_eq!(system["level_name"], "Information");
    assert_eq!(system["task"], 0);
    assert_eq!(system["opcode"], 0);
    assert_eq!(system["keywords"], "0x8020000000000000");
    assert_eq!(system["time_created"], "1970-01-01T00:00:00Z");
    assert_eq!(system["record_id"], 1);
    assert_eq!(
        system["activity_id"],
        format_guid(&guid_bytes(0x10)).unwrap()
    );
    assert_eq!(
        system["related_activity_id"],
        format_guid(&guid_bytes(0x20)).unwrap()
    );
    assert_eq!(system["process_id"], 1234);
    assert_eq!(system["thread_id"], 5678);
    assert_eq!(system["channel"], "Application");
    assert_eq!(system["computer"], "HOST");
    assert_eq!(system["user_id"], "S-1-5-18");

    assert_eq!(event_data_value(first, "StringVal")["value"], "alpha");
    assert_eq!(event_data_value(first, "NumberVal")["value"], "42");
    assert_eq!(event_data_value(first, "HexVal")["value"], "0x1234abcd");
    assert_eq!(
        event_data_value(first, "GuidVal")["value"],
        format_guid(&guid_bytes(0x30)).unwrap()
    );
    assert_eq!(
        event_data_value(first, "TimeVal")["value"],
        "1970-01-01T00:00:00Z"
    );
    assert_eq!(event_data_value(first, "AnsiVal")["value"], "ansi-text");
    assert_eq!(event_data_value(first, "MultiVal")["value"], "one\ntwo");
    assert_eq!(
        event_data_value(first, "MultiVal")["value_array"],
        serde_json::json!(["one", "two"])
    );
    assert_eq!(event_data_value(first, "MultiVal")["is_array"], true);
    assert_eq!(event_data_value(first, "Literal")["value"], "literal-text");
    assert_eq!(
        first["namespaces"]["xmlns"],
        "http://schemas.microsoft.com/win/2004/08/events/event"
    );
    assert_eq!(first["namespace_declarations"][0]["prefix"], "");
    assert_eq!(
        first["namespace_declarations"][0]["uri"],
        "http://schemas.microsoft.com/win/2004/08/events/event"
    );
    assert_eq!(first["user_data"][0]["name"], "EventXML/Param1");
    assert_eq!(first["user_data"][0]["value"], "nested-value");
    assert_eq!(first["user_data"][1]["name"], "EventXML/Nested/Param2");
    assert_eq!(first["user_data"][1]["value"], "-7");

    let second = &events[1];
    assert_eq!(second["record_id"], 2);
    assert_eq!(second["system"]["event_id"], 401);
    assert_eq!(second["system"]["record_id"], 2);
    assert_eq!(event_data_value(second, "StringVal")["value"], "beta");
    assert_eq!(event_data_value(second, "NumberVal")["value"], "7");
    assert_eq!(second["template_guid"], format_guid(&[0xAAu8; 16]).unwrap());
    assert_eq!(second["user_data"][0]["value"], "second");
    assert_eq!(second["user_data"][1]["value"], "-9");

    assert_eq!(value["summary"]["chunk_count"], 1);
    assert_eq!(value["summary"]["record_count"], 2);
    assert_eq!(value["summary"]["event_count"], 2);
    assert_eq!(value["summary"]["decode_errors"], 0);
    assert_eq!(value["summary"]["first_record_id"], 1);
    assert_eq!(value["summary"]["last_record_id"], 2);
    assert_eq!(value["summary"]["truncated"], false);
    assert_eq!(value["summary"]["strings_truncated"], false);

    let serialized = serde_json::to_string(&value).expect("serialize");
    let again =
        serde_json::to_string(&parse_evtx_file(&bytes).expect("valid evtx")).expect("serialize");
    assert_eq!(serialized, again);
}

#[test]
fn decodes_nested_binxml_arrays_and_namespaces() {
    let bytes = build_nested_binxml_evtx();
    let value = parse_evtx_file(&bytes).expect("valid nested evtx");
    let events = value["events"].as_array().expect("events");
    assert_eq!(events.len(), 1);
    let event = &events[0];
    assert_eq!(event["record_id"], 5);
    assert_eq!(
        event["namespaces"]["xmlns"],
        "http://schemas.microsoft.com/win/2004/08/events/event"
    );
    assert_eq!(event["namespaces"]["xmlns:p"], "urn:outer");
    let declarations = event["namespace_declarations"]
        .as_array()
        .expect("namespace declarations");
    assert!(
        declarations
            .iter()
            .any(|item| item["prefix"] == "p" && item["uri"] == "urn:outer"),
        "{declarations:?}"
    );

    let nested = event_data_value(event, "Nested");
    assert!(
        nested["value"]
            .as_str()
            .unwrap_or("")
            .contains("<p:Value>inner-value</p:Value>"),
        "{nested:?}"
    );
    assert_eq!(nested["nested_binxml"]["kind"], "binxml");
    assert_eq!(
        nested["nested_binxml"]["namespaces"]["xmlns:p"],
        "urn:nested"
    );
    assert_eq!(
        nested["nested_binxml"]["namespace_declarations"][0]["prefix"],
        "p"
    );
    assert!(
        nested["nested_binxml"]["xml"]
            .as_str()
            .unwrap_or("")
            .contains("<Inner")
    );

    let numbers = event_data_value(event, "Numbers");
    assert_eq!(numbers["value"], "1;2;3");
    assert_eq!(numbers["value_array"], serde_json::json!([1, 2, 3]));
    assert_eq!(numbers["is_array"], true);
    assert_eq!(value["summary"]["decode_errors"], 0);
}

#[test]
fn bounds_array_and_nested_binxml_caps_and_malformed_fallback() {
    let bytes = build_array_cap_evtx();
    let value = parse_evtx_file(&bytes).expect("array cap evtx");
    let event = &value["events"][0];
    let big = event_data_value(event, "BigArray");
    assert_eq!(big["is_array"], true);
    assert_eq!(big["value_array"].as_array().map(Vec::len), Some(4096));
    assert_eq!(value["summary"]["strings_truncated"], true);
    assert_eq!(value["summary"]["decode_errors"], 0);

    let malformed = build_malformed_nested_evtx();
    let value = parse_evtx_file(&malformed).expect("malformed nested substitution is marked");
    let event = &value["events"][0];
    assert_eq!(event["record_id"], 11);
    assert!(
        event["decode_error"]
            .as_str()
            .is_some_and(|error| error.contains("BinXML")),
        "{:?}",
        event["decode_error"]
    );
    assert_eq!(value["summary"]["decode_errors"], 1);

    let mut budget = BinXmlBudget::default();
    let mut truncated = false;
    let error = parse_substitutions(
        &[],
        0,
        0,
        MAX_NESTED_BINXML_DEPTH + 1,
        &mut budget,
        &mut truncated,
    )
    .expect_err("nested depth cap");
    assert!(error.contains("nested BinXML depth"), "{error}");
}

#[test]
fn records_per_record_binxml_decode_errors_safely() {
    let bytes = build_unparseable_binxml_evtx();
    let value = parse_evtx_file(&bytes).expect("structurally valid evtx");
    let events = value["events"].as_array().expect("events");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["record_id"], 7);
    assert!(
        events[0]["decode_error"]
            .as_str()
            .is_some_and(|error| error.contains("empty BinXML")),
        "{:?}",
        events[0]
    );
    assert_eq!(value["summary"]["record_count"], 1);
    assert_eq!(value["summary"]["decode_errors"], 1);
}

#[test]
fn rejects_malformed_and_truncated_evtx_inputs() {
    assert!(parse_evtx_file(&[]).is_err());
    let bytes = build_sample_evtx();
    assert!(parse_evtx_file(&bytes[..100]).is_err());

    let mut bad_magic = bytes.clone();
    bad_magic[0] = b'X';
    let error = parse_evtx_file(&bad_magic).expect_err("bad magic");
    assert!(error.contains("signature"), "{error}");

    let truncated_chunk = &bytes[..4096 + 100];
    let error = parse_evtx_file(truncated_chunk).expect_err("truncated chunk");
    assert!(error.contains("truncated chunk"), "{error}");

    let mut bad_chunk = bytes.clone();
    bad_chunk[4096] = b'X';
    let error = parse_evtx_file(&bad_chunk).expect_err("bad chunk signature");
    assert!(error.contains("chunk signature"), "{error}");

    let mut bad_record = bytes.clone();
    put32(&mut bad_record, 4096 + 512, 0x1111_1111);
    let error = parse_evtx_file(&bad_record).expect_err("bad record signature");
    assert!(error.contains("record signature"), "{error}");

    // Corrupt the trailing size copy of the first record.
    let mut bad_copy = bytes.clone();
    let record_size = read_u32(&bad_copy, 4096 + 512 + 4).unwrap_or(0) as usize;
    let copy_pos = 4096 + 512 + record_size - 4;
    put32(&mut bad_copy, copy_pos, 1);
    let error = parse_evtx_file(&bad_copy).expect_err("record size copy mismatch");
    assert!(error.contains("size copy"), "{error}");
}

#[test]
fn detects_evtx_by_header_magic() {
    let bytes = build_sample_evtx();
    assert_eq!(detect_bytes("System.evtx", &bytes), FileKind::Evtx);
    assert_eq!(detect_bytes("renamed.bin", &bytes), FileKind::Evtx);
    assert_eq!(detect_bytes("truncated.bin", b"ElfFile\0"), FileKind::Evtx);
    assert_eq!(detect_bytes("plain.evtx", b"plain text"), FileKind::Evtx);
    assert_ne!(detect_bytes("plain.bin", b"plain text"), FileKind::Evtx);
    let error = parse_evtx_file(b"ElfFile\0").expect_err("truncated header");
    assert!(error.contains("truncated file header"), "{error}");
}

#[test]
fn evtx_survives_generic_malformed_corpus() {
    let seed = build_sample_evtx();
    malicious::audit_parser("evtx", &seed, &[], parse_evtx_file);
}
