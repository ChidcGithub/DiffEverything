//! Unit tests for FlatBuffers schema text and generic binary validation.
use super::*;

#[allow(clippy::duplicate_mod)]
#[path = "../../support/malicious.rs"]
mod malicious;
use serde_json::json;

#[derive(Clone)]
enum Cell {
    None,
    U32(u32),
    Offset,
}

struct BinFb {
    buf: Vec<u8>,
}

struct BinTable {
    pos: usize,
    slots: Vec<usize>,
}

impl BinFb {
    fn new(identifier: Option<&[u8; 4]>) -> Self {
        let mut buf = vec![0u8; 4];
        if let Some(identifier) = identifier {
            buf.extend_from_slice(identifier);
        }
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

    fn table(&mut self, cells: &[Cell]) -> BinTable {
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
        self.pad(4);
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
                Cell::U32(value) => bytes[..4].copy_from_slice(&value.to_le_bytes()),
            }
            self.buf.extend_from_slice(&bytes);
        }
        BinTable { pos, slots }
    }

    fn set_offset(&mut self, table: &BinTable, index: usize, target: usize) {
        let slot = table.slots[index];
        let relative = target
            .checked_sub(slot)
            .expect("child object must follow parent offset slot");
        self.write_u32(slot, relative as u32);
    }

    fn root(&mut self, table: &BinTable) {
        self.write_u32(0, table.pos as u32);
    }

    fn finish(self) -> Vec<u8> {
        self.buf
    }
}

fn sample_binary(identifier: Option<&[u8; 4]>) -> Vec<u8> {
    let mut fb = BinFb::new(identifier);
    let root = fb.table(&[Cell::U32(7), Cell::Offset, Cell::None]);
    let child = fb.table(&[Cell::U32(42)]);
    fb.set_offset(&root, 1, child.pos);
    fb.root(&root);
    fb.finish()
}

#[test]
fn parses_flatbuffers_schema_constructs() {
    let schema = r#"
        // sample schema
        namespace Game.Sample;
        include "common.fbs";
        attribute "priority";
        enum Color : ubyte { Red = 0, Green, Blue = 2 }
        enum Flags : ubyte (bit_flags) { A = 1, B = 2 }
        union Any { Monster, Weapon }
        struct Vec3 (force_align: 16) { x: float; y: float; z: float; }
        table Monster {
            name: string (required, key);
            hp: short = 100;
            inventory: [ubyte];
            color: Color = Red;
            template: [float:4];
            pos: Vec3;
            test: Any;
            id: uint (id: 0, priority: 3);
        }
        root_type Monster;
        file_identifier "MONS";
        file_extension "mon";
    "#;
    let value = parse_flatbuffers(schema.as_bytes()).expect("valid schema");
    assert_eq!(value["format"], json!("flatbuffers-schema"));
    assert_eq!(value["namespace"], json!("Game.Sample"));
    assert_eq!(value["root_type"], json!("Monster"));
    assert_eq!(value["file_identifier"], json!("MONS"));
    assert_eq!(value["file_extension"], json!("mon"));
    assert_eq!(value["includes"], json!(["common.fbs"]));
    assert_eq!(value["declared_attributes"], json!(["priority"]));

    let color = &value["enums"]["Color"];
    assert_eq!(color["underlying_type"], json!("ubyte"));
    assert_eq!(
        color["members"],
        json!([
            {"name": "Red", "value": 0},
            {"name": "Green", "value": 1},
            {"name": "Blue", "value": 2}
        ])
    );
    assert_eq!(
        value["enums"]["Flags"]["attributes"],
        json!({"bit_flags": true})
    );

    assert_eq!(
        value["unions"]["Any"]["members"],
        json!([{"name": "Monster"}, {"name": "Weapon"}])
    );
    assert_eq!(
        value["structs"]["Vec3"]["attributes"],
        json!({"force_align": 16})
    );
    assert_eq!(
        value["structs"]["Vec3"]["fields"],
        json!([
            {"name": "x", "type": "float", "vector": false},
            {"name": "y", "type": "float", "vector": false},
            {"name": "z", "type": "float", "vector": false}
        ])
    );

    let fields = value["tables"]["Monster"]["fields"]
        .as_array()
        .expect("fields array");
    assert_eq!(fields.len(), 8);
    assert_eq!(
        fields[0],
        json!({
            "name": "name",
            "type": "string",
            "vector": false,
            "attributes": {"key": true, "required": true}
        })
    );
    assert_eq!(
        fields[1],
        json!({"name": "hp", "type": "short", "vector": false, "default": 100})
    );
    assert_eq!(
        fields[2],
        json!({"name": "inventory", "type": "ubyte", "vector": true})
    );
    assert_eq!(fields[3]["default"], json!("Red"));
    assert_eq!(
        fields[4],
        json!({"name": "template", "type": "float", "vector": false, "fixed_array": "4"})
    );
    assert_eq!(fields[7]["attributes"], json!({"id": 0, "priority": 3}));

    // Parsing is deterministic.
    let again = parse_flatbuffers(schema.as_bytes()).expect("schema again");
    assert_eq!(value, again);
}

#[test]
fn schema_parses_defaults_comments_and_leading_bom() {
    let schema = b"\xEF\xBB\xBF/* header */ table T { a: bool = true; b: int = -7; c: double = 1.5; d: byte = 0x10; }";
    let value = parse_flatbuffers(schema).expect("schema with defaults");
    let fields = value["tables"]["T"]["fields"].as_array().expect("fields");
    assert_eq!(fields[0]["default"], json!(true));
    assert_eq!(fields[1]["default"], json!(-7));
    assert_eq!(fields[2]["default"], json!(1.5));
    assert_eq!(fields[3]["default"], json!(16));
}

#[test]
fn rejects_malformed_schema_text() {
    let cases = [
        "namespace Foo",
        "table T { a: int }",
        "table T { a: int; a: int; }",
        "table T { a: [[int]]; }",
        "file_identifier \"ABC\";",
        "table T { a: int; } unknown_decl;",
        "table T { a: int; } root_type",
        "enum E : byte { A = , }",
    ];
    for text in cases {
        assert!(
            parse_flatbuffers(text.as_bytes()).is_err(),
            "schema should fail: {text}"
        );
    }
    let too_deep = "table T { a: ".to_string() + &"[".repeat(20) + "int" + &"]".repeat(20) + "; }";
    assert!(parse_flatbuffers(too_deep.as_bytes()).is_err());
    assert!(parse_flatbuffers(b"/* unterminated").is_err());
}

#[test]
fn validates_generic_binary_structure() {
    let bytes = sample_binary(Some(b"TEST"));
    let value = parse_flatbuffers(&bytes).expect("valid binary");
    assert_eq!(value["format"], json!("flatbuffers-binary"));
    assert_eq!(value["size"], json!(bytes.len() as u64));
    assert_eq!(value["file_identifier"], json!("TEST"));
    assert_eq!(value["schema_decoded"], json!(false));
    let root_table = &value["root_table"];
    assert_eq!(root_table["field_slots"], json!(3));
    assert_eq!(root_table["vtable_size"], json!(10));
    assert_eq!(root_table["table_size"], json!(32));
    assert_eq!(root_table["offset"], value["root_offset"]);
    assert!(value["depth"].as_u64().unwrap_or(0) >= 2);
    assert!(value["tables_validated"].as_u64().unwrap_or(0) >= 2);

    let no_identifier = sample_binary(None);
    let value = parse_flatbuffers(&no_identifier).expect("binary without identifier");
    assert_eq!(value["format"], json!("flatbuffers-binary"));
    assert!(value.get("file_identifier").is_none());

    let again = parse_flatbuffers(&bytes).expect("binary again");
    assert_eq!(value["format"], again["format"]);
}

#[test]
fn rejects_malformed_binary_buffers() {
    assert!(parse_flatbuffers(b"").is_err());
    assert!(parse_flatbuffers(b"\x00\x00\x00\x00").is_err());
    assert!(parse_flatbuffers(b"\x04\x00\x00\x00").is_err());
    assert!(parse_flatbuffers(b"\xff\xff\x00\x00\x00\x00").is_err());

    let valid = sample_binary(Some(b"TEST"));
    let root_offset = u32::from_le_bytes([valid[0], valid[1], valid[2], valid[3]]) as usize;

    let mut bad_soffset = valid.clone();
    bad_soffset[root_offset..root_offset + 4].copy_from_slice(&0i32.to_le_bytes());
    assert!(parse_flatbuffers(&bad_soffset).is_err());

    let mut bad_vtable_offset = valid.clone();
    bad_vtable_offset[root_offset..root_offset + 4].copy_from_slice(&i32::MAX.to_le_bytes());
    assert!(parse_flatbuffers(&bad_vtable_offset).is_err());

    let mut bad_vtable_len = valid.clone();
    let vtable_pos = root_offset
        - i32::from_le_bytes([
            valid[root_offset],
            valid[root_offset + 1],
            valid[root_offset + 2],
            valid[root_offset + 3],
        ]) as usize;
    bad_vtable_len[vtable_pos..vtable_pos + 2].copy_from_slice(&5u16.to_le_bytes());
    assert!(parse_flatbuffers(&bad_vtable_len).is_err());

    let mut bad_table_size = valid.clone();
    bad_table_size[vtable_pos + 2..vtable_pos + 4].copy_from_slice(&u16::MAX.to_le_bytes());
    assert!(parse_flatbuffers(&bad_table_size).is_err());

    let truncated = &valid[..root_offset.saturating_add(8)];
    assert!(parse_flatbuffers(truncated).is_err());
}

#[test]
fn detects_schema_text_only_for_schema_keywords() {
    assert!(looks_like_schema_text(b"// comment\nnamespace A.B;"));
    assert!(looks_like_schema_text(b"  table T { a: int; }"));
    assert!(!looks_like_schema_text(b"\x0c\x00\x00\x00TFL3"));
    assert!(!looks_like_schema_text(b"hello world"));
    assert!(!looks_like_schema_text(b"namespace A\0;"));
}

#[test]
fn flatbuffers_survives_generic_malformed_corpus() {
    let binary = sample_binary(Some(b"DEMO"));
    malicious::audit_parser("flatbuffers-binary", &binary, &[], parse_flatbuffers);
    let schema = b"namespace demo; table Item { value: int; } root_type Item;";
    malicious::audit_parser("flatbuffers-schema", schema, &[], parse_flatbuffers);
}
