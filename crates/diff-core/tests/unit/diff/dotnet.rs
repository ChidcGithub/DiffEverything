//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;

#[allow(clippy::duplicate_mod)]
#[path = "../../support/malicious.rs"]
mod malicious;

use malicious::{FieldSpec, MalformedCorpus, MalformedKind};

fn push_u16(out: &mut Vec<u8>, value: u16) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_u32(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_le_bytes());
}

fn push_u64(out: &mut Vec<u8>, value: u64) {
    out.extend_from_slice(&value.to_le_bytes());
}

struct HeapsBuilder {
    strings: Vec<u8>,
    blobs: Vec<u8>,
    guids: Vec<u8>,
}

impl HeapsBuilder {
    fn new() -> Self {
        Self {
            strings: vec![0],
            blobs: vec![0],
            guids: Vec::new(),
        }
    }

    fn string(&mut self, text: &str) -> u16 {
        let index = u16::try_from(self.strings.len()).unwrap();
        self.strings.extend_from_slice(text.as_bytes());
        self.strings.push(0);
        index
    }

    fn blob(&mut self, bytes: &[u8]) -> u16 {
        let index = u16::try_from(self.blobs.len()).unwrap();
        let length = u32::try_from(bytes.len()).unwrap();
        if length < 0x80 {
            self.blobs.push(length as u8);
        } else if length <= 0x3FFF {
            self.blobs.push(0x80 | ((length >> 8) as u8));
            self.blobs.push((length & 0xff) as u8);
        } else {
            self.blobs.push(0xC0 | ((length >> 24) as u8));
            self.blobs.push(((length >> 16) & 0xff) as u8);
            self.blobs.push(((length >> 8) & 0xff) as u8);
            self.blobs.push((length & 0xff) as u8);
        }
        self.blobs.extend_from_slice(bytes);
        index
    }

    fn guid(&mut self, bytes: [u8; 16]) -> u16 {
        let index = u16::try_from(1 + self.guids.len() / 16).unwrap();
        self.guids.extend_from_slice(&bytes);
        index
    }
}

fn build_metadata(version: u8) -> Vec<u8> {
    let mut heaps = HeapsBuilder::new();
    let module_name = heaps.string("Demo.dll");
    let module_mvid = heaps.guid([
        0x78, 0x56, 0x34, 0x12, 0xbc, 0x9a, 0xde, 0xf0, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77,
        0x88,
    ]);
    let object_name = heaps.string("Object");
    let system_ns = heaps.string("System");
    let program_name = heaps.string("Program");
    let demo_ns = heaps.string("Demo");
    let counter_name = heaps.string("Counter");
    let field_sig = heaps.blob(&[0x06, 0x08]);
    let main_name = heaps.string("Main");
    let main_sig = heaps.blob(&[0x00, 0x00, 0x01]);
    let add_name = heaps.string("Add");
    let add_sig = heaps.blob(&[0x00, 0x02, 0x08, 0x08, 0x08]);
    let param_a = heaps.string("a");
    let param_b = heaps.string("b");
    let to_string_name = heaps.string("ToString");
    let to_string_sig = heaps.blob(&[0x20, 0x00, 0x0e]);
    let custom_value = heaps.blob(&[0x01, 0x00]);
    let assembly_name = heaps.string("DemoAssembly");
    let culture = heaps.string("neutral");
    let public_key = heaps.blob(b"DEMO-PUBLIC-KEY");
    let assembly_ref_name = heaps.string("System.Runtime");
    let culture_empty = heaps.string("");
    let token = heaps.blob(&[0xb7, 0x7a, 0x5c, 0x56, 0x19, 0x34, 0xe0, 0x89]);

    let mut tables = Vec::new();
    push_u32(&mut tables, 0);
    tables.push(version);
    tables.push(0);
    tables.push(0); // heap sizes: all 2-byte indices
    tables.push(1); // reserved2
    let valid: u64 = (1 << 0)
        | (1 << 1)
        | (1 << 2)
        | (1 << 4)
        | (1 << 6)
        | (1 << 8)
        | (1 << 10)
        | (1 << 12)
        | (1 << 32)
        | (1 << 35);
    push_u64(&mut tables, valid);
    push_u64(&mut tables, 0);
    for rows in [1u32, 1, 1, 1, 2, 2, 1, 1, 1, 1] {
        push_u32(&mut tables, rows);
    }

    // Module
    push_u16(&mut tables, 0);
    push_u16(&mut tables, module_name);
    push_u16(&mut tables, module_mvid);
    push_u16(&mut tables, 0);
    push_u16(&mut tables, 0);
    // TypeRef
    push_u16(&mut tables, 6); // AssemblyRef tag 2, row 1
    push_u16(&mut tables, object_name);
    push_u16(&mut tables, system_ns);
    // TypeDef
    push_u32(&mut tables, 0x0010_0001);
    push_u16(&mut tables, program_name);
    push_u16(&mut tables, demo_ns);
    push_u16(&mut tables, 5); // TypeRef tag 1, row 1
    push_u16(&mut tables, 1);
    push_u16(&mut tables, 1);
    // Field
    push_u16(&mut tables, 0x0016);
    push_u16(&mut tables, counter_name);
    push_u16(&mut tables, field_sig);
    // MethodDef 1
    push_u32(&mut tables, 0x1234);
    push_u16(&mut tables, 0);
    push_u16(&mut tables, 0x0096);
    push_u16(&mut tables, main_name);
    push_u16(&mut tables, main_sig);
    push_u16(&mut tables, 1);
    // MethodDef 2
    push_u32(&mut tables, 0x1240);
    push_u16(&mut tables, 0);
    push_u16(&mut tables, 0x0096);
    push_u16(&mut tables, add_name);
    push_u16(&mut tables, add_sig);
    push_u16(&mut tables, 1);
    // Param 1 and 2
    push_u16(&mut tables, 0);
    push_u16(&mut tables, 1);
    push_u16(&mut tables, param_a);
    push_u16(&mut tables, 0);
    push_u16(&mut tables, 2);
    push_u16(&mut tables, param_b);
    // MemberRef
    push_u16(&mut tables, 9); // TypeRef tag 1, row 1
    push_u16(&mut tables, to_string_name);
    push_u16(&mut tables, to_string_sig);
    // CustomAttribute
    push_u16(&mut tables, 32); // MethodDef tag 0, row 1
    push_u16(&mut tables, 10); // MethodDef tag 2, row 1
    push_u16(&mut tables, custom_value);
    // Assembly
    push_u32(&mut tables, 0x8004);
    for value in [1u16, 2, 3, 4] {
        push_u16(&mut tables, value);
    }
    push_u32(&mut tables, 0);
    push_u16(&mut tables, public_key);
    push_u16(&mut tables, assembly_name);
    push_u16(&mut tables, culture);
    // AssemblyRef
    for value in [4u16, 0, 0, 0] {
        push_u16(&mut tables, value);
    }
    push_u32(&mut tables, 0);
    push_u16(&mut tables, token);
    push_u16(&mut tables, assembly_ref_name);
    push_u16(&mut tables, culture_empty);
    push_u16(&mut tables, 0);

    build_metadata_root(&tables, &heaps)
}

fn build_metadata_root(tables: &[u8], heaps: &HeapsBuilder) -> Vec<u8> {
    let us = [0u8];
    let streams: [(&str, &[u8]); 5] = [
        ("#~", tables),
        ("#Strings", &heaps.strings),
        ("#US", &us),
        ("#GUID", &heaps.guids),
        ("#Blob", &heaps.blobs),
    ];
    let version = b"v4.0.30319\0\0";
    let fixed_header = 16 + version.len() + 4;
    let mut header_size = fixed_header;
    for (name, _) in streams {
        header_size += 8 + name.len() + 1;
        header_size = (header_size + 3) & !3;
    }
    let mut header_entries = Vec::new();
    let mut cursor = header_size;
    for (name, data) in streams {
        cursor = (cursor + 3) & !3;
        let offset = cursor;
        cursor += data.len();
        header_entries.push((name, offset, data));
    }
    let mut metadata = Vec::new();
    push_u32(&mut metadata, 0x424a_5342);
    push_u16(&mut metadata, 1);
    push_u16(&mut metadata, 1);
    push_u32(&mut metadata, 0);
    push_u32(&mut metadata, version.len() as u32);
    metadata.extend_from_slice(version);
    push_u16(&mut metadata, 0);
    push_u16(&mut metadata, streams.len() as u16);
    for (name, offset, data) in &header_entries {
        let offset = u32::try_from(*offset).unwrap();
        let size = u32::try_from(data.len()).unwrap();
        push_u32(&mut metadata, offset);
        push_u32(&mut metadata, size);
        metadata.extend_from_slice(name.as_bytes());
        metadata.push(0);
        while metadata.len() % 4 != 0 {
            metadata.push(0);
        }
    }
    assert_eq!(
        metadata.len(),
        fixed_header + {
            let mut length = 0;
            for (name, _offset, _data) in &header_entries {
                length += 8 + name.len() + 1;
                length = (length + 3) & !3;
            }
            length
        }
    );
    for (_, offset, data) in header_entries {
        metadata.resize(offset, 0);
        metadata.extend_from_slice(data);
    }
    metadata
}

fn build_pe(metadata: &[u8]) -> Vec<u8> {
    let section_rva = 0x2000u32;
    let raw_pointer = 0x200usize;
    let metadata_rva = section_rva + 72;
    let mut cli = Vec::with_capacity(72);
    push_u32(&mut cli, 72);
    push_u16(&mut cli, 2);
    push_u16(&mut cli, 5);
    push_u32(&mut cli, metadata_rva);
    push_u32(&mut cli, metadata.len() as u32);
    push_u32(&mut cli, 1);
    push_u32(&mut cli, 0x0600_0001);
    cli.resize(72, 0);
    let mut section_data = cli;
    section_data.extend_from_slice(metadata);

    let mut file = vec![0u8; raw_pointer];
    file[0..2].copy_from_slice(b"MZ");
    let pe_offset = 0x80usize;
    file[0x3c..0x40].copy_from_slice(&(pe_offset as u32).to_le_bytes());
    file[pe_offset..pe_offset + 4].copy_from_slice(b"PE\0\0");
    let coff = pe_offset + 4;
    push_u16_at(&mut file, coff, 0x14c);
    push_u16_at(&mut file, coff + 2, 1);
    push_u32_at(&mut file, coff + 4, 0);
    push_u32_at(&mut file, coff + 8, 0);
    push_u32_at(&mut file, coff + 12, 0);
    push_u16_at(&mut file, coff + 16, 0x00e0);
    push_u16_at(&mut file, coff + 18, 0x2102);
    let optional = pe_offset + 24;
    push_u16_at(&mut file, optional, 0x010b);
    push_u32_at(&mut file, optional + 92, 16);
    let cli_dir = optional + 96 + 14 * 8;
    push_u32_at(&mut file, cli_dir, section_rva);
    push_u32_at(&mut file, cli_dir + 4, 72);
    let section_table = optional + 0x00e0;
    file[section_table..section_table + 8].copy_from_slice(b".text\0\0\0");
    push_u32_at(&mut file, section_table + 8, section_data.len() as u32);
    push_u32_at(&mut file, section_table + 12, section_rva);
    push_u32_at(&mut file, section_table + 16, section_data.len() as u32);
    push_u32_at(&mut file, section_table + 20, raw_pointer as u32);
    file.extend_from_slice(&section_data);
    file
}

fn push_u16_at(out: &mut [u8], offset: usize, value: u16) {
    out[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

fn push_u32_at(out: &mut [u8], offset: usize, value: u32) {
    out[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn find_table_stream(file: &[u8]) -> usize {
    file.windows(24)
        .position(|window| {
            window[0..4] == [0, 0, 0, 0]
                && window[4] == 2
                && window[5] == 0
                && window[6] == 0
                && window[7] == 1
        })
        .unwrap()
}

#[test]
fn parses_dotnet_pe_metadata_tables() {
    let metadata = build_metadata(2);
    let file = build_pe(&metadata);
    let value = parse_dotnet_metadata(&file).unwrap();
    assert_eq!(value["format"], "dotnet-metadata");
    assert_eq!(value["metadata_version"], "v4.0.30319");
    assert_eq!(value["pe"]["machine"], 0x14c);
    assert_eq!(value["pe"]["pe32_plus"], false);
    assert_eq!(value["pe"]["runtime_major"], 2);
    assert_eq!(value["pe"]["runtime_minor"], 5);
    assert_eq!(value["pe"]["cli_flags"], 1);
    assert_eq!(value["pe"]["entry_point_token"], 0x0600_0001u32);
    assert_eq!(value["table_stream"], "#~");
    assert_eq!(value["table_stream_version"], "2.0");
    let streams = value["streams"].as_array().unwrap();
    let names: Vec<&str> = streams
        .iter()
        .map(|stream| stream["name"].as_str().unwrap())
        .collect();
    for name in ["#~", "#Strings", "#US", "#GUID", "#Blob"] {
        assert!(names.contains(&name), "missing stream {name}: {names:?}");
    }
    assert_eq!(value["module"]["name"], "Demo.dll");
    assert_eq!(
        value["module"]["mvid"],
        "12345678-9abc-f0de-1122-334455667788"
    );
    assert_eq!(value["assembly"]["name"], "DemoAssembly");
    assert_eq!(value["assembly"]["version"], "1.2.3.4");
    assert_eq!(value["assembly"]["culture"], "neutral");
    assert_eq!(value["assembly"]["public_key"]["size"], 15);
    assert_eq!(
        value["assembly"]["public_key_token"]
            .as_str()
            .unwrap()
            .len(),
        16
    );
    assert_eq!(value["assembly_refs"].as_array().unwrap().len(), 1);
    assert_eq!(value["assembly_refs"][0]["name"], "System.Runtime");
    assert_eq!(value["assembly_refs"][0]["version"], "4.0.0.0");
    assert_eq!(
        value["assembly_refs"][0]["public_key_token"],
        "b77a5c561934e089"
    );
    assert_eq!(value["type_refs"].as_array().unwrap().len(), 1);
    assert_eq!(value["type_refs"][0]["full_name"], "System.Object");
    assert_eq!(
        value["type_refs"][0]["resolution_scope"]["table"],
        "AssemblyRef"
    );
    assert_eq!(value["type_refs"][0]["resolution_scope"]["row"], 1);
    assert_eq!(value["types"].as_array().unwrap().len(), 1);
    let type_def = &value["types"][0];
    assert_eq!(type_def["namespace"], "Demo");
    assert_eq!(type_def["name"], "Program");
    assert_eq!(type_def["full_name"], "Demo.Program");
    assert_eq!(type_def["extends"]["name"], "System.Object");
    assert_eq!(type_def["field_count"], 1);
    assert_eq!(type_def["method_count"], 2);
    assert_eq!(value["fields"].as_array().unwrap().len(), 1);
    let field = &value["fields"][0];
    assert_eq!(field["name"], "Counter");
    assert_eq!(field["owner"], "Demo.Program");
    assert_eq!(field["signature"]["kind"], "field");
    assert_eq!(field["signature"]["type"], "int32");
    assert_eq!(value["methods"].as_array().unwrap().len(), 2);
    let main = &value["methods"][0];
    assert_eq!(main["name"], "Main");
    assert_eq!(main["owner"], "Demo.Program");
    assert_eq!(main["rva"], 0x1234);
    assert_eq!(main["signature"]["kind"], "method");
    assert_eq!(main["signature"]["return_type"], "void");
    assert_eq!(main["signature"]["parameter_types"], json!([]));
    let add = &value["methods"][1];
    assert_eq!(add["name"], "Add");
    assert_eq!(add["signature"]["return_type"], "int32");
    assert_eq!(
        add["signature"]["parameter_types"],
        json!(["int32", "int32"])
    );
    assert_eq!(add["parameters"].as_array().unwrap().len(), 2);
    assert_eq!(add["parameters"][0]["name"], "a");
    assert_eq!(add["parameters"][1]["name"], "b");
    assert_eq!(value["params"].as_array().unwrap().len(), 2);
    assert_eq!(value["member_refs"].as_array().unwrap().len(), 1);
    let member_ref = &value["member_refs"][0];
    assert_eq!(member_ref["name"], "ToString");
    assert_eq!(member_ref["class"]["name"], "System.Object");
    assert_eq!(member_ref["signature"]["return_type"], "string");
    assert_eq!(member_ref["signature"]["has_this"], true);
    assert_eq!(value["custom_attributes"]["count"], 1);
    assert!(value["tables"].as_array().unwrap().len() >= 10);
    assert!(
        value["tables"]
            .as_array()
            .unwrap()
            .iter()
            .any(|table| table["name"] == "MethodDef" && table["rows"] == 2)
    );
    for digest in ["metadata", "table_stream", "types", "methods", "fields"] {
        let value = value["digests"][digest].as_str().unwrap();
        assert_eq!(value.len(), 64, "{digest} digest length");
    }
}

#[test]
fn detection_matches_dotnet_pe_and_ignores_native_pe() {
    let metadata = build_metadata(2);
    let file = build_pe(&metadata);
    assert!(looks_like_dotnet_pe(&file, "Demo.dll"));
    assert!(looks_like_dotnet_pe(&file, "Demo.exe"));
    assert!(looks_like_dotnet_pe(&file, "Demo.bin"));
    assert!(!looks_like_dotnet_pe(b"not a pe", "Demo.dll"));

    let mut native = file.clone();
    let optional = 0x98usize;
    let cli_dir = optional + 96 + 14 * 8;
    native[cli_dir..cli_dir + 8].fill(0);
    assert!(!looks_like_dotnet_pe(&native, "native.dll"));
    assert!(!looks_like_dotnet_pe(&native, "native.exe"));
}

#[test]
fn rejects_malformed_dotnet_metadata() {
    assert!(parse_dotnet_metadata(b"not a pe file").is_err());
    let metadata = build_metadata(2);
    let file = build_pe(&metadata);
    assert!(parse_dotnet_metadata(&file[..0x100]).is_err());

    let mut bad_signature = file.clone();
    let position = bad_signature
        .windows(4)
        .position(|window| window == b"BSJB")
        .unwrap();
    bad_signature[position] = b'X';
    assert!(parse_dotnet_metadata(&bad_signature).is_err());

    let table = find_table_stream(&file);
    let mut bad_reserved = file.clone();
    bad_reserved[table + 7] = 2;
    assert!(parse_dotnet_metadata(&bad_reserved).is_err());

    let mut bad_rows = file.clone();
    bad_rows[table + 24..table + 28].copy_from_slice(&0x7fff_ffffu32.to_le_bytes());
    assert!(parse_dotnet_metadata(&bad_rows).is_err());

    let mut unknown_table = file.clone();
    let valid = u64::from_le_bytes(unknown_table[table + 8..table + 16].try_into().unwrap());
    unknown_table[table + 8..table + 16].copy_from_slice(&(valid | (1u64 << 45)).to_le_bytes());
    assert!(parse_dotnet_metadata(&unknown_table).is_err());

    let mut bad_heap_index = file.clone();
    let module_name_offset = table + 24 + 10 * 4 + 2;
    bad_heap_index[module_name_offset..module_name_offset + 2]
        .copy_from_slice(&0xffffu16.to_le_bytes());
    assert!(parse_dotnet_metadata(&bad_heap_index).is_err());

    let mut bad_version = build_metadata(3);
    let file = build_pe(&bad_version);
    assert!(parse_dotnet_metadata(&file).is_err());
    bad_version.clear();
}

#[test]
fn dotnet_survives_generic_malformed_corpus() {
    let metadata = build_metadata(2);
    let file = build_pe(&metadata);
    let table = find_table_stream(&file);
    let metadata_offset = file
        .windows(4)
        .position(|window| window == b"BSJB")
        .unwrap();
    let fields = vec![
        FieldSpec::le("dos.e_lfanew", 0x3c, 4),
        FieldSpec::le("coff.section_count", 0x86, 2),
        FieldSpec::le("coff.optional_size", 0x94, 2),
        FieldSpec::le("optional.number_of_rva", 0x98 + 92, 4),
        FieldSpec::le("optional.cli_rva", 0x98 + 96 + 14 * 8, 4),
        FieldSpec::le("optional.cli_size", 0x98 + 96 + 14 * 8 + 4, 4),
        FieldSpec::le("section.virtual_size", 0x178 + 8, 4),
        FieldSpec::le("section.virtual_address", 0x178 + 12, 4),
        FieldSpec::le("section.raw_size", 0x178 + 16, 4),
        FieldSpec::le("section.raw_pointer", 0x178 + 20, 4),
        FieldSpec::le("metadata.version_length", metadata_offset + 12, 4),
        FieldSpec::le("metadata.stream_count", metadata_offset + 16 + 12 + 2, 2),
        FieldSpec::le("tables.valid", table + 8, 8),
        FieldSpec::le("tables.sorted", table + 16, 8),
        FieldSpec::le("tables.module_rows", table + 24, 4),
    ];
    malicious::audit_parser("dotnet", &file, &fields, parse_dotnet_metadata);
}

#[test]
fn dotnet_rejects_rva_overlap_duplicate_records_and_bad_compression() {
    let metadata = build_metadata(2);
    let file = build_pe(&metadata);
    let table = find_table_stream(&file);
    let metadata_offset = file
        .windows(4)
        .position(|window| window == b"BSJB")
        .unwrap();
    malicious::assert_valid_parses("dotnet", &file, parse_dotnet_metadata);

    // Truncated headers, PE/RVA bounds, metadata signature and table masks.
    let mut cases = MalformedCorpus::new();
    for cut in [0usize, 0x3f, 0x80, 0x200, file.len() - 1] {
        cases.add_truncation(
            MalformedKind::TruncatedHeader,
            format!("truncated at {cut}"),
            &file,
            cut,
        );
    }
    cases.add_corrupt_byte(
        MalformedKind::TruncatedHeader,
        "metadata BSJB signature corrupted",
        &file,
        metadata_offset,
        b'X',
    );
    cases.add_corrupt_byte(
        MalformedKind::TruncatedHeader,
        "PE signature corrupted",
        &file,
        0x80,
        b'X',
    );
    cases.add_field_values(
        &file,
        MalformedKind::IntegerBoundary,
        FieldSpec::le("dos.e_lfanew", 0x3c, 4),
        &[0, 0xffff_ffff],
    );
    cases.add_field_values(
        &file,
        MalformedKind::OversizedLength,
        FieldSpec::le("coff.optional_size", 0x94, 2),
        &[0, 0xffff],
    );
    cases.add_field_values(
        &file,
        MalformedKind::OversizedLength,
        FieldSpec::le("optional.cli_size", 0x98 + 96 + 14 * 8 + 4, 4),
        &[0, 71],
    );
    cases.add_field_values(
        &file,
        MalformedKind::CorruptedOffset,
        FieldSpec::le("optional.cli_rva", 0x98 + 96 + 14 * 8, 4),
        &[0, 0xffff_ffff],
    );
    cases.add_field_values(
        &file,
        MalformedKind::CorruptedOffset,
        FieldSpec::le("section.raw_pointer", 0x178 + 20, 4),
        &[0xffff_ffff],
    );
    cases.add_field_values(
        &file,
        MalformedKind::OversizedLength,
        FieldSpec::le("metadata.version_length", metadata_offset + 12, 4),
        &[0, 0xffff_ffff],
    );
    cases.add_field_values(
        &file,
        MalformedKind::OversizedLength,
        FieldSpec::le("metadata.stream_count", metadata_offset + 16 + 12 + 2, 2),
        &[0, u16::MAX as u64],
    );
    cases.add_field_values(
        &file,
        MalformedKind::OversizedLength,
        FieldSpec::le("tables.valid", table + 8, 8),
        &[1u64 << 45, u64::MAX],
    );
    cases.add_field_values(
        &file,
        MalformedKind::OversizedLength,
        FieldSpec::le("tables.module_rows", table + 24, 4),
        &[0x7fff_ffff, u32::MAX as u64],
    );

    // Metadata stream ranges must stay inside the section raw data. This file
    // keeps the metadata bytes in the file but shrinks raw_size by one byte so
    // the range starts in-bounds yet ends one byte past the raw section.
    let mut crossing_raw = file.clone();
    let original_raw_size = read_u32_at(&crossing_raw, 0x178 + 16).unwrap();
    push_u32_at(&mut crossing_raw, 0x178 + 16, original_raw_size - 1);
    let error = parse_dotnet_metadata(&crossing_raw).unwrap_err();
    assert!(error.contains("outside section raw data"), "{error}");

    // Overlapping stream ranges are rejected instead of trusting the second
    // header to point back into another heap.
    let mut overlapping = file.clone();
    let first_stream_offset = metadata_offset + 32;
    let second_stream_offset = metadata_offset + 44;
    let first_data_offset = overlapping[first_stream_offset..first_stream_offset + 4].to_vec();
    overlapping[second_stream_offset..second_stream_offset + 4].copy_from_slice(&first_data_offset);
    cases.add(
        MalformedKind::DuplicateRecord,
        "overlapping metadata stream ranges",
        overlapping,
    );

    // Duplicate stream names remain rejected; distinct #~ and #- table
    // streams are also rejected as ambiguous.
    let mut duplicate_stream_name = file.clone();
    duplicate_stream_name[metadata_offset + 72..metadata_offset + 76].copy_from_slice(b"#~\0\0");
    cases.add(
        MalformedKind::DuplicateRecord,
        "duplicate metadata stream name",
        duplicate_stream_name,
    );
    let mut duplicate_table_stream = file.clone();
    duplicate_table_stream[metadata_offset + 72..metadata_offset + 76].copy_from_slice(b"#-\0\0");
    cases.add(
        MalformedKind::DuplicateRecord,
        "both #~ and #- table streams",
        duplicate_table_stream,
    );

    // Duplicate Module rows in a two-row table stream.
    let mut tables = Vec::new();
    push_u32(&mut tables, 0);
    tables.push(2);
    tables.push(0);
    tables.push(0);
    tables.push(1);
    push_u64(&mut tables, 1); // only Module table
    push_u64(&mut tables, 0);
    push_u32(&mut tables, 2); // Module rows
    for _ in 0..2 {
        push_u16(&mut tables, 0);
        push_u16(&mut tables, 0);
        push_u16(&mut tables, 0);
        push_u16(&mut tables, 0);
        push_u16(&mut tables, 0);
    }
    let duplicate_module_file = build_pe(&build_metadata_root(&tables, &HeapsBuilder::new()));
    cases.add(
        MalformedKind::DuplicateRecord,
        "duplicate Module rows",
        duplicate_module_file,
    );

    // Malformed compressed blob length in a Field signature heap reference.
    let mut heaps = HeapsBuilder::new();
    heaps.blobs = vec![0, 0xc0]; // claims a 4-byte compressed integer, truncated
    let mut tables = Vec::new();
    push_u32(&mut tables, 0);
    tables.push(2);
    tables.push(0);
    tables.push(0);
    tables.push(1);
    push_u64(&mut tables, (1 << 0) | (1 << 4)); // Module + Field
    push_u64(&mut tables, 0);
    push_u32(&mut tables, 1); // Module rows
    push_u32(&mut tables, 1); // Field rows
    for _ in 0..5 {
        push_u16(&mut tables, 0);
    }
    push_u16(&mut tables, 0); // Field flags
    push_u16(&mut tables, 0); // Field name
    push_u16(&mut tables, 1); // Field signature blob index 1
    let bad_blob_file = build_pe(&build_metadata_root(&tables, &heaps));
    cases.add(
        MalformedKind::CorruptCompression,
        "truncated compressed blob length",
        bad_blob_file,
    );

    malicious::assert_rejected("dotnet", &cases.cases, parse_dotnet_metadata);
}

#[test]
fn sha1_matches_known_vectors() {
    assert_eq!(
        hex_bytes(&sha1(b"")),
        "da39a3ee5e6b4b0d3255bfef95601890afd80709"
    );
    assert_eq!(
        hex_bytes(&sha1(b"abc")),
        "a9993e364706816aba3e25717850c26c9cd0d89d"
    );
}

#[test]
fn serialization_is_deterministic() {
    let file = build_pe(&build_metadata(2));
    let first = serde_json::to_string(&parse_dotnet_metadata(&file).unwrap()).unwrap();
    let second = serde_json::to_string(&parse_dotnet_metadata(&file).unwrap()).unwrap();
    assert_eq!(first, second);
}
