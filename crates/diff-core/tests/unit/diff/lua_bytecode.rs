//! Unit tests for this module, compiled as its child through `#[path]`.
use super::*;

struct Writer {
    bytes: Vec<u8>,
    little: bool,
}

impl Writer {
    fn new(little: bool) -> Self {
        Self {
            bytes: Vec::new(),
            little,
        }
    }

    fn u8(&mut self, value: u8) {
        self.bytes.push(value);
    }

    fn bytes(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
    }

    fn u32(&mut self, value: u32) {
        if self.little {
            self.bytes.extend_from_slice(&value.to_le_bytes());
        } else {
            self.bytes.extend_from_slice(&value.to_be_bytes());
        }
    }

    fn i32(&mut self, value: i32) {
        self.u32(value as u32);
    }

    fn u64(&mut self, value: u64) {
        if self.little {
            self.bytes.extend_from_slice(&value.to_le_bytes());
        } else {
            self.bytes.extend_from_slice(&value.to_be_bytes());
        }
    }

    fn i64(&mut self, value: i64) {
        self.u64(value as u64);
    }

    fn f64(&mut self, value: f64) {
        if self.little {
            self.bytes.extend_from_slice(&value.to_le_bytes());
        } else {
            self.bytes.extend_from_slice(&value.to_be_bytes());
        }
    }

    fn varint(&mut self, mut value: u64) {
        let mut groups = Vec::new();
        loop {
            groups.push((value & 0x7f) as u8);
            value >>= 7;
            if value == 0 {
                break;
            }
        }
        groups.reverse();
        if let Some(last) = groups.last_mut() {
            *last |= 0x80;
        }
        self.bytes.extend_from_slice(&groups);
    }

    fn string_51(&mut self, value: Option<&[u8]>) {
        match value {
            None => self.u64(0),
            Some(bytes) => {
                self.u64((bytes.len() + 1) as u64);
                self.bytes(bytes);
                self.u8(0);
            }
        }
    }

    fn string_53(&mut self, value: Option<&[u8]>) {
        match value {
            None => self.u8(0),
            Some(bytes) => {
                let size = bytes.len() + 1;
                if size < 0xFF {
                    self.u8(size as u8);
                } else {
                    self.u8(0xFF);
                    self.u64(size as u64);
                }
                self.bytes(bytes);
            }
        }
    }

    fn string_54(&mut self, value: Option<&[u8]>) {
        match value {
            None => self.varint(0),
            Some(bytes) => {
                self.varint((bytes.len() + 1) as u64);
                self.bytes(bytes);
            }
        }
    }
}

fn lua_51(number: f64, string: &[u8]) -> Vec<u8> {
    let mut out = Writer::new(true);
    out.bytes(b"\x1bLua");
    out.u8(0x51);
    out.u8(0);
    out.u8(1);
    out.u8(4);
    out.u8(8);
    out.u8(4);
    out.u8(8);
    out.u8(0);
    out.string_51(Some(b"test51.lua"));
    out.i32(1);
    out.i32(3);
    out.u8(1);
    out.u8(1);
    out.u8(0);
    out.u8(2);
    out.i32(2);
    out.u32(0x0000_4001);
    out.u32(30);
    out.i32(2);
    out.u8(3);
    out.f64(number);
    out.u8(4);
    out.string_51(Some(string));
    out.i32(0);
    out.i32(2);
    out.i32(1);
    out.i32(2);
    out.i32(1);
    out.string_51(Some(b"x"));
    out.i32(0);
    out.i32(1);
    out.i32(1);
    out.string_51(Some(b"_ENV"));
    out.bytes
}

fn lua_52() -> Vec<u8> {
    let mut out = Writer::new(true);
    out.bytes(b"\x1bLua");
    out.u8(0x52);
    out.u8(0);
    out.u8(1);
    out.u8(4);
    out.u8(8);
    out.u8(4);
    out.u8(8);
    out.u8(0);
    out.bytes(&[0x19, 0x93, b'\r', b'\n', 0x1a, b'\n']);
    out.i32(4);
    out.i32(9);
    out.u8(2);
    out.u8(1);
    out.u8(3);
    out.i32(1);
    out.u32(0x0000_4001);
    out.i32(4);
    out.u8(0);
    out.u8(1);
    out.u8(1);
    out.u8(3);
    out.f64(1.5);
    out.u8(4);
    out.string_51(Some(b"lua52"));
    out.i32(0);
    out.i32(1);
    out.u8(0);
    out.u8(0);
    out.string_51(Some(b"lua52.lua"));
    out.i32(1);
    out.i32(4);
    out.i32(1);
    out.string_51(Some(b"v"));
    out.i32(0);
    out.i32(1);
    out.i32(1);
    out.string_51(Some(b"up"));
    out.bytes
}

fn lua_53(little: bool) -> Vec<u8> {
    let mut out = Writer::new(little);
    out.bytes(b"\x1bLua");
    out.u8(0x53);
    out.u8(0);
    out.bytes(&[0x19, 0x93, b'\r', b'\n', 0x1a, b'\n']);
    out.u8(4);
    out.u8(8);
    out.u8(8);
    out.u64(0x5678);
    out.f64(370.5);
    out.u8(0);
    out.string_53(Some(b"lua53.lua"));
    out.i32(5);
    out.i32(8);
    out.u8(1);
    out.u8(0);
    out.u8(2);
    out.i32(1);
    out.u32(0x0000_4001);
    out.i32(5);
    out.u8(0);
    out.u8(1);
    out.u8(1);
    out.u8(3);
    out.f64(2.5);
    out.u8(19);
    out.i64(99);
    out.u8(4);
    out.string_53(Some(b"hello"));
    out.i32(1);
    out.u8(0);
    out.u8(0);
    out.i32(0);
    out.i32(1);
    out.i32(7);
    out.i32(1);
    out.string_53(Some(b"x"));
    out.i32(0);
    out.i32(1);
    out.i32(1);
    out.string_53(Some(b"_ENV"));
    out.bytes
}

fn lua_54() -> Vec<u8> {
    let mut out = Writer::new(true);
    out.bytes(b"\x1bLua");
    out.u8(0x54);
    out.u8(0);
    out.bytes(&[0x19, 0x93, b'\r', b'\n', 0x1a, b'\n']);
    out.u8(4);
    out.u8(8);
    out.u8(8);
    out.u64(0x5678);
    out.f64(370.5);
    out.u8(0);
    out.string_54(Some(b"lua54.lua"));
    out.varint(10);
    out.varint(12);
    out.u8(2);
    out.u8(1);
    out.u8(3);
    out.varint(1);
    out.u32(0x0000_8003);
    out.varint(6);
    out.u8(0);
    out.u8(1);
    out.u8(17);
    out.u8(3);
    out.f64(3.5);
    out.u8(19);
    out.i64(-7);
    out.u8(4);
    out.string_54(Some(b"world"));
    out.varint(1);
    out.u8(0);
    out.u8(0);
    out.u8(0);
    out.varint(0);
    out.varint(2);
    out.u8(0);
    out.u8(1);
    out.varint(1);
    out.varint(0);
    out.varint(2);
    out.varint(1);
    out.string_54(Some(b"param"));
    out.varint(0);
    out.varint(1);
    out.varint(1);
    out.string_54(Some(b"_ENV"));
    out.bytes
}

#[test]
fn parses_lua_51_bytecode() {
    let value = parse_lua_bytecode(&lua_51(6.25, b"hello")).unwrap();
    assert_eq!(value["format"], "lua-bytecode");
    assert_eq!(value["header"]["version"], "5.1");
    assert_eq!(value["header"]["endianness"], "little");
    assert_eq!(value["header"]["int_size"], 4);
    assert_eq!(value["header"]["size_t_size"], 8);
    assert_eq!(value["header"]["instruction_size"], 4);
    assert_eq!(value["header"]["number_size"], 8);
    assert_eq!(value["header"]["size"], 12);
    let main = &value["main"];
    assert_eq!(main["source"], "test51.lua");
    assert_eq!(main["line_defined"], 1);
    assert_eq!(main["line_last_defined"], 3);
    assert_eq!(main["num_params"], 1);
    assert_eq!(main["is_vararg"], 0);
    assert_eq!(main["max_stack"], 2);
    assert_eq!(main["upvalue_count"], 1);
    assert_eq!(main["upvalues"][0]["name"], "_ENV");
    assert_eq!(main["instructions"]["count"], 2);
    assert_eq!(main["instructions"]["summary"][0]["name"], "LOADK");
    assert_eq!(main["instructions"]["summary"][0]["a"], 0);
    assert_eq!(main["instructions"]["summary"][0]["bx"], 1);
    assert_eq!(main["instructions"]["summary"][1]["name"], "RETURN");
    assert_eq!(main["instructions"]["summary_truncated"], false);
    assert_eq!(main["constants"][0]["type"], "number");
    assert_eq!(main["constants"][0]["value"], 6.25);
    assert_eq!(main["constants"][1]["type"], "string");
    assert_eq!(main["constants"][1]["value"], "hello");
    assert_eq!(main["constants"][1]["length"], 5);
    assert!(main.get("protos").unwrap().as_array().unwrap().is_empty());
    assert_eq!(main["debug"]["line_info"]["count"], 2);
    assert_eq!(main["debug"]["line_info"]["preview"], json!([1, 2]));
    assert_eq!(main["debug"]["locals_total"], 1);
    assert_eq!(main["debug"]["locals"][0]["name"], "x");
    assert_eq!(main["debug"]["upvalue_names"][0], "_ENV");
    assert_eq!(main["debug"]["upvalue_names_total"], 1);
}

#[test]
fn parses_lua_52_bytecode() {
    let value = parse_lua_bytecode(&lua_52()).unwrap();
    assert_eq!(value["header"]["version"], "5.2");
    assert_eq!(value["header"]["size"], 18);
    let main = &value["main"];
    assert_eq!(main["source"], "lua52.lua");
    assert_eq!(main["line_defined"], 4);
    assert_eq!(main["line_last_defined"], 9);
    assert_eq!(main["num_params"], 2);
    assert_eq!(main["is_vararg"], 1);
    assert_eq!(main["upvalue_count"], 1);
    assert_eq!(main["upvalues"][0]["instack"], 0);
    assert_eq!(main["upvalues"][0]["idx"], 0);
    assert_eq!(main["upvalues"][0]["name"], "up");
    assert_eq!(main["constants"][0]["type"], "nil");
    assert_eq!(main["constants"][1]["type"], "boolean");
    assert_eq!(main["constants"][1]["value"], true);
    assert_eq!(main["constants"][2]["value"], 1.5);
    assert_eq!(main["constants"][3]["value"], "lua52");
    assert_eq!(main["instructions"]["summary"][0]["name"], "LOADK");
    assert_eq!(main["debug"]["locals"][0]["name"], "v");
}

#[test]
fn parses_lua_53_little_and_big_endian() {
    for little in [true, false] {
        let value = parse_lua_bytecode(&lua_53(little)).unwrap();
        assert_eq!(value["header"]["version"], "5.3");
        assert_eq!(
            value["header"]["endianness"],
            if little { "little" } else { "big" }
        );
        assert_eq!(value["header"]["integer_size"], 8);
        assert_eq!(value["header"]["number_size"], 8);
        assert_eq!(value["header"]["size"], 31);
        let main = &value["main"];
        assert_eq!(main["source"], "lua53.lua");
        assert_eq!(main["line_defined"], 5);
        assert_eq!(main["line_last_defined"], 8);
        assert_eq!(main["num_params"], 1);
        assert_eq!(main["is_vararg"], 0);
        assert_eq!(main["upvalue_count"], 1);
        assert_eq!(main["upvalues"][0]["idx"], 0);
        assert_eq!(main["upvalues"][0]["name"], "_ENV");
        assert_eq!(main["instructions"]["summary"][0]["name"], "LOADK");
        assert_eq!(main["instructions"]["summary"][0]["bx"], 1);
        assert_eq!(main["constants"][2]["type"], "number");
        assert_eq!(main["constants"][2]["value"], 2.5);
        assert_eq!(main["constants"][3]["type"], "integer");
        assert_eq!(main["constants"][3]["value"], 99);
        assert_eq!(main["constants"][4]["value"], "hello");
        assert_eq!(main["debug"]["locals"][0]["name"], "x");
    }
}

#[test]
fn parses_lua_54_bytecode() {
    let value = parse_lua_bytecode(&lua_54()).unwrap();
    assert_eq!(value["header"]["version"], "5.4");
    assert_eq!(value["header"]["size"], 31);
    assert_eq!(value["header"]["size_t_size"], Value::Null);
    let main = &value["main"];
    assert_eq!(main["source"], "lua54.lua");
    assert_eq!(main["line_defined"], 10);
    assert_eq!(main["line_last_defined"], 12);
    assert_eq!(main["num_params"], 2);
    assert_eq!(main["is_vararg"], 1);
    assert_eq!(main["max_stack"], 3);
    assert_eq!(main["upvalue_count"], 1);
    assert_eq!(main["upvalues"][0]["instack"], 0);
    assert_eq!(main["upvalues"][0]["idx"], 0);
    assert_eq!(main["upvalues"][0]["kind"], 0);
    assert_eq!(main["upvalues"][0]["name"], "_ENV");
    assert_eq!(main["instructions"]["count"], 1);
    assert_eq!(main["instructions"]["summary"][0]["name"], "LOADK");
    assert_eq!(main["instructions"]["summary"][0]["opcode"], 3);
    assert_eq!(main["instructions"]["summary"][0]["bx"], 1);
    assert_eq!(main["constants"][0]["type"], "nil");
    assert_eq!(main["constants"][1]["type"], "boolean");
    assert_eq!(main["constants"][1]["value"], false);
    assert_eq!(main["constants"][2]["type"], "boolean");
    assert_eq!(main["constants"][2]["value"], true);
    assert_eq!(main["constants"][3]["value"], 3.5);
    assert_eq!(main["constants"][4]["type"], "integer");
    assert_eq!(main["constants"][4]["value"], -7);
    assert_eq!(main["constants"][5]["value"], "world");
    assert_eq!(main["debug"]["line_info"]["count"], 2);
    assert_eq!(main["debug"]["line_info"]["preview"], json!([0, 1]));
    assert_eq!(main["debug"]["absolute_line_info"]["count"], 1);
    assert_eq!(main["debug"]["absolute_line_info"]["preview"][0]["line"], 2);
    assert_eq!(main["debug"]["locals"][0]["name"], "param");
    assert_eq!(main["debug"]["locals"][0]["startpc"], 0);
    assert_eq!(main["debug"]["locals"][0]["endpc"], 1);
}

#[test]
fn rejects_malformed_and_truncated_lua_bytecode() {
    assert!(parse_lua_bytecode(b"\x1bLua").is_err());
    let mut bad_version = lua_51(1.0, b"x");
    bad_version[4] = 0x55;
    assert!(parse_lua_bytecode(&bad_version).is_err());
    let mut bad_format = lua_51(1.0, b"x");
    bad_format[5] = 1;
    assert!(parse_lua_bytecode(&bad_format).is_err());
    let mut bad_endian = lua_51(1.0, b"x");
    bad_endian[6] = 2;
    assert!(parse_lua_bytecode(&bad_endian).is_err());

    let mut bad_data = lua_53(true);
    bad_data[6] = 0;
    assert!(parse_lua_bytecode(&bad_data).is_err());
    let mut bad_integer = lua_53(true);
    bad_integer[15] ^= 0xff;
    assert!(parse_lua_bytecode(&bad_integer).is_err());
    let mut bad_number = lua_53(true);
    bad_number[30] ^= 0x7f;
    assert!(parse_lua_bytecode(&bad_number).is_err());

    for mut file in [lua_51(1.0, b"x"), lua_52(), lua_53(true), lua_54()] {
        let original = file.clone();
        assert!(parse_lua_bytecode(&original).is_ok());
        file.pop();
        assert!(parse_lua_bytecode(&file).is_err());
        let mut trailing = original.clone();
        trailing.push(0);
        assert!(parse_lua_bytecode(&trailing).is_err());
        assert!(parse_lua_bytecode(&original[..1]).is_err());
    }

    // Excessive constant count is rejected before any allocation loop.
    let mut huge = lua_51(1.0, b"x");
    let constant_count_offset = huge
        .windows(4)
        .position(|window| window == 2i32.to_le_bytes())
        .unwrap();
    huge[constant_count_offset..constant_count_offset + 4]
        .copy_from_slice(&0x7fff_ffffi32.to_le_bytes());
    assert!(parse_lua_bytecode(&huge).is_err());

    assert!(!looks_like_lua_bytecode(b"not lua"));
    assert!(looks_like_lua_bytecode(b"\x1bLua\x54"));
}

#[test]
fn serialization_is_deterministic() {
    for file in [lua_51(1.5, b"x"), lua_52(), lua_53(true), lua_54()] {
        let first = serde_json::to_string(&parse_lua_bytecode(&file).unwrap()).unwrap();
        let second = serde_json::to_string(&parse_lua_bytecode(&file).unwrap()).unwrap();
        assert_eq!(first, second);
    }
}
