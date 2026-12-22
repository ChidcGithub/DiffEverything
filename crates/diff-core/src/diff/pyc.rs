//! Bounded, panic-safe parser for CPython `.pyc` files (2.7 through 3.14).
//!
//! The parser validates the magic/header (including PEP 552 timestamp and
//! hash-based headers), decodes the marshal payload with a bounded recursive
//! decoder, and emits a deterministic semantic model of the top-level code
//! object: identity, argument/flag metadata, bytecode digest, names/locals,
//! constants summary, line/exception table presence and nested code objects.

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::rc::Rc;

const MAX_MARSHAL_DEPTH: usize = 128;
const MAX_MARSHAL_OBJECTS: usize = 250_000;
const MAX_CONTAINER_ITEMS: usize = 100_000;
const MAX_STRING_BYTES: usize = 16 * 1024 * 1024;
const MAX_LONG_SHORTS: usize = 8_192;
const MAX_REFS: usize = 100_000;
const MAX_RETAINED_TOTAL: usize = 32 * 1024 * 1024;
const MAX_RETAINED_BYTES: usize = 64 * 1024;
const MAX_BYTES_TEXT: usize = 4_096;
const MAX_CONSTANT_ITEMS_JSON: usize = 128;
const MAX_NESTED_CODES_JSON: usize = 1_024;
const MAX_CODE_JSON_DEPTH: usize = 32;
const MAX_SUMMARY_STR_CHARS: usize = 256;
const MAX_SUMMARY_STR_BYTES: usize = 1_024;
const DIGEST_VISITS: usize = 500_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CodeSchema {
    Py27,
    Py3Legacy,
    Py38,
    Py311,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HeaderKind {
    Legacy8,
    Legacy12,
    Pep552,
}

struct MagicSpec {
    magic: u16,
    version: &'static str,
    schema: CodeSchema,
    header: HeaderKind,
}

const MAGICS: &[MagicSpec] = &[
    MagicSpec {
        magic: 62211,
        version: "2.7",
        schema: CodeSchema::Py27,
        header: HeaderKind::Legacy8,
    },
    MagicSpec {
        magic: 3131,
        version: "3.0",
        schema: CodeSchema::Py3Legacy,
        header: HeaderKind::Legacy8,
    },
    MagicSpec {
        magic: 3151,
        version: "3.1",
        schema: CodeSchema::Py3Legacy,
        header: HeaderKind::Legacy8,
    },
    MagicSpec {
        magic: 3180,
        version: "3.2",
        schema: CodeSchema::Py3Legacy,
        header: HeaderKind::Legacy8,
    },
    MagicSpec {
        magic: 3230,
        version: "3.3",
        schema: CodeSchema::Py3Legacy,
        header: HeaderKind::Legacy12,
    },
    MagicSpec {
        magic: 3310,
        version: "3.4",
        schema: CodeSchema::Py3Legacy,
        header: HeaderKind::Legacy12,
    },
    MagicSpec {
        magic: 3350,
        version: "3.5",
        schema: CodeSchema::Py3Legacy,
        header: HeaderKind::Legacy12,
    },
    MagicSpec {
        magic: 3351,
        version: "3.5",
        schema: CodeSchema::Py3Legacy,
        header: HeaderKind::Legacy12,
    },
    MagicSpec {
        magic: 3379,
        version: "3.6",
        schema: CodeSchema::Py3Legacy,
        header: HeaderKind::Legacy12,
    },
    MagicSpec {
        magic: 3394,
        version: "3.7",
        schema: CodeSchema::Py3Legacy,
        header: HeaderKind::Pep552,
    },
    MagicSpec {
        magic: 3413,
        version: "3.8",
        schema: CodeSchema::Py38,
        header: HeaderKind::Pep552,
    },
    MagicSpec {
        magic: 3425,
        version: "3.9",
        schema: CodeSchema::Py38,
        header: HeaderKind::Pep552,
    },
    MagicSpec {
        magic: 3439,
        version: "3.10",
        schema: CodeSchema::Py38,
        header: HeaderKind::Pep552,
    },
    MagicSpec {
        magic: 3495,
        version: "3.11",
        schema: CodeSchema::Py311,
        header: HeaderKind::Pep552,
    },
    MagicSpec {
        magic: 3531,
        version: "3.12",
        schema: CodeSchema::Py311,
        header: HeaderKind::Pep552,
    },
    MagicSpec {
        magic: 3571,
        version: "3.13",
        schema: CodeSchema::Py311,
        header: HeaderKind::Pep552,
    },
    MagicSpec {
        magic: 3627,
        version: "3.14",
        schema: CodeSchema::Py311,
        header: HeaderKind::Pep552,
    },
];

fn magic_spec(magic: u16) -> Option<&'static MagicSpec> {
    MAGICS.iter().find(|spec| spec.magic == magic)
}

/// True when `bytes` begins with a supported CPython magic (`u16` magic
/// followed by the `\r\n` marker used by CPython's on-disk format).
pub(crate) fn looks_like_pyc(bytes: &[u8]) -> bool {
    if bytes.len() < 4 || bytes.get(2..4) != Some(b"\r\n") {
        return false;
    }
    let magic = u16::from_le_bytes([bytes[0], bytes[1]]);
    magic_spec(magic).is_some()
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

fn float_json(bits: u64) -> Value {
    let value = f64::from_bits(bits);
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

#[derive(Clone)]
struct ByteValue {
    len: usize,
    digest: String,
    data: Option<Vec<u8>>,
    text: Option<String>,
}

impl ByteValue {
    fn summary_json(&self) -> Value {
        json!({"size": self.len, "digest": self.digest})
    }
}

#[derive(Clone)]
struct CodeObject {
    argcount: i32,
    posonlyargcount: i32,
    kwonlyargcount: i32,
    nlocals: i32,
    stacksize: i32,
    flags: i32,
    code: ByteValue,
    consts: MVal,
    names: Vec<String>,
    varnames: Vec<String>,
    freevars: Vec<String>,
    cellvars: Vec<String>,
    filename: String,
    name: String,
    qualname: Option<String>,
    firstlineno: i32,
    line_table: ByteValue,
    line_table_kind: &'static str,
    exception_table: Option<ByteValue>,
}

enum MarshalValue {
    Null,
    None,
    Bool(bool),
    StopIteration,
    Ellipsis,
    Int(i64),
    Long { negative: bool, digits: Vec<u16> },
    Float(u64),
    Complex(u64, u64),
    Str(String),
    Bytes(ByteValue),
    Tuple(Vec<MVal>),
    List(Vec<MVal>),
    Set(Vec<MVal>),
    FrozenSet(Vec<MVal>),
    Dict(Vec<(MVal, MVal)>),
    Slice(MVal, MVal, MVal),
    Code(Box<CodeObject>),
    Ref(usize),
}

type MVal = Rc<MarshalValue>;

struct Decoder<'a> {
    data: &'a [u8],
    pos: usize,
    refs: Vec<Option<MVal>>,
    objects: usize,
    retained: usize,
    schema: CodeSchema,
}

impl<'a> Decoder<'a> {
    fn new(data: &'a [u8], schema: CodeSchema) -> Self {
        Self {
            data,
            pos: 0,
            refs: Vec::new(),
            objects: 0,
            retained: 0,
            schema,
        }
    }

    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn take(&mut self) -> Result<u8, String> {
        let byte = *self
            .data
            .get(self.pos)
            .ok_or_else(|| "truncated marshal data".to_string())?;
        self.pos += 1;
        Ok(byte)
    }

    fn slice(&mut self, length: usize) -> Result<&'a [u8], String> {
        let end = self
            .pos
            .checked_add(length)
            .ok_or_else(|| "marshal offset overflow".to_string())?;
        let slice = self
            .data
            .get(self.pos..end)
            .ok_or_else(|| "truncated marshal data".to_string())?;
        self.pos = end;
        Ok(slice)
    }

    fn u16(&mut self) -> Result<u16, String> {
        let bytes = self.slice(2)?;
        Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    fn i32(&mut self) -> Result<i32, String> {
        let bytes = self.slice(4)?;
        Ok(i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn i64(&mut self) -> Result<i64, String> {
        let bytes = self.slice(8)?;
        let mut raw = [0u8; 8];
        raw.copy_from_slice(bytes);
        Ok(i64::from_le_bytes(raw))
    }

    fn f64(&mut self) -> Result<f64, String> {
        let bytes = self.slice(8)?;
        let mut raw = [0u8; 8];
        raw.copy_from_slice(bytes);
        Ok(f64::from_le_bytes(raw))
    }

    fn reserve_ref(&mut self, flag: bool) -> Result<Option<usize>, String> {
        if !flag {
            return Ok(None);
        }
        if self.refs.len() >= MAX_REFS {
            return Err(format!("marshal reference limit exceeded ({MAX_REFS})"));
        }
        let index = self.refs.len();
        self.refs.push(Some(Rc::new(MarshalValue::Ref(index))));
        Ok(Some(index))
    }

    fn replace_ref(&mut self, slot: Option<usize>, value: MVal) {
        if let Some(index) = slot
            && let Some(entry) = self.refs.get_mut(index)
        {
            *entry = Some(value);
        }
    }

    fn register_ref(&mut self, flag: bool, value: MVal) -> Result<MVal, String> {
        if flag {
            if self.refs.len() >= MAX_REFS {
                return Err(format!("marshal reference limit exceeded ({MAX_REFS})"));
            }
            self.refs.push(Some(value.clone()));
        }
        Ok(value)
    }

    fn reserve_retained(&mut self, bytes: usize) -> bool {
        if bytes > MAX_RETAINED_BYTES {
            return false;
        }
        let Some(total) = self.retained.checked_add(bytes) else {
            return false;
        };
        if total > MAX_RETAINED_TOTAL {
            return false;
        }
        self.retained = total;
        true
    }

    fn count_object(&mut self) -> Result<(), String> {
        self.objects = self
            .objects
            .checked_add(1)
            .ok_or_else(|| "marshal object count overflow".to_string())?;
        if self.objects > MAX_MARSHAL_OBJECTS {
            return Err(format!(
                "marshal object limit exceeded ({MAX_MARSHAL_OBJECTS})"
            ));
        }
        Ok(())
    }

    fn read_int_count(&mut self, context: &str) -> Result<usize, String> {
        let value = self.i32()?;
        if value < 0 {
            return Err(format!("negative {context} in marshal data"));
        }
        Ok(value as usize)
    }

    fn read_bytes_value(&mut self, length: usize) -> Result<ByteValue, String> {
        if length > MAX_STRING_BYTES {
            return Err(format!(
                "marshal string exceeds {MAX_STRING_BYTES} byte limit"
            ));
        }
        let bytes = self.slice(length)?;
        let digest = hex_digest(bytes);
        let mut data = None;
        let mut text = None;
        if self.reserve_retained(length) {
            let owned = bytes.to_vec();
            if length <= MAX_BYTES_TEXT {
                text = Some(String::from_utf8_lossy(&owned).into_owned());
            }
            data = Some(owned);
        }
        Ok(ByteValue {
            len: length,
            digest,
            data,
            text,
        })
    }

    fn read_unicode_string(&mut self, length: usize) -> Result<String, String> {
        if length > MAX_STRING_BYTES {
            return Err(format!(
                "marshal string exceeds {MAX_STRING_BYTES} byte limit"
            ));
        }
        let bytes = self.slice(length)?;
        let Some(total) = self.retained.checked_add(length) else {
            return Err("marshal string budget overflow".to_string());
        };
        if total > MAX_RETAINED_TOTAL {
            return Err(format!(
                "marshal string budget exceeded ({MAX_RETAINED_TOTAL} bytes)"
            ));
        }
        self.retained = total;
        Ok(String::from_utf8_lossy(bytes).into_owned())
    }

    fn read_ascii_string(&mut self, length: usize) -> Result<String, String> {
        if length > MAX_STRING_BYTES {
            return Err(format!(
                "marshal string exceeds {MAX_STRING_BYTES} byte limit"
            ));
        }
        let bytes = self.slice(length)?;
        let Some(total) = self.retained.checked_add(length) else {
            return Err("marshal string budget overflow".to_string());
        };
        if total > MAX_RETAINED_TOTAL {
            return Err(format!(
                "marshal string budget exceeded ({MAX_RETAINED_TOTAL} bytes)"
            ));
        }
        self.retained = total;
        Ok(String::from_utf8_lossy(bytes).into_owned())
    }

    fn read_long(&mut self) -> Result<MarshalValue, String> {
        let count = self.i32()?;
        if count == i32::MIN {
            return Err("invalid marshal long digit count".to_string());
        }
        let negative = count < 0;
        let digits_count = count.unsigned_abs() as usize;
        if digits_count > MAX_LONG_SHORTS {
            return Err(format!(
                "marshal long exceeds {MAX_LONG_SHORTS} digit limit"
            ));
        }
        if digits_count.saturating_mul(2) > self.remaining() {
            return Err("truncated marshal long digits".to_string());
        }
        let mut digits = Vec::with_capacity(digits_count.min(256));
        for _ in 0..digits_count {
            digits.push(self.u16()?);
        }
        Ok(MarshalValue::Long { negative, digits })
    }

    fn read_object(&mut self, depth: usize) -> Result<MVal, String> {
        if depth > MAX_MARSHAL_DEPTH {
            return Err(format!(
                "marshal nesting exceeds {MAX_MARSHAL_DEPTH} levels"
            ));
        }
        self.count_object()?;
        let raw_type = self.take()?;
        let flag = raw_type & 0x80 != 0;
        let type_code = raw_type & 0x7f;
        match type_code {
            b'0' => Ok(Rc::new(MarshalValue::Null)),
            b'N' => Ok(Rc::new(MarshalValue::None)),
            b'F' => Ok(Rc::new(MarshalValue::Bool(false))),
            b'T' => Ok(Rc::new(MarshalValue::Bool(true))),
            b'S' => Ok(Rc::new(MarshalValue::StopIteration)),
            b'.' => Ok(Rc::new(MarshalValue::Ellipsis)),
            b'i' => {
                let value = Rc::new(MarshalValue::Int(i64::from(self.i32()?)));
                self.register_ref(flag, value)
            }
            b'I' => {
                let value = Rc::new(MarshalValue::Int(self.i64()?));
                self.register_ref(flag, value)
            }
            b'f' => {
                let length = self.take()? as usize;
                let bytes = self.slice(length)?;
                let text = std::str::from_utf8(bytes)
                    .map_err(|_| "invalid float text in marshal data".to_string())?;
                let parsed = text
                    .parse::<f64>()
                    .map_err(|_| "invalid float text in marshal data".to_string())?;
                let value = Rc::new(MarshalValue::Float(parsed.to_bits()));
                self.register_ref(flag, value)
            }
            b'g' => {
                let value = Rc::new(MarshalValue::Float(self.f64()?.to_bits()));
                self.register_ref(flag, value)
            }
            b'x' => {
                let real_len = self.take()? as usize;
                let real_bytes = self.slice(real_len)?;
                let real = std::str::from_utf8(real_bytes)
                    .map_err(|_| "invalid complex component in marshal data".to_string())?
                    .parse::<f64>()
                    .map_err(|_| "invalid complex component in marshal data".to_string())?;
                let imag_len = self.take()? as usize;
                let imag_bytes = self.slice(imag_len)?;
                let imag = std::str::from_utf8(imag_bytes)
                    .map_err(|_| "invalid complex component in marshal data".to_string())?
                    .parse::<f64>()
                    .map_err(|_| "invalid complex component in marshal data".to_string())?;
                let value = Rc::new(MarshalValue::Complex(real.to_bits(), imag.to_bits()));
                self.register_ref(flag, value)
            }
            b'y' => {
                let real = self.f64()?;
                let imag = self.f64()?;
                let value = Rc::new(MarshalValue::Complex(real.to_bits(), imag.to_bits()));
                self.register_ref(flag, value)
            }
            b'l' => {
                let value = Rc::new(self.read_long()?);
                self.register_ref(flag, value)
            }
            b's' => {
                let length = self.read_int_count("bytes length")?;
                let bytes = self.read_bytes_value(length)?;
                let value = Rc::new(MarshalValue::Bytes(bytes));
                self.register_ref(flag, value)
            }
            b't' => {
                if self.schema == CodeSchema::Py27 {
                    let length = self.read_int_count("interned string length")?;
                    let bytes = self.read_bytes_value(length)?;
                    let value = Rc::new(MarshalValue::Bytes(bytes));
                    self.register_ref(flag, value)
                } else {
                    let length = self.read_int_count("interned string length")?;
                    let text = self.read_unicode_string(length)?;
                    let value = Rc::new(MarshalValue::Str(text));
                    self.register_ref(flag, value)
                }
            }
            b'u' => {
                let length = self.read_int_count("unicode string length")?;
                let text = self.read_unicode_string(length)?;
                let value = Rc::new(MarshalValue::Str(text));
                self.register_ref(flag, value)
            }
            b'a' | b'A' => {
                let length = self.read_int_count("ASCII string length")?;
                let text = self.read_ascii_string(length)?;
                let value = Rc::new(MarshalValue::Str(text));
                self.register_ref(flag, value)
            }
            b'z' | b'Z' => {
                let length = self.take()? as usize;
                let text = self.read_ascii_string(length)?;
                let value = Rc::new(MarshalValue::Str(text));
                self.register_ref(flag, value)
            }
            b'(' => {
                let count = self.read_int_count("tuple length")?;
                self.read_sequence(depth, flag, count, SequenceKind::Tuple)
            }
            b')' => {
                let count = self.take()? as usize;
                self.read_sequence(depth, flag, count, SequenceKind::Tuple)
            }
            b'[' => {
                let count = self.read_int_count("list length")?;
                self.read_sequence(depth, flag, count, SequenceKind::List)
            }
            b'<' => {
                let count = self.read_int_count("set length")?;
                self.read_sequence(depth, flag, count, SequenceKind::Set)
            }
            b'>' => {
                let count = self.read_int_count("frozenset length")?;
                self.read_sequence(depth, flag, count, SequenceKind::FrozenSet)
            }
            b'{' => self.read_dict(depth, flag),
            b'c' => {
                let slot = self.reserve_ref(flag)?;
                let code = self.read_code_object(depth)?;
                let value = Rc::new(MarshalValue::Code(Box::new(code)));
                self.replace_ref(slot, value.clone());
                Ok(value)
            }
            b':' => {
                let slot = self.reserve_ref(flag)?;
                let start = self.read_object(depth + 1)?;
                let stop = self.read_object(depth + 1)?;
                let step = self.read_object(depth + 1)?;
                let value = Rc::new(MarshalValue::Slice(start, stop, step));
                self.replace_ref(slot, value.clone());
                Ok(value)
            }
            b'r' => {
                let index = self.i32()?;
                if index < 0 {
                    return Err("negative marshal reference index".to_string());
                }
                let index = index as usize;
                let value = self
                    .refs
                    .get(index)
                    .and_then(|slot| slot.clone())
                    .ok_or_else(|| format!("invalid marshal reference {index}"))?;
                Ok(value)
            }
            other => Err(format!(
                "unsupported marshal type code {other:#04x} ({:?})",
                other as char
            )),
        }
    }

    fn read_sequence(
        &mut self,
        depth: usize,
        flag: bool,
        count: usize,
        kind: SequenceKind,
    ) -> Result<MVal, String> {
        if count > MAX_CONTAINER_ITEMS {
            return Err(format!(
                "marshal container exceeds {MAX_CONTAINER_ITEMS} item limit"
            ));
        }
        if count > self.remaining() {
            return Err("truncated marshal container".to_string());
        }
        let slot = self.reserve_ref(flag)?;
        let mut items = Vec::with_capacity(count.min(1_024));
        for _ in 0..count {
            let item = self.read_object(depth + 1)?;
            if matches!(item.as_ref(), MarshalValue::Null) {
                return Err("NULL object inside marshal container".to_string());
            }
            items.push(item);
        }
        let value = match kind {
            SequenceKind::Tuple => MarshalValue::Tuple(items),
            SequenceKind::List => MarshalValue::List(items),
            SequenceKind::Set => MarshalValue::Set(items),
            SequenceKind::FrozenSet => MarshalValue::FrozenSet(items),
        };
        let value = Rc::new(value);
        self.replace_ref(slot, value.clone());
        Ok(value)
    }

    fn read_dict(&mut self, depth: usize, flag: bool) -> Result<MVal, String> {
        let slot = self.reserve_ref(flag)?;
        let mut pairs = Vec::new();
        loop {
            if pairs.len() >= MAX_CONTAINER_ITEMS {
                return Err(format!(
                    "marshal dictionary exceeds {MAX_CONTAINER_ITEMS} item limit"
                ));
            }
            let key = self.read_object(depth + 1)?;
            if matches!(key.as_ref(), MarshalValue::Null) {
                break;
            }
            let value = self.read_object(depth + 1)?;
            if matches!(value.as_ref(), MarshalValue::Null) {
                return Err("NULL value in marshal dictionary".to_string());
            }
            pairs.push((key, value));
        }
        let value = Rc::new(MarshalValue::Dict(pairs));
        self.replace_ref(slot, value.clone());
        Ok(value)
    }

    fn expect_string(&self, value: &MVal, field: &str) -> Result<String, String> {
        match value.as_ref() {
            MarshalValue::Str(text) => Ok(text.clone()),
            MarshalValue::Bytes(bytes) => bytes
                .text
                .clone()
                .ok_or_else(|| format!("marshal code field {field} is too large")),
            _ => Err(format!("marshal code field {field} is not a string")),
        }
    }

    fn expect_string_list(&self, value: &MVal, field: &str) -> Result<Vec<String>, String> {
        let items = match value.as_ref() {
            MarshalValue::Tuple(items) | MarshalValue::List(items) => items,
            _ => {
                return Err(format!(
                    "marshal code field {field} is not a tuple of strings"
                ));
            }
        };
        let mut output = Vec::with_capacity(items.len().min(4_096));
        for item in items {
            output.push(self.expect_string(item, field)?);
        }
        Ok(output)
    }

    fn expect_byte_value(&self, value: &MVal, field: &str) -> Result<ByteValue, String> {
        match value.as_ref() {
            MarshalValue::Bytes(bytes) => Ok(bytes.clone()),
            MarshalValue::Str(text) => {
                let bytes = text.as_bytes();
                Ok(ByteValue {
                    len: bytes.len(),
                    digest: hex_digest(bytes),
                    data: if bytes.len() <= MAX_RETAINED_BYTES {
                        Some(bytes.to_vec())
                    } else {
                        None
                    },
                    text: if bytes.len() <= MAX_BYTES_TEXT {
                        Some(text.clone())
                    } else {
                        None
                    },
                })
            }
            _ => Err(format!("marshal code field {field} is not bytes")),
        }
    }

    fn read_code_object(&mut self, depth: usize) -> Result<CodeObject, String> {
        let (argcount, posonlyargcount, kwonlyargcount, nlocals_field, stacksize, flags) =
            match self.schema {
                CodeSchema::Py27 => {
                    let argcount = self.i32()?;
                    let nlocals = self.i32()?;
                    let stacksize = self.i32()?;
                    let flags = self.i32()?;
                    (argcount, 0, 0, Some(nlocals), stacksize, flags)
                }
                CodeSchema::Py3Legacy => {
                    let argcount = self.i32()?;
                    let kwonlyargcount = self.i32()?;
                    let nlocals = self.i32()?;
                    let stacksize = self.i32()?;
                    let flags = self.i32()?;
                    (argcount, 0, kwonlyargcount, Some(nlocals), stacksize, flags)
                }
                CodeSchema::Py38 => {
                    let argcount = self.i32()?;
                    let posonlyargcount = self.i32()?;
                    let kwonlyargcount = self.i32()?;
                    let nlocals = self.i32()?;
                    let stacksize = self.i32()?;
                    let flags = self.i32()?;
                    (
                        argcount,
                        posonlyargcount,
                        kwonlyargcount,
                        Some(nlocals),
                        stacksize,
                        flags,
                    )
                }
                CodeSchema::Py311 => {
                    let argcount = self.i32()?;
                    let posonlyargcount = self.i32()?;
                    let kwonlyargcount = self.i32()?;
                    let stacksize = self.i32()?;
                    let flags = self.i32()?;
                    (
                        argcount,
                        posonlyargcount,
                        kwonlyargcount,
                        None,
                        stacksize,
                        flags,
                    )
                }
            };

        let code_value = self.read_object(depth + 1)?;
        let code = self.expect_byte_value(&code_value, "code")?;
        let consts = self.read_object(depth + 1)?;
        if matches!(consts.as_ref(), MarshalValue::Null) {
            return Err("marshal code constants are NULL".to_string());
        }
        match consts.as_ref() {
            MarshalValue::Tuple(_) | MarshalValue::List(_) => {}
            _ => return Err("marshal code constants are not a tuple".to_string()),
        }
        let names_value = self.read_object(depth + 1)?;
        let names = self.expect_string_list(&names_value, "names")?;

        let filename_value;
        let name_value;
        let qualname_value;
        let firstlineno;
        let varnames;
        let freevars;
        let cellvars;
        let nlocals;
        let line_table;
        let line_table_kind;
        let exception_table;

        if self.schema == CodeSchema::Py311 {
            let localsplusnames_value = self.read_object(depth + 1)?;
            let localsplusnames =
                self.expect_string_list(&localsplusnames_value, "localsplusnames")?;
            let kinds_value = self.read_object(depth + 1)?;
            let kinds = self.expect_byte_value(&kinds_value, "localspluskinds")?;
            let kind_bytes = kinds
                .data
                .as_deref()
                .ok_or_else(|| "marshal localspluskinds is too large".to_string())?;
            if kind_bytes.len() != localsplusnames.len() {
                return Err("marshal localsplusnames/localspluskinds length mismatch".to_string());
            }
            let mut kind_varnames = Vec::new();
            let mut kind_cellvars = Vec::new();
            let mut kind_freevars = Vec::new();
            for (name, kind) in localsplusnames.iter().zip(kind_bytes.iter()) {
                if kind & 0x20 != 0 {
                    kind_varnames.push(name.clone());
                }
                if kind & 0x40 != 0 {
                    kind_cellvars.push(name.clone());
                }
                if kind & 0x80 != 0 {
                    kind_freevars.push(name.clone());
                }
            }
            varnames = kind_varnames;
            cellvars = kind_cellvars;
            freevars = kind_freevars;
            nlocals = i32::try_from(varnames.len()).unwrap_or(i32::MAX);
            filename_value = self.read_object(depth + 1)?;
            name_value = self.read_object(depth + 1)?;
            qualname_value = Some(self.read_object(depth + 1)?);
            firstlineno = self.i32()?;
            let line_table_value = self.read_object(depth + 1)?;
            line_table = self.expect_byte_value(&line_table_value, "linetable")?;
            let exception_value = self.read_object(depth + 1)?;
            exception_table = Some(self.expect_byte_value(&exception_value, "exceptiontable")?);
            line_table_kind = "linetable";
        } else {
            let varnames_value = self.read_object(depth + 1)?;
            varnames = self.expect_string_list(&varnames_value, "varnames")?;
            let freevars_value = self.read_object(depth + 1)?;
            freevars = self.expect_string_list(&freevars_value, "freevars")?;
            let cellvars_value = self.read_object(depth + 1)?;
            cellvars = self.expect_string_list(&cellvars_value, "cellvars")?;
            filename_value = self.read_object(depth + 1)?;
            name_value = self.read_object(depth + 1)?;
            firstlineno = self.i32()?;
            let line_table_value = self.read_object(depth + 1)?;
            line_table = self.expect_byte_value(&line_table_value, "linetable")?;
            exception_table = None;
            line_table_kind = if self.schema == CodeSchema::Py38 {
                "linetable"
            } else {
                "lnotab"
            };
            nlocals = nlocals_field.unwrap_or(0);
            qualname_value = None;
        }

        let filename = self.expect_string(&filename_value, "filename")?;
        let name = self.expect_string(&name_value, "name")?;
        let qualname = match &qualname_value {
            Some(value) => Some(self.expect_string(value, "qualname")?),
            None => None,
        };

        Ok(CodeObject {
            argcount,
            posonlyargcount,
            kwonlyargcount,
            nlocals,
            stacksize,
            flags,
            code,
            consts,
            names,
            varnames,
            freevars,
            cellvars,
            filename,
            name,
            qualname,
            firstlineno,
            line_table,
            line_table_kind,
            exception_table,
        })
    }
}

enum SequenceKind {
    Tuple,
    List,
    Set,
    FrozenSet,
}

fn canonical_digest(value: &MVal, visits: &mut usize) -> String {
    let mut hasher = Sha256::new();
    canonical_hash(&mut hasher, value, 0, visits);
    let digest = hasher.finalize();
    let mut output = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(output, "{byte:02x}");
    }
    output
}

fn hash_bytes(hasher: &mut Sha256, bytes: &[u8]) {
    hasher.update((bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

fn hash_str(hasher: &mut Sha256, text: &str) {
    hash_bytes(hasher, text.as_bytes());
}

fn hash_code(hasher: &mut Sha256, code: &CodeObject, depth: usize, visits: &mut usize) {
    hasher.update(b"C");
    hasher.update(code.argcount.to_le_bytes());
    hasher.update(code.posonlyargcount.to_le_bytes());
    hasher.update(code.kwonlyargcount.to_le_bytes());
    hasher.update(code.nlocals.to_le_bytes());
    hasher.update(code.stacksize.to_le_bytes());
    hasher.update(code.flags.to_le_bytes());
    hasher.update((code.code.len as u64).to_le_bytes());
    hash_str(hasher, &code.code.digest);
    hash_str(hasher, &code.filename);
    hash_str(hasher, &code.name);
    if let Some(qualname) = &code.qualname {
        hasher.update([1]);
        hash_str(hasher, qualname);
    } else {
        hasher.update([0]);
    }
    hasher.update(code.firstlineno.to_le_bytes());
    hash_str(hasher, &code.line_table.digest);
    if let Some(exception) = &code.exception_table {
        hasher.update([1]);
        hash_str(hasher, &exception.digest);
    } else {
        hasher.update([0]);
    }
    for list in [&code.names, &code.varnames, &code.freevars, &code.cellvars] {
        hasher.update((list.len() as u64).to_le_bytes());
        for item in list {
            hash_str(hasher, item);
        }
    }
    canonical_hash(hasher, &code.consts, depth + 1, visits);
}

fn canonical_hash(hasher: &mut Sha256, value: &MVal, depth: usize, visits: &mut usize) {
    if *visits == 0 {
        hasher.update(b"!");
        return;
    }
    *visits -= 1;
    if depth > MAX_MARSHAL_DEPTH + 4 {
        hasher.update(b"^");
        return;
    }
    match value.as_ref() {
        MarshalValue::Null => hasher.update(b"0"),
        MarshalValue::None => hasher.update(b"N"),
        MarshalValue::Bool(false) => hasher.update(b"F"),
        MarshalValue::Bool(true) => hasher.update(b"T"),
        MarshalValue::StopIteration => hasher.update(b"S"),
        MarshalValue::Ellipsis => hasher.update(b"."),
        MarshalValue::Int(number) => {
            hasher.update(b"i");
            hasher.update(number.to_le_bytes());
        }
        MarshalValue::Long { negative, digits } => {
            hasher.update([b'l', u8::from(*negative)]);
            hasher.update((digits.len() as u64).to_le_bytes());
            for digit in digits {
                hasher.update(digit.to_le_bytes());
            }
        }
        MarshalValue::Float(bits) => {
            hasher.update(b"f");
            hasher.update(bits.to_le_bytes());
        }
        MarshalValue::Complex(real, imag) => {
            hasher.update(b"c");
            hasher.update(real.to_le_bytes());
            hasher.update(imag.to_le_bytes());
        }
        MarshalValue::Str(text) => {
            hasher.update(b"s");
            hash_str(hasher, text);
        }
        MarshalValue::Bytes(bytes) => {
            hasher.update(b"b");
            hasher.update((bytes.len as u64).to_le_bytes());
            hash_str(hasher, &bytes.digest);
        }
        MarshalValue::Tuple(items) => hash_sequence(hasher, b'(', items, depth, visits),
        MarshalValue::List(items) => hash_sequence(hasher, b'[', items, depth, visits),
        MarshalValue::Set(items) => hash_sequence(hasher, b'<', items, depth, visits),
        MarshalValue::FrozenSet(items) => hash_sequence(hasher, b'>', items, depth, visits),
        MarshalValue::Dict(pairs) => {
            hasher.update(b"{");
            hasher.update((pairs.len() as u64).to_le_bytes());
            for (key, item) in pairs {
                canonical_hash(hasher, key, depth + 1, visits);
                canonical_hash(hasher, item, depth + 1, visits);
            }
        }
        MarshalValue::Slice(start, stop, step) => {
            hasher.update(b":");
            canonical_hash(hasher, start, depth + 1, visits);
            canonical_hash(hasher, stop, depth + 1, visits);
            canonical_hash(hasher, step, depth + 1, visits);
        }
        MarshalValue::Code(code) => hash_code(hasher, code, depth, visits),
        MarshalValue::Ref(index) => {
            hasher.update(b"r");
            hasher.update((*index as u64).to_le_bytes());
        }
    }
}

fn hash_sequence(hasher: &mut Sha256, tag: u8, items: &[MVal], depth: usize, visits: &mut usize) {
    hasher.update([tag]);
    hasher.update((items.len() as u64).to_le_bytes());
    for item in items {
        canonical_hash(hasher, item, depth + 1, visits);
    }
}

fn truncate_text(text: &str, max_chars: usize) -> (String, bool) {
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

fn long_to_i64(negative: bool, digits: &[u16]) -> Option<i64> {
    let mut magnitude: u64 = 0;
    for &digit in digits.iter().rev() {
        magnitude = magnitude.checked_mul(32_768)?;
        magnitude = magnitude.checked_add(u64::from(digit))?;
    }
    if negative {
        if magnitude > (i64::MAX as u64) + 1 {
            None
        } else if magnitude == (i64::MAX as u64) + 1 {
            Some(i64::MIN)
        } else {
            i64::try_from(magnitude).ok().map(|value| -value)
        }
    } else {
        i64::try_from(magnitude).ok()
    }
}

fn value_summary(value: &MVal, visits: &mut usize) -> Value {
    match value.as_ref() {
        MarshalValue::Null | MarshalValue::None => Value::Null,
        MarshalValue::Bool(flag) => Value::Bool(*flag),
        MarshalValue::StopIteration => Value::String("StopIteration".to_string()),
        MarshalValue::Ellipsis => Value::String("Ellipsis".to_string()),
        MarshalValue::Int(number) => Value::from(*number),
        MarshalValue::Long { negative, digits } => {
            if let Some(number) = long_to_i64(*negative, digits) {
                Value::from(number)
            } else {
                json!({
                    "type": "long",
                    "negative": negative,
                    "digits": digits.len(),
                    "digest": canonical_digest(value, visits),
                })
            }
        }
        MarshalValue::Float(bits) => float_json(*bits),
        MarshalValue::Complex(real, imag) => json!({
            "type": "complex",
            "real": float_json(*real),
            "imag": float_json(*imag),
        }),
        MarshalValue::Str(text) => {
            if text.len() <= MAX_SUMMARY_STR_BYTES && text.chars().count() <= MAX_SUMMARY_STR_CHARS
            {
                Value::String(text.clone())
            } else {
                let (preview, _) = truncate_text(text, MAX_SUMMARY_STR_CHARS);
                json!({
                    "type": "str",
                    "length": text.len(),
                    "preview": preview,
                    "truncated": true,
                    "digest": canonical_digest(value, visits),
                })
            }
        }
        MarshalValue::Bytes(bytes) => json!({
            "type": "bytes",
            "size": bytes.len,
            "digest": bytes.digest,
        }),
        MarshalValue::Tuple(items) => json!({
            "type": "tuple",
            "count": items.len(),
            "digest": canonical_digest(value, visits),
        }),
        MarshalValue::List(items) => json!({
            "type": "list",
            "count": items.len(),
            "digest": canonical_digest(value, visits),
        }),
        MarshalValue::Set(items) => json!({
            "type": "set",
            "count": items.len(),
            "digest": canonical_digest(value, visits),
        }),
        MarshalValue::FrozenSet(items) => json!({
            "type": "frozenset",
            "count": items.len(),
            "digest": canonical_digest(value, visits),
        }),
        MarshalValue::Dict(pairs) => json!({
            "type": "dict",
            "count": pairs.len(),
            "digest": canonical_digest(value, visits),
        }),
        MarshalValue::Slice(_, _, _) => json!({
            "type": "slice",
            "digest": canonical_digest(value, visits),
        }),
        MarshalValue::Code(code) => json!({
            "type": "code",
            "name": code.name,
            "qualname": code.qualname,
            "firstlineno": code.firstlineno,
            "code": code.code.summary_json(),
            "nested_digest": canonical_digest(value, visits),
        }),
        MarshalValue::Ref(index) => json!({
            "type": "ref",
            "index": index,
        }),
    }
}

fn collect_nested_codes<'a>(
    value: &'a MVal,
    output: &mut Vec<&'a CodeObject>,
    depth: usize,
    visits: &mut usize,
) {
    if *visits == 0 || depth > MAX_CODE_JSON_DEPTH || output.len() >= MAX_NESTED_CODES_JSON {
        return;
    }
    *visits -= 1;
    match value.as_ref() {
        MarshalValue::Code(code) => output.push(code),
        MarshalValue::Tuple(items)
        | MarshalValue::List(items)
        | MarshalValue::Set(items)
        | MarshalValue::FrozenSet(items) => {
            for item in items {
                collect_nested_codes(item, output, depth + 1, visits);
                if *visits == 0
                    || depth + 1 > MAX_CODE_JSON_DEPTH
                    || output.len() >= MAX_NESTED_CODES_JSON
                {
                    break;
                }
            }
        }
        MarshalValue::Dict(pairs) => {
            for (key, item) in pairs {
                collect_nested_codes(key, output, depth + 1, visits);
                collect_nested_codes(item, output, depth + 1, visits);
                if *visits == 0
                    || depth + 1 > MAX_CODE_JSON_DEPTH
                    || output.len() >= MAX_NESTED_CODES_JSON
                {
                    break;
                }
            }
        }
        MarshalValue::Slice(start, stop, step) => {
            collect_nested_codes(start, output, depth + 1, visits);
            collect_nested_codes(stop, output, depth + 1, visits);
            collect_nested_codes(step, output, depth + 1, visits);
        }
        _ => {}
    }
}

fn string_array(items: &[String]) -> Value {
    Value::Array(items.iter().cloned().map(Value::String).collect())
}

fn byte_json(bytes: &ByteValue) -> Value {
    json!({
        "present": bytes.len > 0,
        "size": bytes.len,
        "digest": bytes.digest,
    })
}

const MAX_CODE_JSON_NODES: usize = 4_096;

fn code_to_json(
    code: &CodeObject,
    depth: usize,
    visits: &mut usize,
    nodes_remaining: &mut usize,
) -> Value {
    if depth > MAX_CODE_JSON_DEPTH || *nodes_remaining == 0 {
        return json!({
            "name": code.name,
            "qualname": code.qualname,
            "firstlineno": code.firstlineno,
            "code": code.code.summary_json(),
            "truncated": true,
        });
    }
    *nodes_remaining -= 1;
    let const_items = match code.consts.as_ref() {
        MarshalValue::Tuple(items) | MarshalValue::List(items) => items.as_slice(),
        _ => &[],
    };
    let constants_digest = canonical_digest(&code.consts, visits);
    let mut items_visits = DIGEST_VISITS.min(100_000);
    let mut items_json = Vec::with_capacity(const_items.len().min(MAX_CONSTANT_ITEMS_JSON));
    for item in const_items.iter().take(MAX_CONSTANT_ITEMS_JSON) {
        items_json.push(value_summary(item, &mut items_visits));
    }
    let mut constants = Map::new();
    constants.insert("count".to_string(), Value::from(const_items.len()));
    constants.insert("digest".to_string(), Value::String(constants_digest));
    constants.insert("items".to_string(), Value::Array(items_json));
    if const_items.len() > MAX_CONSTANT_ITEMS_JSON {
        constants.insert(
            "omitted_items".to_string(),
            Value::from(const_items.len() - MAX_CONSTANT_ITEMS_JSON),
        );
    }

    let mut nested_refs = Vec::new();
    let mut scan_visits = DIGEST_VISITS;
    for item in const_items.iter() {
        collect_nested_codes(item, &mut nested_refs, depth, &mut scan_visits);
        if nested_refs.len() >= MAX_NESTED_CODES_JSON {
            break;
        }
    }
    let nested_json: Vec<Value> = nested_refs
        .iter()
        .map(|nested| code_to_json(nested, depth + 1, visits, nodes_remaining))
        .collect();

    let mut object = Map::new();
    object.insert("filename".to_string(), Value::String(code.filename.clone()));
    object.insert("name".to_string(), Value::String(code.name.clone()));
    object.insert(
        "qualname".to_string(),
        code.qualname
            .clone()
            .map(Value::String)
            .unwrap_or(Value::Null),
    );
    object.insert("firstlineno".to_string(), Value::from(code.firstlineno));
    object.insert("argcount".to_string(), Value::from(code.argcount));
    object.insert(
        "posonlyargcount".to_string(),
        Value::from(code.posonlyargcount),
    );
    object.insert(
        "kwonlyargcount".to_string(),
        Value::from(code.kwonlyargcount),
    );
    object.insert("nlocals".to_string(), Value::from(code.nlocals));
    object.insert("stacksize".to_string(), Value::from(code.stacksize));
    object.insert("flags".to_string(), Value::from(code.flags));
    object.insert("code".to_string(), code.code.summary_json());
    object.insert("constants".to_string(), Value::Object(constants));
    object.insert("names".to_string(), string_array(&code.names));
    object.insert("varnames".to_string(), string_array(&code.varnames));
    object.insert("freevars".to_string(), string_array(&code.freevars));
    object.insert("cellvars".to_string(), string_array(&code.cellvars));
    let mut line_table = byte_json(&code.line_table);
    if let Some(table) = line_table.as_object_mut() {
        table.insert(
            "kind".to_string(),
            Value::String(code.line_table_kind.to_string()),
        );
    }
    object.insert("line_table".to_string(), line_table);
    object.insert(
        "exception_table".to_string(),
        code.exception_table
            .as_ref()
            .map(byte_json)
            .unwrap_or(Value::Null),
    );
    object.insert("nested_code_objects".to_string(), Value::Array(nested_json));
    Value::Object(object)
}

fn parse_header<'a>(
    bytes: &'a [u8],
    spec: &MagicSpec,
) -> Result<(Map<String, Value>, &'a [u8]), String> {
    let header_size = match spec.header {
        HeaderKind::Legacy8 => 8,
        HeaderKind::Legacy12 => 12,
        HeaderKind::Pep552 => 16,
    };
    if bytes.len() < header_size {
        return Err(format!(
            "truncated Python pyc header ({} bytes, need {header_size})",
            bytes.len()
        ));
    }
    let mut header = Map::new();
    header.insert("size".to_string(), Value::from(header_size));
    match spec.header {
        HeaderKind::Legacy8 => {
            let timestamp = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
            header.insert("kind".to_string(), Value::String("timestamp".to_string()));
            header.insert("timestamp".to_string(), Value::from(timestamp));
        }
        HeaderKind::Legacy12 => {
            let timestamp = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
            let source_size = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
            header.insert("kind".to_string(), Value::String("timestamp".to_string()));
            header.insert("timestamp".to_string(), Value::from(timestamp));
            header.insert("source_size".to_string(), Value::from(source_size));
        }
        HeaderKind::Pep552 => {
            let flags = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
            if flags & !0b11 != 0 {
                return Err(format!("invalid PEP 552 pyc flags {flags:#x}"));
            }
            let hash_based = flags & 0b01 != 0;
            let check_source = flags & 0b10 != 0;
            header.insert("flags".to_string(), Value::from(flags));
            header.insert("hash_based".to_string(), Value::Bool(hash_based));
            header.insert("check_source".to_string(), Value::Bool(check_source));
            if hash_based {
                let hash = &bytes[8..16];
                let mut hash_hex = String::with_capacity(16);
                for byte in hash {
                    use std::fmt::Write as _;
                    let _ = write!(hash_hex, "{byte:02x}");
                }
                header.insert("kind".to_string(), Value::String("hash".to_string()));
                header.insert("source_hash".to_string(), Value::String(hash_hex));
            } else {
                let timestamp = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
                let source_size = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
                header.insert("kind".to_string(), Value::String("timestamp".to_string()));
                header.insert("timestamp".to_string(), Value::from(timestamp));
                header.insert("source_size".to_string(), Value::from(source_size));
            }
        }
    }
    Ok((header, &bytes[header_size..]))
}

/// Parse a CPython `.pyc` file into a deterministic semantic model.
pub fn parse_pyc(bytes: &[u8]) -> Result<Value, String> {
    if bytes.len() < 4 {
        return Err("truncated Python pyc magic".to_string());
    }
    if bytes.get(2..4) != Some(b"\r\n") {
        return Err("invalid Python pyc magic marker".to_string());
    }
    let magic = u16::from_le_bytes([bytes[0], bytes[1]]);
    let spec = magic_spec(magic)
        .ok_or_else(|| format!("unsupported Python pyc magic {magic} ({magic:#06x})"))?;
    let (header, payload) = parse_header(bytes, spec)?;
    if payload.is_empty() {
        return Err("missing Python pyc marshal payload".to_string());
    }
    let mut decoder = Decoder::new(payload, spec.schema);
    let value = decoder.read_object(0)?;
    if decoder.pos != payload.len() {
        return Err("trailing bytes after Python pyc marshal payload".to_string());
    }
    let code = match value.as_ref() {
        MarshalValue::Code(code) => code.as_ref(),
        _ => return Err("Python pyc marshal payload is not a code object".to_string()),
    };
    let mut visits = DIGEST_VISITS;
    let mut nodes_remaining = MAX_CODE_JSON_NODES;
    let code_json = code_to_json(code, 0, &mut visits, &mut nodes_remaining);
    let mut root = Map::new();
    root.insert("format".to_string(), Value::String("pyc".to_string()));
    root.insert("magic".to_string(), Value::from(magic));
    root.insert(
        "magic_hex".to_string(),
        Value::String(format!("0x{magic:04x}")),
    );
    root.insert(
        "python_version".to_string(),
        Value::String(spec.version.to_string()),
    );
    root.insert("header".to_string(), Value::Object(header));
    root.insert("code".to_string(), code_json);
    Ok(Value::Object(root))
}

#[cfg(test)]
#[path = "../../tests/unit/diff/pyc.rs"]
mod tests;
