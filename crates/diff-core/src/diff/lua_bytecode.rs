//! Bounded, panic-safe parser for Lua 5.1–5.4 precompiled bytecode (`luac`).
//!
//! Supports native (little/big-endian) headers, 4/8-byte integer/number sizes,
//! function prototypes, constants, upvalues, nested prototypes and debug
//! information while enforcing strict bounds on counts, strings and nesting.

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

const MAX_PROTO_DEPTH: usize = 64;
const MAX_PROTOS: usize = 10_000;
const MAX_CONSTANTS_PER_PROTO: usize = 100_000;
const MAX_CONSTANTS_TOTAL: usize = 500_000;
const MAX_INSTRUCTIONS_PER_PROTO: usize = 1_000_000;
const MAX_INSTRUCTIONS_TOTAL: usize = 4_000_000;
const MAX_INSTRUCTION_SUMMARY: usize = 256;
const MAX_STRING_BYTES: usize = 16 * 1024 * 1024;
const MAX_DEBUG_ENTRIES: usize = 200_000;
const MAX_DEBUG_JSON: usize = 1_024;
const MAX_LINEINFO_PREVIEW: usize = 32;
const MAX_STRING_TEXT: usize = 4_096;
const PREVIEW_CHARS: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LuaVersion {
    V51,
    V52,
    V53,
    V54,
}

impl LuaVersion {
    fn text(self) -> &'static str {
        match self {
            Self::V51 => "5.1",
            Self::V52 => "5.2",
            Self::V53 => "5.3",
            Self::V54 => "5.4",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Endian {
    Little,
    Big,
}

impl Endian {
    fn text(self) -> &'static str {
        match self {
            Self::Little => "little",
            Self::Big => "big",
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct LuaHeader {
    version: LuaVersion,
    format: u8,
    endian: Endian,
    int_size: usize,
    size_t_size: Option<usize>,
    instruction_size: usize,
    integer_size: Option<usize>,
    number_size: usize,
    integral: bool,
    header_size: usize,
}

fn hex_digest(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut output = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(output, "{byte:02x}");
    }
    output
}

fn hex_bytes(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(output, "{byte:02x}");
    }
    output
}

fn float_json(value: f64) -> Value {
    if value.is_finite() {
        serde_json::Number::from_f64(value)
            .map(Value::Number)
            .unwrap_or(Value::Null)
    } else if value.is_nan() {
        Value::String("nan".to_string())
    } else if value.is_sign_negative() {
        Value::String("-inf".to_string())
    } else {
        Value::String("inf".to_string())
    }
}

struct Reader<'a> {
    data: &'a [u8],
    pos: usize,
    endian: Endian,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8], endian: Endian) -> Self {
        Self {
            data,
            pos: 0,
            endian,
        }
    }

    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn slice(&mut self, length: usize) -> Result<&'a [u8], String> {
        let end = self
            .pos
            .checked_add(length)
            .ok_or_else(|| "Lua bytecode offset overflow".to_string())?;
        let slice = self
            .data
            .get(self.pos..end)
            .ok_or_else(|| "truncated Lua bytecode".to_string())?;
        self.pos = end;
        Ok(slice)
    }

    fn u8(&mut self) -> Result<u8, String> {
        let byte = *self
            .data
            .get(self.pos)
            .ok_or_else(|| "truncated Lua bytecode".to_string())?;
        self.pos += 1;
        Ok(byte)
    }

    fn bytes(&mut self, length: usize) -> Result<&'a [u8], String> {
        self.slice(length)
    }

    fn read_unsigned(&mut self, size: usize) -> Result<u64, String> {
        if size == 0 || size > 8 {
            return Err(format!("unsupported Lua integer size {size}"));
        }
        let bytes = self.slice(size)?;
        let mut value = 0u64;
        match self.endian {
            Endian::Little => {
                for (index, &byte) in bytes.iter().enumerate() {
                    value |= u64::from(byte) << (index * 8);
                }
            }
            Endian::Big => {
                for &byte in bytes {
                    value = (value << 8) | u64::from(byte);
                }
            }
        }
        Ok(value)
    }

    fn read_signed(&mut self, size: usize) -> Result<i64, String> {
        if size == 0 || size > 8 {
            return Err(format!("unsupported Lua integer size {size}"));
        }
        let raw = self.read_unsigned(size)?;
        if size == 8 {
            Ok(raw as i64)
        } else {
            let shift = 64 - size * 8;
            Ok(((raw << shift) as i64) >> shift)
        }
    }

    fn read_f32(&mut self) -> Result<f32, String> {
        let bytes = self.slice(4)?;
        let mut raw = [0u8; 4];
        raw.copy_from_slice(bytes);
        Ok(match self.endian {
            Endian::Little => f32::from_le_bytes(raw),
            Endian::Big => f32::from_be_bytes(raw),
        })
    }

    fn read_f64(&mut self) -> Result<f64, String> {
        let bytes = self.slice(8)?;
        let mut raw = [0u8; 8];
        raw.copy_from_slice(bytes);
        Ok(match self.endian {
            Endian::Little => f64::from_le_bytes(raw),
            Endian::Big => f64::from_be_bytes(raw),
        })
    }

    fn read_varint(&mut self) -> Result<u64, String> {
        const MAX_VARINT_BYTES: usize = 10;
        let mut value = 0u64;
        for _ in 0..MAX_VARINT_BYTES {
            let byte = self.u8()?;
            if value > (u64::MAX >> 7) {
                return Err("Lua varint overflow".to_string());
            }
            value = (value << 7) | u64::from(byte & 0x7f);
            if byte & 0x80 != 0 {
                return Ok(value);
            }
        }
        Err("Lua varint is too long".to_string())
    }

    fn read_varint_int(&mut self) -> Result<i64, String> {
        let value = self.read_varint()?;
        if value > i32::MAX as u64 {
            return Err("Lua integer exceeds 32-bit range".to_string());
        }
        Ok(value as i64)
    }

    fn read_int_field(&mut self, header: &LuaHeader) -> Result<i64, String> {
        if header.version == LuaVersion::V54 {
            self.read_varint_int()
        } else {
            self.read_signed(header.int_size)
        }
    }

    fn read_count(
        &mut self,
        header: &LuaHeader,
        context: &str,
        maximum: usize,
    ) -> Result<usize, String> {
        let value = self.read_int_field(header)?;
        if value < 0 {
            return Err(format!("negative Lua {context}"));
        }
        let value = value as u64;
        if value > maximum as u64 {
            return Err(format!("Lua {context} exceeds the {maximum} limit"));
        }
        Ok(value as usize)
    }

    fn read_varint_count(&mut self, context: &str, maximum: usize) -> Result<usize, String> {
        let value = self.read_varint()?;
        if value > maximum as u64 {
            return Err(format!("Lua {context} exceeds the {maximum} limit"));
        }
        Ok(value as usize)
    }
}

#[derive(Clone)]
struct LuaString {
    len: usize,
    digest: String,
    text: Option<String>,
}

impl LuaString {
    fn display(&self) -> String {
        self.text
            .clone()
            .unwrap_or_else(|| format!("<{} bytes sha256:{}>", self.len, self.digest))
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> (String, bool) {
    let mut output = String::new();
    let mut truncated = false;
    for (index, ch) in text.chars().enumerate() {
        if index >= max_chars {
            truncated = true;
            break;
        }
        output.push(ch);
    }
    (output, truncated)
}

fn read_lua_string(
    reader: &mut Reader<'_>,
    header: &LuaHeader,
) -> Result<Option<LuaString>, String> {
    let size_including_nul = match header.version {
        LuaVersion::V51 | LuaVersion::V52 => {
            let size_t_size = header
                .size_t_size
                .ok_or_else(|| "missing Lua size_t size".to_string())?;
            reader.read_unsigned(size_t_size)?
        }
        LuaVersion::V53 => {
            let first = reader.u8()?;
            if first == 0xFF {
                let size_t_size = header.size_t_size.unwrap_or(8);
                reader.read_unsigned(size_t_size)?
            } else {
                u64::from(first)
            }
        }
        LuaVersion::V54 => reader.read_varint()?,
    };
    if size_including_nul == 0 {
        return Ok(None);
    }
    if size_including_nul > (MAX_STRING_BYTES as u64) + 1 {
        return Err(format!(
            "Lua string exceeds the {MAX_STRING_BYTES} byte limit"
        ));
    }
    let size_including_nul = size_including_nul as usize;
    let content_len = size_including_nul - 1;
    let content = match header.version {
        LuaVersion::V51 | LuaVersion::V52 => {
            // Lua 5.1/5.2 persist the trailing NUL as part of the string.
            let all = reader.bytes(size_including_nul)?;
            all.get(..content_len)
                .ok_or_else(|| "invalid Lua string length".to_string())?
        }
        LuaVersion::V53 | LuaVersion::V54 => reader.bytes(content_len)?,
    };
    let digest = hex_digest(content);
    let text = if content_len <= MAX_STRING_TEXT {
        Some(String::from_utf8_lossy(content).into_owned())
    } else {
        None
    };
    Ok(Some(LuaString {
        len: content_len,
        digest,
        text,
    }))
}

fn required_lua_string(
    reader: &mut Reader<'_>,
    header: &LuaHeader,
    context: &str,
) -> Result<LuaString, String> {
    read_lua_string(reader, header)?.ok_or_else(|| format!("missing Lua {context} string"))
}

fn lua_string_json(value: Option<&LuaString>) -> Value {
    match value {
        Some(text) => Value::String(text.display()),
        None => Value::Null,
    }
}

fn constant_string_json(value: &LuaString) -> Value {
    let (preview, mut truncated) = match &value.text {
        Some(text) => truncate_chars(text, PREVIEW_CHARS),
        None => (
            format!("<{} bytes sha256:{}>", value.len, value.digest),
            true,
        ),
    };
    if value.text.is_none() {
        truncated = true;
    }
    let mut object = Map::new();
    object.insert("type".to_string(), Value::String("string".to_string()));
    object.insert("length".to_string(), Value::from(value.len));
    object.insert("digest".to_string(), Value::String(value.digest.clone()));
    object.insert("value".to_string(), Value::String(preview));
    if truncated {
        object.insert("truncated".to_string(), Value::Bool(true));
    }
    Value::Object(object)
}

fn constant_json(kind: &str, value: Value) -> Value {
    json!({"type": kind, "value": value})
}

#[derive(Debug, Clone, Copy)]
enum IntegerValue {
    Float(f64),
    Integer(i64),
}

fn read_float_number(reader: &mut Reader<'_>, header: &LuaHeader) -> Result<f64, String> {
    match header.number_size {
        4 => Ok(f64::from(reader.read_f32()?)),
        8 => reader.read_f64(),
        other => Err(format!("unsupported Lua number size {other}")),
    }
}

fn read_integral_number(reader: &mut Reader<'_>, header: &LuaHeader) -> Result<i64, String> {
    match header.number_size {
        4 | 8 => reader.read_signed(header.number_size),
        other => Err(format!("unsupported Lua integer size {other}")),
    }
}

fn read_lua_number(reader: &mut Reader<'_>, header: &LuaHeader) -> Result<IntegerValue, String> {
    if header.integral {
        Ok(IntegerValue::Integer(read_integral_number(reader, header)?))
    } else {
        Ok(IntegerValue::Float(read_float_number(reader, header)?))
    }
}

fn read_lua_integer(reader: &mut Reader<'_>, header: &LuaHeader) -> Result<i64, String> {
    match header.integer_size {
        Some(4) => reader.read_signed(4),
        Some(8) => reader.read_signed(8),
        Some(other) => Err(format!("unsupported Lua integer size {other}")),
        None => Err("missing Lua integer size".to_string()),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OpMode {
    Abc,
    Abx,
    AsBx,
    Ax,
    Jump54,
}

const OPCODES_51: &[&str] = &[
    "MOVE",
    "LOADK",
    "LOADBOOL",
    "LOADNIL",
    "GETUPVAL",
    "GETGLOBAL",
    "GETTABLE",
    "SETGLOBAL",
    "SETUPVAL",
    "SETTABLE",
    "NEWTABLE",
    "SELF",
    "ADD",
    "SUB",
    "MUL",
    "DIV",
    "MOD",
    "POW",
    "UNM",
    "NOT",
    "LEN",
    "CONCAT",
    "JMP",
    "EQ",
    "LT",
    "LE",
    "TEST",
    "TESTSET",
    "CALL",
    "TAILCALL",
    "RETURN",
    "FORLOOP",
    "FORPREP",
    "TFORLOOP",
    "SETLIST",
    "CLOSE",
    "CLOSURE",
    "VARARG",
];

const OPCODES_52: &[&str] = &[
    "MOVE", "LOADK", "LOADKX", "LOADBOOL", "LOADNIL", "GETUPVAL", "GETTABUP", "GETTABLE",
    "SETTABUP", "SETUPVAL", "SETTABLE", "NEWTABLE", "SELF", "ADD", "SUB", "MUL", "DIV", "MOD",
    "POW", "UNM", "NOT", "LEN", "CONCAT", "JMP", "EQ", "LT", "LE", "TEST", "TESTSET", "CALL",
    "TAILCALL", "RETURN", "FORLOOP", "FORPREP", "TFORCALL", "TFORLOOP", "SETLIST", "CLOSURE",
    "VARARG", "EXTRAARG",
];

const OPCODES_53: &[&str] = &[
    "MOVE", "LOADK", "LOADKX", "LOADBOOL", "LOADNIL", "GETUPVAL", "GETTABUP", "GETTABLE",
    "SETTABUP", "SETUPVAL", "SETTABLE", "NEWTABLE", "SELF", "ADD", "SUB", "MUL", "MOD", "POW",
    "DIV", "IDIV", "BAND", "BOR", "BXOR", "SHL", "SHR", "UNM", "BNOT", "NOT", "LEN", "CONCAT",
    "JMP", "EQ", "LT", "LE", "TEST", "TESTSET", "CALL", "TAILCALL", "RETURN", "FORLOOP", "FORPREP",
    "TFORCALL", "TFORLOOP", "SETLIST", "CLOSURE", "VARARG", "EXTRAARG",
];

const OPCODES_54: &[&str] = &[
    "MOVE",
    "LOADI",
    "LOADF",
    "LOADK",
    "LOADKX",
    "LOADFALSE",
    "LFALSESKIP",
    "LOADTRUE",
    "LOADNIL",
    "GETUPVAL",
    "SETUPVAL",
    "GETTABUP",
    "GETTABLE",
    "GETI",
    "GETFIELD",
    "SETTABUP",
    "SETTABLE",
    "SETI",
    "SETFIELD",
    "NEWTABLE",
    "SELF",
    "ADDI",
    "ADDK",
    "SUBK",
    "MULK",
    "MODK",
    "POWK",
    "DIVK",
    "IDIVK",
    "BANDK",
    "BORK",
    "BXORK",
    "SHRI",
    "SHLI",
    "ADD",
    "SUB",
    "MUL",
    "MOD",
    "POW",
    "DIV",
    "IDIV",
    "BAND",
    "BOR",
    "BXOR",
    "SHL",
    "SHR",
    "MMBIN",
    "MMBINI",
    "MMBINK",
    "UNM",
    "BNOT",
    "NOT",
    "LEN",
    "CONCAT",
    "CLOSE",
    "TBC",
    "JMP",
    "EQ",
    "LT",
    "LE",
    "EQK",
    "EQI",
    "LTI",
    "LEI",
    "GTI",
    "GEI",
    "TEST",
    "TESTSET",
    "CALL",
    "TAILCALL",
    "RETURN",
    "RETURN0",
    "RETURN1",
    "FORLOOP",
    "FORPREP",
    "TFORPREP",
    "TFORCALL",
    "TFORLOOP",
    "SETLIST",
    "CLOSURE",
    "VARARG",
    "VARARGPREP",
    "EXTRAARG",
];

fn opcode_info(version: LuaVersion, opcode: u32) -> (&'static str, OpMode) {
    let (names, default_mode) = match version {
        LuaVersion::V51 => (OPCODES_51, OpMode::Abc),
        LuaVersion::V52 => (OPCODES_52, OpMode::Abc),
        LuaVersion::V53 => (OPCODES_53, OpMode::Abc),
        LuaVersion::V54 => (OPCODES_54, OpMode::Abc),
    };
    let name = names.get(opcode as usize).copied().unwrap_or("UNKNOWN");
    let mode = if name == "UNKNOWN" {
        default_mode
    } else {
        match (version, name) {
            (LuaVersion::V51, "LOADK")
            | (LuaVersion::V51, "GETGLOBAL")
            | (LuaVersion::V51, "SETGLOBAL")
            | (LuaVersion::V51, "CLOSURE")
            | (LuaVersion::V52, "LOADK")
            | (LuaVersion::V52, "LOADKX")
            | (LuaVersion::V52, "CLOSURE")
            | (LuaVersion::V53, "LOADK")
            | (LuaVersion::V53, "LOADKX")
            | (LuaVersion::V53, "CLOSURE")
            | (LuaVersion::V54, "LOADK")
            | (LuaVersion::V54, "LOADKX")
            | (LuaVersion::V54, "CLOSURE") => OpMode::Abx,
            (LuaVersion::V51, "JMP")
            | (LuaVersion::V51, "FORLOOP")
            | (LuaVersion::V51, "FORPREP")
            | (LuaVersion::V52, "JMP")
            | (LuaVersion::V52, "FORLOOP")
            | (LuaVersion::V52, "FORPREP")
            | (LuaVersion::V52, "TFORLOOP")
            | (LuaVersion::V53, "JMP")
            | (LuaVersion::V53, "FORLOOP")
            | (LuaVersion::V53, "FORPREP")
            | (LuaVersion::V53, "TFORLOOP") => OpMode::AsBx,
            (LuaVersion::V52, "EXTRAARG")
            | (LuaVersion::V53, "EXTRAARG")
            | (LuaVersion::V54, "EXTRAARG") => OpMode::Ax,
            (LuaVersion::V54, "JMP")
            | (LuaVersion::V54, "FORLOOP")
            | (LuaVersion::V54, "FORPREP")
            | (LuaVersion::V54, "TFORPREP")
            | (LuaVersion::V54, "TFORLOOP") => OpMode::Jump54,
            _ => OpMode::Abc,
        }
    };
    (name, mode)
}

fn decode_instruction_summary(
    version: LuaVersion,
    endian: Endian,
    code: &[u8],
) -> (Vec<Value>, bool) {
    let instruction_count = code.len() / 4;
    let limit = instruction_count.min(MAX_INSTRUCTION_SUMMARY);
    let mut summary = Vec::with_capacity(limit);
    for index in 0..limit {
        let Some(slice) = code.get(index * 4..index * 4 + 4) else {
            break;
        };
        let mut raw_bytes = [0u8; 4];
        raw_bytes.copy_from_slice(slice);
        let raw = match endian {
            Endian::Little => u32::from_le_bytes(raw_bytes),
            Endian::Big => u32::from_be_bytes(raw_bytes),
        };
        let mut entry = Map::new();
        entry.insert("index".to_string(), Value::from(index));
        if version == LuaVersion::V54 {
            let opcode = raw & 0x7f;
            let (name, mode) = opcode_info(version, opcode);
            entry.insert("opcode".to_string(), Value::from(opcode));
            entry.insert("name".to_string(), Value::String(name.to_string()));
            match mode {
                OpMode::Abc => {
                    entry.insert("a".to_string(), Value::from((raw >> 7) & 0xff));
                    entry.insert("k".to_string(), Value::from((raw >> 15) & 1));
                    entry.insert("b".to_string(), Value::from((raw >> 16) & 0xff));
                    entry.insert("c".to_string(), Value::from((raw >> 24) & 0xff));
                }
                OpMode::Abx => {
                    entry.insert("a".to_string(), Value::from((raw >> 7) & 0xff));
                    entry.insert("bx".to_string(), Value::from((raw >> 15) & 0x1ffff));
                }
                OpMode::Jump54 => {
                    entry.insert("a".to_string(), Value::from((raw >> 7) & 0xff));
                    let bits = raw >> 7;
                    let signed = if bits & 0x0100_0000 != 0 {
                        (bits as i32).wrapping_sub(0x0200_0000)
                    } else {
                        bits as i32
                    };
                    entry.insert("sj".to_string(), Value::from(signed));
                }
                OpMode::Ax => {
                    entry.insert("ax".to_string(), Value::from(raw >> 7));
                }
                OpMode::AsBx => {
                    entry.insert("a".to_string(), Value::from((raw >> 7) & 0xff));
                    entry.insert("bx".to_string(), Value::from((raw >> 15) & 0x1ffff));
                }
            }
            if name == "UNKNOWN" {
                entry.insert("raw".to_string(), Value::String(format!("0x{raw:08x}")));
            }
        } else {
            let opcode = raw & 0x3f;
            let (name, mode) = opcode_info(version, opcode);
            entry.insert("opcode".to_string(), Value::from(opcode));
            entry.insert("name".to_string(), Value::String(name.to_string()));
            let a = (raw >> 6) & 0xff;
            let b = (raw >> 23) & 0x1ff;
            let c = (raw >> 14) & 0x1ff;
            let bx = (raw >> 14) & 0x3ffff;
            match mode {
                OpMode::Abc => {
                    entry.insert("a".to_string(), Value::from(a));
                    entry.insert("b".to_string(), Value::from(b));
                    entry.insert("c".to_string(), Value::from(c));
                }
                OpMode::Abx => {
                    entry.insert("a".to_string(), Value::from(a));
                    entry.insert("bx".to_string(), Value::from(bx));
                }
                OpMode::AsBx => {
                    entry.insert("a".to_string(), Value::from(a));
                    entry.insert("sbx".to_string(), Value::from(bx as i32 - 131_071));
                }
                OpMode::Ax => {
                    entry.insert("ax".to_string(), Value::from(raw >> 6));
                }
                OpMode::Jump54 => {
                    entry.insert("a".to_string(), Value::from(a));
                    entry.insert("bx".to_string(), Value::from(bx));
                }
            }
            if name == "UNKNOWN" {
                entry.insert("raw".to_string(), Value::String(format!("0x{raw:08x}")));
            }
        }
        summary.push(Value::Object(entry));
    }
    (summary, instruction_count > MAX_INSTRUCTION_SUMMARY)
}

struct ParseState {
    protos: usize,
    constants: usize,
    instructions: usize,
}

fn parse_maybe_number(reader: &mut Reader<'_>, header: &LuaHeader) -> Result<Value, String> {
    match read_lua_number(reader, header)? {
        IntegerValue::Float(value) => Ok(constant_json("number", float_json(value))),
        IntegerValue::Integer(value) => Ok(constant_json("integer", Value::from(value))),
    }
}

fn read_line_info_preview(
    version: LuaVersion,
    endian: Endian,
    int_size: usize,
    data: &[u8],
    count: usize,
) -> Vec<Value> {
    let preview_count = count.min(MAX_LINEINFO_PREVIEW);
    let mut preview = Vec::with_capacity(preview_count);
    match version {
        LuaVersion::V51 | LuaVersion::V52 | LuaVersion::V53 => {
            let entry_size = if version == LuaVersion::V53 {
                4
            } else {
                int_size
            };
            for index in 0..preview_count {
                let Some(start) = index.checked_mul(entry_size) else {
                    break;
                };
                let Some(end) = start.checked_add(entry_size) else {
                    break;
                };
                let Some(bytes) = data.get(start..end) else {
                    break;
                };
                let raw = match endian {
                    Endian::Little => {
                        let mut value = 0u64;
                        for (offset, &byte) in bytes.iter().enumerate() {
                            value |= u64::from(byte) << (offset * 8);
                        }
                        value
                    }
                    Endian::Big => {
                        let mut value = 0u64;
                        for &byte in bytes {
                            value = (value << 8) | u64::from(byte);
                        }
                        value
                    }
                };
                let value = if entry_size == 8 {
                    raw as i64
                } else {
                    let shift = 64 - entry_size * 8;
                    ((raw << shift) as i64) >> shift
                };
                preview.push(Value::from(value));
            }
        }
        LuaVersion::V54 => {
            for index in 0..preview_count {
                if let Some(&byte) = data.get(index) {
                    preview.push(Value::from(byte as i8));
                }
            }
        }
    }
    preview
}

type DebugParseResult = (Option<LuaString>, Value, Vec<Option<LuaString>>);

fn parse_debug(
    reader: &mut Reader<'_>,
    header: &LuaHeader,
    version: LuaVersion,
) -> Result<DebugParseResult, String> {
    let source = if version == LuaVersion::V52 {
        read_lua_string(reader, header)?
    } else {
        None
    };
    let line_info_entry_size = match version {
        LuaVersion::V51 | LuaVersion::V52 => header.int_size,
        LuaVersion::V53 => 4,
        LuaVersion::V54 => 1,
    };
    let line_info_count = if version == LuaVersion::V54 {
        reader.read_varint_count("line info count", MAX_DEBUG_ENTRIES)?
    } else {
        reader.read_count(header, "line info count", MAX_DEBUG_ENTRIES)?
    };
    let line_info_bytes = line_info_count
        .checked_mul(line_info_entry_size)
        .ok_or_else(|| "Lua line info size overflow".to_string())?;
    if line_info_bytes > reader.remaining() {
        return Err("truncated Lua line info".to_string());
    }
    let line_info_data = reader.bytes(line_info_bytes)?;
    let line_info_digest = hex_digest(line_info_data);
    let line_info_preview = read_line_info_preview(
        version,
        reader.endian,
        line_info_entry_size,
        line_info_data,
        line_info_count,
    );
    let mut line_info = Map::new();
    line_info.insert("count".to_string(), Value::from(line_info_count));
    line_info.insert("digest".to_string(), Value::String(line_info_digest));
    line_info.insert("preview".to_string(), Value::Array(line_info_preview));
    if line_info_count > MAX_LINEINFO_PREVIEW {
        line_info.insert("preview_truncated".to_string(), Value::Bool(true));
    }

    let absolute_line_info = if version == LuaVersion::V54 {
        let count = reader.read_varint_count("absolute line info count", MAX_DEBUG_ENTRIES)?;
        if count > reader.remaining() / 2 {
            return Err("truncated Lua absolute line info".to_string());
        }
        let mut hasher = Sha256::new();
        let mut preview = Vec::with_capacity(count.min(MAX_LINEINFO_PREVIEW));
        for index in 0..count {
            let pc = reader.read_varint()?;
            let line = reader.read_varint()?;
            hasher.update(pc.to_le_bytes());
            hasher.update(line.to_le_bytes());
            if index < MAX_LINEINFO_PREVIEW {
                preview.push(json!({"pc": pc, "line": line}));
            }
        }
        let digest = hasher.finalize();
        let mut digest_hex = String::with_capacity(digest.len() * 2);
        for byte in digest {
            use std::fmt::Write as _;
            let _ = write!(digest_hex, "{byte:02x}");
        }
        let mut object = Map::new();
        object.insert("count".to_string(), Value::from(count));
        object.insert("digest".to_string(), Value::String(digest_hex));
        object.insert("preview".to_string(), Value::Array(preview));
        if count > MAX_LINEINFO_PREVIEW {
            object.insert("preview_truncated".to_string(), Value::Bool(true));
        }
        Some(Value::Object(object))
    } else {
        None
    };

    let locals_count = if version == LuaVersion::V54 {
        reader.read_varint_count("local variable count", MAX_DEBUG_ENTRIES)?
    } else {
        reader.read_count(header, "local variable count", MAX_DEBUG_ENTRIES)?
    };
    let mut locals = Vec::with_capacity(locals_count.min(MAX_DEBUG_JSON));
    for index in 0..locals_count {
        let name = read_lua_string(reader, header)?;
        let startpc = reader.read_int_field(header)?;
        let endpc = reader.read_int_field(header)?;
        if index < MAX_DEBUG_JSON {
            locals.push(json!({
                "name": lua_string_json(name.as_ref()),
                "startpc": startpc,
                "endpc": endpc,
            }));
        }
    }

    let upvalue_names_count = if version == LuaVersion::V54 {
        reader.read_varint_count("upvalue name count", MAX_DEBUG_ENTRIES)?
    } else {
        reader.read_count(header, "upvalue name count", MAX_DEBUG_ENTRIES)?
    };
    let mut upvalue_names = Vec::with_capacity(upvalue_names_count.min(MAX_DEBUG_JSON));
    for _ in 0..upvalue_names_count {
        upvalue_names.push(read_lua_string(reader, header)?);
    }
    let upvalue_names_json: Vec<Value> = upvalue_names
        .iter()
        .take(MAX_DEBUG_JSON)
        .map(|name| lua_string_json(name.as_ref()))
        .collect();

    let mut debug = Map::new();
    debug.insert("line_info".to_string(), Value::Object(line_info));
    if let Some(absolute) = absolute_line_info {
        debug.insert("absolute_line_info".to_string(), absolute);
    }
    debug.insert("locals_total".to_string(), Value::from(locals_count));
    debug.insert("locals".to_string(), Value::Array(locals));
    if locals_count > MAX_DEBUG_JSON {
        debug.insert("locals_truncated".to_string(), Value::Bool(true));
    }
    debug.insert(
        "upvalue_names_total".to_string(),
        Value::from(upvalue_names_count),
    );
    debug.insert(
        "upvalue_names".to_string(),
        Value::Array(upvalue_names_json),
    );
    if upvalue_names_count > MAX_DEBUG_JSON {
        debug.insert("upvalue_names_truncated".to_string(), Value::Bool(true));
    }
    Ok((source, Value::Object(debug), upvalue_names))
}

fn build_upvalues(descriptors: &[Value], names: &[Option<LuaString>]) -> Vec<Value> {
    let count = descriptors.len().max(names.len()).min(MAX_DEBUG_JSON);
    let mut output = Vec::with_capacity(count);
    for index in 0..count {
        let name = names.get(index).cloned().flatten();
        if let Some(descriptor) = descriptors.get(index) {
            let mut entry = descriptor.as_object().cloned().unwrap_or_default();
            entry.insert("name".to_string(), lua_string_json(name.as_ref()));
            output.push(Value::Object(entry));
        } else {
            output.push(json!({"name": lua_string_json(name.as_ref())}));
        }
    }
    output
}

fn parse_upvalues_v52(
    reader: &mut Reader<'_>,
    header: &LuaHeader,
) -> Result<(usize, Vec<Value>), String> {
    let count = reader.read_count(header, "upvalue count", MAX_DEBUG_ENTRIES)?;
    let mut descriptors = Vec::with_capacity(count.min(MAX_DEBUG_JSON));
    for index in 0..count {
        let instack = reader.u8()?;
        let idx = reader.u8()?;
        if index < MAX_DEBUG_JSON {
            descriptors.push(json!({"instack": instack, "idx": idx}));
        }
    }
    Ok((count, descriptors))
}

fn parse_upvalues_v53(
    reader: &mut Reader<'_>,
    header: &LuaHeader,
    with_kind: bool,
) -> Result<(usize, Vec<Value>), String> {
    let count = if header.version == LuaVersion::V54 {
        reader.read_varint_count("upvalue count", MAX_DEBUG_ENTRIES)?
    } else {
        reader.read_count(header, "upvalue count", MAX_DEBUG_ENTRIES)?
    };
    let mut descriptors = Vec::with_capacity(count.min(MAX_DEBUG_JSON));
    for index in 0..count {
        let instack = reader.u8()?;
        let idx = reader.u8()?;
        if with_kind {
            let kind = reader.u8()?;
            if index < MAX_DEBUG_JSON {
                descriptors.push(json!({"instack": instack, "idx": idx, "kind": kind}));
            }
        } else if index < MAX_DEBUG_JSON {
            descriptors.push(json!({"instack": instack, "idx": idx}));
        }
    }
    Ok((count, descriptors))
}

fn parse_constants(
    reader: &mut Reader<'_>,
    header: &LuaHeader,
    state: &mut ParseState,
) -> Result<Vec<Value>, String> {
    let count = if header.version == LuaVersion::V54 {
        reader.read_varint_count("constant count", MAX_CONSTANTS_PER_PROTO)?
    } else {
        reader.read_count(header, "constant count", MAX_CONSTANTS_PER_PROTO)?
    };
    state.constants = state
        .constants
        .checked_add(count)
        .ok_or_else(|| "Lua constant count overflow".to_string())?;
    if state.constants > MAX_CONSTANTS_TOTAL {
        return Err(format!(
            "Lua constants exceed the {MAX_CONSTANTS_TOTAL} total limit"
        ));
    }
    let mut constants = Vec::with_capacity(count.min(4_096));
    for _ in 0..count {
        let tag = reader.u8()?;
        let entry = match header.version {
            LuaVersion::V51 | LuaVersion::V52 => match tag {
                0 => json!({"type": "nil"}),
                1 => {
                    let value = reader.u8()? != 0;
                    constant_json("boolean", Value::Bool(value))
                }
                3 => parse_maybe_number(reader, header)?,
                4 => {
                    let value = required_lua_string(reader, header, "constant")?;
                    constant_string_json(&value)
                }
                other => {
                    return Err(format!(
                        "unsupported Lua {} constant tag {other:#x}",
                        header.version.text()
                    ));
                }
            },
            LuaVersion::V53 => match tag {
                0 => json!({"type": "nil"}),
                1 => {
                    let value = reader.u8()? != 0;
                    constant_json("boolean", Value::Bool(value))
                }
                3 => {
                    let value = read_float_number(reader, header)?;
                    constant_json("number", float_json(value))
                }
                19 => {
                    let value = read_lua_integer(reader, header)?;
                    constant_json("integer", Value::from(value))
                }
                4 | 20 => {
                    let value = required_lua_string(reader, header, "constant")?;
                    constant_string_json(&value)
                }
                other => {
                    return Err(format!("unsupported Lua 5.3 constant tag {other:#x}"));
                }
            },
            LuaVersion::V54 => match tag {
                0 => json!({"type": "nil"}),
                1 => constant_json("boolean", Value::Bool(false)),
                17 => constant_json("boolean", Value::Bool(true)),
                3 => {
                    let value = read_float_number(reader, header)?;
                    constant_json("number", float_json(value))
                }
                19 => {
                    let value = read_lua_integer(reader, header)?;
                    constant_json("integer", Value::from(value))
                }
                4 | 20 => {
                    let value = required_lua_string(reader, header, "constant")?;
                    constant_string_json(&value)
                }
                other => {
                    return Err(format!("unsupported Lua 5.4 constant tag {other:#x}"));
                }
            },
        };
        constants.push(entry);
    }
    Ok(constants)
}

fn parse_code(
    reader: &mut Reader<'_>,
    header: &LuaHeader,
    state: &mut ParseState,
) -> Result<(usize, String, Vec<Value>, bool), String> {
    let count = if header.version == LuaVersion::V54 {
        reader.read_varint_count("instruction count", MAX_INSTRUCTIONS_PER_PROTO)?
    } else {
        reader.read_count(header, "instruction count", MAX_INSTRUCTIONS_PER_PROTO)?
    };
    state.instructions = state
        .instructions
        .checked_add(count)
        .ok_or_else(|| "Lua instruction count overflow".to_string())?;
    if state.instructions > MAX_INSTRUCTIONS_TOTAL {
        return Err(format!(
            "Lua instructions exceed the {MAX_INSTRUCTIONS_TOTAL} total limit"
        ));
    }
    let byte_count = count
        .checked_mul(header.instruction_size)
        .ok_or_else(|| "Lua instruction byte count overflow".to_string())?;
    let bytes = reader.bytes(byte_count)?;
    let digest = hex_digest(bytes);
    let (summary, summary_truncated) =
        decode_instruction_summary(header.version, header.endian, bytes);
    Ok((count, digest, summary, summary_truncated))
}

fn parse_proto(
    reader: &mut Reader<'_>,
    header: &LuaHeader,
    state: &mut ParseState,
    depth: usize,
    parent_source: Option<&LuaString>,
) -> Result<Value, String> {
    if depth > MAX_PROTO_DEPTH {
        return Err(format!(
            "Lua prototype nesting exceeds {MAX_PROTO_DEPTH} levels"
        ));
    }
    state.protos = state
        .protos
        .checked_add(1)
        .ok_or_else(|| "Lua prototype count overflow".to_string())?;
    if state.protos > MAX_PROTOS {
        return Err(format!("Lua prototypes exceed the {MAX_PROTOS} limit"));
    }

    let mut source = None;
    let mut upvalue_count = 0usize;
    let mut upvalues = Vec::new();

    let line_defined;
    let line_last_defined;
    let num_params;
    let is_vararg;
    let max_stack;

    match header.version {
        LuaVersion::V51 => {
            source = read_lua_string(reader, header)?;
            line_defined = reader.read_int_field(header)?;
            line_last_defined = reader.read_int_field(header)?;
            upvalue_count = usize::from(reader.u8()?);
            num_params = reader.u8()?;
            is_vararg = reader.u8()?;
            max_stack = reader.u8()?;
        }
        LuaVersion::V52 => {
            line_defined = reader.read_int_field(header)?;
            line_last_defined = reader.read_int_field(header)?;
            num_params = reader.u8()?;
            is_vararg = reader.u8()?;
            max_stack = reader.u8()?;
        }
        LuaVersion::V53 | LuaVersion::V54 => {
            source = read_lua_string(reader, header)?;
            line_defined = reader.read_int_field(header)?;
            line_last_defined = reader.read_int_field(header)?;
            num_params = reader.u8()?;
            is_vararg = reader.u8()?;
            max_stack = reader.u8()?;
        }
    }

    let (code_count, code_digest, instruction_summary, instruction_summary_truncated) =
        parse_code(reader, header, state)?;
    let constants = parse_constants(reader, header, state)?;

    match header.version {
        LuaVersion::V51 => {
            // Upvalues are only named in the debug section for 5.1. Seed
            // placeholder entries for each declared upvalue so debug names
            // merge into the right indices.
            for _ in 0..upvalue_count {
                if upvalues.len() < MAX_DEBUG_JSON {
                    upvalues.push(json!({}));
                } else {
                    break;
                }
            }
        }
        LuaVersion::V52 => {
            // Lua 5.2 stores nested prototypes inside the constants section,
            // before the upvalue descriptors. Parse order is handled below.
        }
        LuaVersion::V53 => {
            let (count, descriptors) = parse_upvalues_v53(reader, header, false)?;
            upvalue_count = count;
            upvalues = descriptors;
        }
        LuaVersion::V54 => {
            let (count, descriptors) = parse_upvalues_v53(reader, header, true)?;
            upvalue_count = count;
            upvalues = descriptors;
        }
    }

    let proto_count = if header.version == LuaVersion::V54 {
        reader.read_varint_count("nested prototype count", MAX_PROTOS)?
    } else {
        reader.read_count(header, "nested prototype count", MAX_PROTOS)?
    };
    let mut protos = Vec::with_capacity(proto_count.min(64));
    for _ in 0..proto_count {
        protos.push(parse_proto(
            reader,
            header,
            state,
            depth + 1,
            source.as_ref(),
        )?);
    }

    if header.version == LuaVersion::V52 {
        let (count, descriptors) = parse_upvalues_v52(reader, header)?;
        upvalue_count = count;
        upvalues = descriptors;
    }

    let (debug_source, debug, upvalue_names) = parse_debug(reader, header, header.version)?;
    if source.is_none() {
        source = debug_source.or_else(|| {
            if header.version == LuaVersion::V52 {
                None
            } else {
                parent_source.cloned()
            }
        });
    }
    let merged_upvalues = build_upvalues(&upvalues, &upvalue_names);

    let mut proto = Map::new();
    proto.insert("source".to_string(), lua_string_json(source.as_ref()));
    proto.insert("line_defined".to_string(), Value::from(line_defined));
    proto.insert(
        "line_last_defined".to_string(),
        Value::from(line_last_defined),
    );
    proto.insert("num_params".to_string(), Value::from(num_params));
    proto.insert("is_vararg".to_string(), Value::from(is_vararg));
    proto.insert("max_stack".to_string(), Value::from(max_stack));
    proto.insert("upvalue_count".to_string(), Value::from(upvalue_count));
    let upvalues_truncated = merged_upvalues.len() < upvalue_count;
    proto.insert("upvalues".to_string(), Value::Array(merged_upvalues));
    if upvalues_truncated {
        proto.insert("upvalues_truncated".to_string(), Value::Bool(true));
    }
    proto.insert(
        "instructions".to_string(),
        json!({
            "count": code_count,
            "digest": code_digest,
            "summary": instruction_summary,
            "summary_truncated": instruction_summary_truncated,
        }),
    );
    proto.insert("constants".to_string(), Value::Array(constants));
    proto.insert("protos".to_string(), Value::Array(protos));
    proto.insert("debug".to_string(), debug);
    Ok(Value::Object(proto))
}

fn parse_header(bytes: &[u8]) -> Result<(LuaHeader, usize), String> {
    if bytes.len() < 5 || !bytes.starts_with(b"\x1bLua") {
        return Err("invalid Lua bytecode signature".to_string());
    }
    let version = match bytes[4] {
        0x51 => LuaVersion::V51,
        0x52 => LuaVersion::V52,
        0x53 => LuaVersion::V53,
        0x54 => LuaVersion::V54,
        other => {
            return Err(format!("unsupported Lua bytecode version {other:#x}"));
        }
    };
    if bytes.len() < 6 {
        return Err("truncated Lua bytecode header".to_string());
    }
    let format = bytes[5];
    if format != 0 {
        return Err(format!("unsupported Lua bytecode format {format}"));
    }

    match version {
        LuaVersion::V51 => {
            if bytes.len() < 12 {
                return Err("truncated Lua 5.1 bytecode header".to_string());
            }
            let endian = match bytes[6] {
                0 => Endian::Big,
                1 => Endian::Little,
                other => {
                    return Err(format!("unsupported Lua endianness flag {other}"));
                }
            };
            let int_size = bytes[7] as usize;
            let size_t_size = bytes[8] as usize;
            let instruction_size = bytes[9] as usize;
            let number_size = bytes[10] as usize;
            let integral = bytes[11] != 0;
            validate_sizes(
                int_size,
                Some(size_t_size),
                instruction_size,
                None,
                number_size,
            )?;
            Ok((
                LuaHeader {
                    version,
                    format,
                    endian,
                    int_size,
                    size_t_size: Some(size_t_size),
                    instruction_size,
                    integer_size: None,
                    number_size,
                    integral,
                    header_size: 12,
                },
                12,
            ))
        }
        LuaVersion::V52 => {
            if bytes.len() < 18 {
                return Err("truncated Lua 5.2 bytecode header".to_string());
            }
            let expected_tail = [0x19, 0x93, b'\r', b'\n', 0x1a, b'\n'];
            if bytes.get(12..18) != Some(expected_tail.as_slice()) {
                return Err("corrupted Lua 5.2 bytecode header".to_string());
            }
            let endian = match bytes[6] {
                0 => Endian::Big,
                1 => Endian::Little,
                other => {
                    return Err(format!("unsupported Lua endianness flag {other}"));
                }
            };
            let int_size = bytes[7] as usize;
            let size_t_size = bytes[8] as usize;
            let instruction_size = bytes[9] as usize;
            let number_size = bytes[10] as usize;
            let integral = bytes[11] != 0;
            validate_sizes(
                int_size,
                Some(size_t_size),
                instruction_size,
                None,
                number_size,
            )?;
            Ok((
                LuaHeader {
                    version,
                    format,
                    endian,
                    int_size,
                    size_t_size: Some(size_t_size),
                    instruction_size,
                    integer_size: None,
                    number_size,
                    integral,
                    header_size: 18,
                },
                18,
            ))
        }
        LuaVersion::V53 | LuaVersion::V54 => {
            if bytes.len() < 15 {
                return Err("truncated Lua bytecode header".to_string());
            }
            let expected_data = [0x19, 0x93, b'\r', b'\n', 0x1a, b'\n'];
            if bytes.get(6..12) != Some(expected_data.as_slice()) {
                return Err("corrupted Lua bytecode header data".to_string());
            }
            let instruction_size = bytes[12] as usize;
            let integer_size = bytes[13] as usize;
            let number_size = bytes[14] as usize;
            if instruction_size != 4 {
                return Err(format!(
                    "unsupported Lua instruction size {instruction_size}"
                ));
            }
            if !matches!(integer_size, 4 | 8) {
                return Err(format!("unsupported Lua integer size {integer_size}"));
            }
            if !matches!(number_size, 4 | 8) {
                return Err(format!("unsupported Lua number size {number_size}"));
            }
            let int_bytes_end = 15usize
                .checked_add(integer_size)
                .ok_or_else(|| "Lua header overflow".to_string())?;
            let number_end = int_bytes_end
                .checked_add(number_size)
                .ok_or_else(|| "Lua header overflow".to_string())?;
            if bytes.len() < number_end {
                return Err("truncated Lua header format probes".to_string());
            }
            let int_probe = bytes
                .get(15..int_bytes_end)
                .ok_or_else(|| "truncated Lua integer probe".to_string())?;
            let int_le = unsigned_from_bytes(int_probe, Endian::Little);
            let int_be = unsigned_from_bytes(int_probe, Endian::Big);
            let endian = if int_le == 0x5678 {
                Endian::Little
            } else if int_be == 0x5678 {
                Endian::Big
            } else {
                return Err("Lua integer format mismatch".to_string());
            };
            let number_probe = bytes
                .get(int_bytes_end..number_end)
                .ok_or_else(|| "truncated Lua number probe".to_string())?;
            let number_value = match (number_size, endian) {
                (4, Endian::Little) => {
                    let mut raw = [0u8; 4];
                    raw.copy_from_slice(number_probe);
                    f64::from(f32::from_le_bytes(raw))
                }
                (4, Endian::Big) => {
                    let mut raw = [0u8; 4];
                    raw.copy_from_slice(number_probe);
                    f64::from(f32::from_be_bytes(raw))
                }
                (8, Endian::Little) => {
                    let mut raw = [0u8; 8];
                    raw.copy_from_slice(number_probe);
                    f64::from_le_bytes(raw)
                }
                (8, Endian::Big) => {
                    let mut raw = [0u8; 8];
                    raw.copy_from_slice(number_probe);
                    f64::from_be_bytes(raw)
                }
                _ => return Err("unsupported Lua number probe size".to_string()),
            };
            if !number_value.is_finite() || (number_value - 370.5).abs() > 1.0e-3 {
                return Err("Lua float format mismatch".to_string());
            }
            Ok((
                LuaHeader {
                    version,
                    format,
                    endian,
                    int_size: 4,
                    size_t_size: if version == LuaVersion::V53 {
                        Some(8)
                    } else {
                        None
                    },
                    instruction_size,
                    integer_size: Some(integer_size),
                    number_size,
                    integral: false,
                    header_size: number_end,
                },
                number_end,
            ))
        }
    }
}

fn unsigned_from_bytes(bytes: &[u8], endian: Endian) -> u64 {
    let mut value = 0u64;
    match endian {
        Endian::Little => {
            for (index, &byte) in bytes.iter().enumerate().take(8) {
                value |= u64::from(byte) << (index * 8);
            }
        }
        Endian::Big => {
            for &byte in bytes.iter().take(8) {
                value = (value << 8) | u64::from(byte);
            }
        }
    }
    value
}

fn validate_sizes(
    int_size: usize,
    size_t_size: Option<usize>,
    instruction_size: usize,
    integer_size: Option<usize>,
    number_size: usize,
) -> Result<(), String> {
    if !matches!(int_size, 4 | 8) {
        return Err(format!("unsupported Lua int size {int_size}"));
    }
    if let Some(size_t_size) = size_t_size
        && !matches!(size_t_size, 4 | 8)
    {
        return Err(format!("unsupported Lua size_t size {size_t_size}"));
    }
    if instruction_size != 4 {
        return Err(format!(
            "unsupported Lua instruction size {instruction_size}"
        ));
    }
    if let Some(integer_size) = integer_size
        && !matches!(integer_size, 4 | 8)
    {
        return Err(format!("unsupported Lua integer size {integer_size}"));
    }
    if !matches!(number_size, 4 | 8) {
        return Err(format!("unsupported Lua number size {number_size}"));
    }
    Ok(())
}

/// True when `bytes` begins with the Lua bytecode signature.
pub(crate) fn looks_like_lua_bytecode(bytes: &[u8]) -> bool {
    bytes.len() >= 4 && bytes.starts_with(b"\x1bLua")
}

fn header_json(header: &LuaHeader) -> Value {
    let mut object = Map::new();
    object.insert(
        "version".to_string(),
        Value::String(header.version.text().to_string()),
    );
    object.insert("format".to_string(), Value::from(header.format));
    object.insert(
        "endianness".to_string(),
        Value::String(header.endian.text().to_string()),
    );
    object.insert("int_size".to_string(), Value::from(header.int_size));
    object.insert(
        "size_t_size".to_string(),
        header.size_t_size.map(Value::from).unwrap_or(Value::Null),
    );
    object.insert(
        "instruction_size".to_string(),
        Value::from(header.instruction_size),
    );
    object.insert(
        "integer_size".to_string(),
        header.integer_size.map(Value::from).unwrap_or(Value::Null),
    );
    object.insert("number_size".to_string(), Value::from(header.number_size));
    object.insert("integral".to_string(), Value::Bool(header.integral));
    object.insert("size".to_string(), Value::from(header.header_size));
    Value::Object(object)
}

/// Parse Lua 5.1–5.4 bytecode into a deterministic semantic model.
pub fn parse_lua_bytecode(bytes: &[u8]) -> Result<Value, String> {
    let (header, header_len) = parse_header(bytes)?;
    let payload = bytes
        .get(header_len..)
        .ok_or_else(|| "truncated Lua bytecode header".to_string())?;
    let mut reader = Reader::new(payload, header.endian);
    let mut state = ParseState {
        protos: 0,
        constants: 0,
        instructions: 0,
    };
    if matches!(header.version, LuaVersion::V53 | LuaVersion::V54) {
        // Top-level closure upvalue count precedes the main prototype.
        let _closure_upvalues = reader.u8()?;
    }
    let main = parse_proto(&mut reader, &header, &mut state, 0, None)?;
    if reader.pos != payload.len() {
        return Err("trailing bytes after Lua bytecode".to_string());
    }
    let mut root = Map::new();
    root.insert(
        "format".to_string(),
        Value::String("lua-bytecode".to_string()),
    );
    root.insert("header".to_string(), header_json(&header));
    root.insert("main".to_string(), main);
    root.insert(
        "digest".to_string(),
        Value::String(hex_bytes(&Sha256::digest(bytes))),
    );
    Ok(Value::Object(root))
}

#[cfg(test)]
#[path = "../../tests/unit/diff/lua_bytecode.rs"]
mod tests;
