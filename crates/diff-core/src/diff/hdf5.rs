//! Bounded parser for HDF5 superblocks and object header metadata.
//!
//! Scope: superblock versions 0-3 (including lookup3 checksum validation for
//! versions 2/3), root/child object headers (version 1 and 2 prefixes),
//! dataspace/datatype metadata, compact links, link-info messages, symbol
//! table message addresses, attributes, and bounded object header
//! continuation chunks. Group B-tree/heap entry enumeration for old-style
//! groups and dense-link fractal heap/B-tree decoding are intentionally out of
//! scope and are reported as metadata addresses only.

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Write as _;

pub(crate) const HDF5_SIGNATURE: [u8; 8] = [0x89, b'H', b'D', b'F', 0x0d, 0x0a, 0x1a, 0x0a];
const MAX_USER_BLOCK: usize = 1024 * 1024;
const MAX_MESSAGES_PER_OBJECT: usize = 1024;
const MAX_TOTAL_MESSAGES: usize = 8192;
const MAX_CONTINUATIONS: usize = 32;
const MAX_CONTINUATION_BYTES: usize = 4 * 1024 * 1024;
const MAX_LINKS: usize = 1024;
const MAX_ATTRIBUTES: usize = 256;
const MAX_OBJECTS: usize = 128;
const MAX_LINK_DEPTH: usize = 4;
const MAX_RANK: usize = 32;
const MAX_STRING_BYTES: usize = 64 * 1024;
const MAX_COMMENT_BYTES: usize = 4096;
const MAX_TYPE_DEPTH: usize = 8;
const MAX_TYPE_MEMBERS: usize = 1024;
const MAX_DECODED_ELEMENTS: u64 = 65_536;
const MAX_DECODED_BYTES: usize = 1024 * 1024;
const MAX_SAMPLE_ELEMENTS: usize = 32;
const MAX_FILTERS: usize = 64;
const MAX_FILTER_CLIENT_VALUES: usize = 64;
const MAX_DATASET_ELEMENT_BYTES: usize = 1024 * 1024;

/// Detection helper for the HDF5 signature at one of the standard
/// user-block power-of-two offsets visible in the 4 KiB detection window.
pub(crate) fn is_hdf5_header(bytes: &[u8]) -> bool {
    let mut offset = 0usize;
    while offset < 4096 {
        if offset + HDF5_SIGNATURE.len() <= bytes.len()
            && bytes[offset..offset + HDF5_SIGNATURE.len()] == HDF5_SIGNATURE
        {
            return true;
        }
        offset = if offset == 0 {
            512
        } else {
            offset.saturating_mul(2)
        };
    }
    false
}

fn signature_offset(bytes: &[u8]) -> Option<usize> {
    let mut offset = 0usize;
    let limit = bytes
        .len()
        .min(MAX_USER_BLOCK.saturating_add(HDF5_SIGNATURE.len()));
    while offset + HDF5_SIGNATURE.len() <= limit {
        if bytes.get(offset..offset + HDF5_SIGNATURE.len()) == Some(&HDF5_SIGNATURE) {
            return Some(offset);
        }
        offset = if offset == 0 {
            512
        } else {
            offset.checked_mul(2)?
        };
    }
    None
}

fn read_uint_le(data: &[u8], pos: usize, width: usize) -> Result<u64, String> {
    if width == 0 || width > 8 {
        return Err(format!("HDF5: invalid integer width {width}"));
    }
    let bytes = data
        .get(
            pos..pos
                .checked_add(width)
                .ok_or_else(|| "HDF5: offset overflow".to_string())?,
        )
        .ok_or_else(|| "HDF5: truncated field".to_string())?;
    let mut value = 0u64;
    for (index, byte) in bytes.iter().enumerate() {
        value |= u64::from(*byte) << (index * 8);
    }
    Ok(value)
}

fn read_u16_le(data: &[u8], pos: usize) -> Result<u16, String> {
    let bytes = data
        .get(
            pos..pos
                .checked_add(2)
                .ok_or_else(|| "HDF5: offset overflow".to_string())?,
        )
        .ok_or_else(|| "HDF5: truncated u16".to_string())?;
    Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
}

fn read_u32_le(data: &[u8], pos: usize) -> Result<u32, String> {
    let bytes = data
        .get(
            pos..pos
                .checked_add(4)
                .ok_or_else(|| "HDF5: offset overflow".to_string())?,
        )
        .ok_or_else(|| "HDF5: truncated u32".to_string())?;
    Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn read_u64_le(data: &[u8], pos: usize) -> Result<u64, String> {
    let bytes = data
        .get(
            pos..pos
                .checked_add(8)
                .ok_or_else(|| "HDF5: offset overflow".to_string())?,
        )
        .ok_or_else(|| "HDF5: truncated u64".to_string())?;
    Ok(u64::from_le_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ]))
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len().saturating_mul(2));
    for byte in bytes {
        let _ = write!(output, "{byte:02x}");
    }
    output
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex_lower(&Sha256::digest(bytes))
}

fn string_from_bytes(bytes: &[u8]) -> String {
    let trimmed = match bytes.iter().position(|byte| *byte == 0) {
        Some(index) => &bytes[..index],
        None => bytes,
    };
    let limited = &trimmed[..trimmed.len().min(MAX_STRING_BYTES)];
    String::from_utf8_lossy(limited).into_owned()
}

fn lookup3_rot(x: u32, k: u32) -> u32 {
    x.rotate_left(k)
}

fn lookup3_mix(a: &mut u32, b: &mut u32, c: &mut u32) {
    *a = a.wrapping_sub(*c);
    *a ^= lookup3_rot(*c, 4);
    *c = c.wrapping_add(*b);
    *b = b.wrapping_sub(*a);
    *b ^= lookup3_rot(*a, 6);
    *a = a.wrapping_add(*c);
    *c = c.wrapping_sub(*b);
    *c ^= lookup3_rot(*b, 8);
    *b = b.wrapping_add(*a);
    *a = a.wrapping_sub(*c);
    *a ^= lookup3_rot(*c, 16);
    *c = c.wrapping_add(*b);
    *b = b.wrapping_sub(*a);
    *b ^= lookup3_rot(*a, 19);
    *a = a.wrapping_add(*c);
    *c = c.wrapping_sub(*b);
    *c ^= lookup3_rot(*b, 4);
    *b = b.wrapping_add(*a);
}

fn lookup3_final(a: &mut u32, b: &mut u32, c: &mut u32) {
    *c ^= *b;
    *c = c.wrapping_sub(lookup3_rot(*b, 14));
    *a ^= *c;
    *a = a.wrapping_sub(lookup3_rot(*c, 11));
    *b ^= *a;
    *b = b.wrapping_sub(lookup3_rot(*a, 25));
    *c ^= *b;
    *c = c.wrapping_sub(lookup3_rot(*b, 16));
    *a ^= *c;
    *a = a.wrapping_sub(lookup3_rot(*c, 4));
    *b ^= *a;
    *b = b.wrapping_sub(lookup3_rot(*a, 14));
    *c ^= *b;
    *c = c.wrapping_sub(lookup3_rot(*b, 24));
}

/// Jenkins lookup3 `hashlittle`, matching `H5_checksum_lookup3`.
fn checksum_lookup3(key: &[u8], initval: u32) -> u32 {
    let mut a = 0xdead_beefu32
        .wrapping_add(key.len() as u32)
        .wrapping_add(initval);
    let mut b = a;
    let mut c = a;
    let mut rest = key;
    while rest.len() > 12 {
        a = a.wrapping_add(u32::from(rest[0]));
        a = a.wrapping_add(u32::from(rest[1]) << 8);
        a = a.wrapping_add(u32::from(rest[2]) << 16);
        a = a.wrapping_add(u32::from(rest[3]) << 24);
        b = b.wrapping_add(u32::from(rest[4]));
        b = b.wrapping_add(u32::from(rest[5]) << 8);
        b = b.wrapping_add(u32::from(rest[6]) << 16);
        b = b.wrapping_add(u32::from(rest[7]) << 24);
        c = c.wrapping_add(u32::from(rest[8]));
        c = c.wrapping_add(u32::from(rest[9]) << 8);
        c = c.wrapping_add(u32::from(rest[10]) << 16);
        c = c.wrapping_add(u32::from(rest[11]) << 24);
        lookup3_mix(&mut a, &mut b, &mut c);
        rest = &rest[12..];
    }
    let len = rest.len();
    if len == 0 {
        return c;
    }
    if len >= 12 {
        c = c.wrapping_add(u32::from(rest[11]) << 24);
    }
    if len >= 11 {
        c = c.wrapping_add(u32::from(rest[10]) << 16);
    }
    if len >= 10 {
        c = c.wrapping_add(u32::from(rest[9]) << 8);
    }
    if len >= 9 {
        c = c.wrapping_add(u32::from(rest[8]));
    }
    if len >= 8 {
        b = b.wrapping_add(u32::from(rest[7]) << 24);
    }
    if len >= 7 {
        b = b.wrapping_add(u32::from(rest[6]) << 16);
    }
    if len >= 6 {
        b = b.wrapping_add(u32::from(rest[5]) << 8);
    }
    if len >= 5 {
        b = b.wrapping_add(u32::from(rest[4]));
    }
    if len >= 4 {
        a = a.wrapping_add(u32::from(rest[3]) << 24);
    }
    if len >= 3 {
        a = a.wrapping_add(u32::from(rest[2]) << 16);
    }
    if len >= 2 {
        a = a.wrapping_add(u32::from(rest[1]) << 8);
    }
    if len >= 1 {
        a = a.wrapping_add(u32::from(rest[0]));
    }
    lookup3_final(&mut a, &mut b, &mut c);
    c
}

struct Hdf5<'a> {
    data: &'a [u8],
    base_addr: u64,
    offset_size: usize,
    length_size: usize,
    total_messages: usize,
    objects_read: usize,
    visited_objects: BTreeSet<u64>,
    attributes_total: usize,
    links_total: usize,
}

impl<'a> Hdf5<'a> {
    fn undefined_address(&self) -> u64 {
        if self.offset_size >= 8 {
            u64::MAX
        } else {
            (1u64 << (self.offset_size * 8)) - 1
        }
    }

    fn is_undefined(&self, address: u64) -> bool {
        address == self.undefined_address()
    }

    fn address_json(&self, address: u64) -> Value {
        if self.is_undefined(address) {
            Value::Null
        } else {
            Value::from(address)
        }
    }

    fn to_position(&self, address: u64) -> Result<usize, String> {
        if self.is_undefined(address) {
            return Err("HDF5: address is undefined".to_string());
        }
        let absolute = self
            .base_addr
            .checked_add(address)
            .ok_or_else(|| "HDF5: address overflow".to_string())?;
        let position = usize::try_from(absolute)
            .map_err(|_| "HDF5: address exceeds address space".to_string())?;
        if position >= self.data.len() {
            return Err(format!(
                "HDF5: address {address} (file offset {position}) is beyond file size {}",
                self.data.len()
            ));
        }
        Ok(position)
    }

    fn to_position_allow_end(&self, address: u64, length: u64) -> Result<(usize, usize), String> {
        if self.is_undefined(address) {
            return Err("HDF5: address is undefined".to_string());
        }
        let absolute = self
            .base_addr
            .checked_add(address)
            .ok_or_else(|| "HDF5: address overflow".to_string())?;
        let length_usize = usize::try_from(length)
            .map_err(|_| "HDF5: length exceeds address space".to_string())?;
        let position = usize::try_from(absolute)
            .map_err(|_| "HDF5: address exceeds address space".to_string())?;
        let end = position
            .checked_add(length_usize)
            .ok_or_else(|| "HDF5: address range overflow".to_string())?;
        if end > self.data.len() {
            return Err("HDF5: address range extends past file".to_string());
        }
        Ok((position, length_usize))
    }

    fn offset_at(&self, data: &[u8], pos: usize) -> Result<u64, String> {
        read_uint_le(data, pos, self.offset_size)
    }

    fn length_at(&self, data: &[u8], pos: usize) -> Result<u64, String> {
        read_uint_le(data, pos, self.length_size)
    }
}

#[derive(Clone)]
struct DataspaceInfo {
    rank: usize,
    dimensions: Vec<u64>,
    null_space: bool,
}

impl DataspaceInfo {
    fn from_json(value: &Value) -> Self {
        let rank = value.get("rank").and_then(Value::as_u64).unwrap_or(0) as usize;
        let dimensions = value
            .get("dimensions")
            .and_then(Value::as_array)
            .map(|dims| dims.iter().filter_map(Value::as_u64).collect::<Vec<u64>>())
            .unwrap_or_default();
        let null_space = value.get("type").and_then(Value::as_str) == Some("null");
        Self {
            rank,
            dimensions,
            null_space,
        }
    }
}

enum LayoutStorage {
    Compact(Vec<u8>),
    Contiguous { address: u64, size: u64 },
    None,
}

struct LayoutInfo {
    json: Value,
    storage: LayoutStorage,
}

struct ObjectAccumulator {
    messages: Vec<Value>,
    messages_truncated: bool,
    message_types: BTreeMap<String, usize>,
    links: Vec<Value>,
    links_truncated: bool,
    attributes: Vec<Value>,
    attributes_truncated: bool,
    dataspace: Option<Value>,
    dataspace_info: Option<DataspaceInfo>,
    datatype: Option<Value>,
    datatype_info: Option<Hdf5Type>,
    data_layout: Option<Value>,
    layout_storage: Option<LayoutStorage>,
    filter_pipeline: Option<Value>,
    link_info: Option<Value>,
    symbol_table: Option<Value>,
    comment: Option<String>,
    has_group_info: bool,
}

fn message_type_name(id: u16) -> &'static str {
    match id {
        0 => "nil",
        1 => "dataspace",
        2 => "link_info",
        3 => "datatype",
        4 => "fill_value_old",
        5 => "fill_value",
        6 => "link",
        7 => "external_data_files",
        8 => "data_layout",
        9 => "bogus",
        10 => "group_info",
        11 => "filter_pipeline",
        12 => "attribute",
        13 => "object_comment",
        14 => "old_modification_time",
        15 => "shared_message_table",
        16 => "object_header_continuation",
        17 => "symbol_table",
        18 => "modification_time",
        19 => "btree_k_values",
        20 => "driver_info",
        21 => "attribute_info",
        22 => "object_reference_count",
        23 => "file_space_info",
        _ => "unknown",
    }
}

fn parse_dataspace(h5: &Hdf5<'_>, data: &[u8]) -> Result<Value, String> {
    let version = *data
        .first()
        .ok_or_else(|| "HDF5: empty dataspace message".to_string())?;
    let mut object = Map::new();
    object.insert("version".to_string(), Value::from(version));
    match version {
        1 => {
            if data.len() < 8 {
                return Err("HDF5: truncated dataspace v1 message".to_string());
            }
            let rank = data[1] as usize;
            let flags = data[2];
            if rank > MAX_RANK {
                return Err(format!(
                    "HDF5: dataspace rank {rank} exceeds limit {MAX_RANK}"
                ));
            }
            let mut cursor = 8usize;
            let mut dims = Vec::new();
            for _ in 0..rank {
                let dim = h5.length_at(data, cursor)?;
                cursor = cursor
                    .checked_add(h5.length_size)
                    .ok_or_else(|| "HDF5: dataspace cursor overflow".to_string())?;
                dims.push(Value::from(dim));
            }
            let mut max_dims = Vec::new();
            if flags & 1 != 0 {
                for _ in 0..rank {
                    let dim = h5.length_at(data, cursor)?;
                    cursor = cursor
                        .checked_add(h5.length_size)
                        .ok_or_else(|| "HDF5: dataspace cursor overflow".to_string())?;
                    max_dims.push(Value::from(dim));
                }
            }
            let mut permutations = Vec::new();
            if flags & 2 != 0 {
                for _ in 0..rank {
                    let index = h5.length_at(data, cursor)?;
                    cursor = cursor
                        .checked_add(h5.length_size)
                        .ok_or_else(|| "HDF5: dataspace cursor overflow".to_string())?;
                    permutations.push(Value::from(index));
                }
            }
            object.insert("rank".to_string(), Value::from(rank));
            object.insert("flags".to_string(), Value::from(flags));
            object.insert("dimensions".to_string(), Value::Array(dims));
            if !max_dims.is_empty() {
                object.insert("max_dimensions".to_string(), Value::Array(max_dims));
            }
            if !permutations.is_empty() {
                object.insert(
                    "permutation_indices".to_string(),
                    Value::Array(permutations),
                );
            }
        }
        2 => {
            if data.len() < 4 {
                return Err("HDF5: truncated dataspace v2 message".to_string());
            }
            let rank = data[1] as usize;
            let flags = data[2];
            let space_type = data[3];
            if rank > MAX_RANK {
                return Err(format!(
                    "HDF5: dataspace rank {rank} exceeds limit {MAX_RANK}"
                ));
            }
            let mut cursor = 4usize;
            let mut dims = Vec::new();
            for _ in 0..rank {
                let dim = h5.length_at(data, cursor)?;
                cursor = cursor
                    .checked_add(h5.length_size)
                    .ok_or_else(|| "HDF5: dataspace cursor overflow".to_string())?;
                dims.push(Value::from(dim));
            }
            let mut max_dims = Vec::new();
            if flags & 1 != 0 {
                for _ in 0..rank {
                    let dim = h5.length_at(data, cursor)?;
                    cursor = cursor
                        .checked_add(h5.length_size)
                        .ok_or_else(|| "HDF5: dataspace cursor overflow".to_string())?;
                    max_dims.push(Value::from(dim));
                }
            }
            object.insert("rank".to_string(), Value::from(rank));
            object.insert("flags".to_string(), Value::from(flags));
            object.insert(
                "type".to_string(),
                Value::String(
                    match space_type {
                        0 => "scalar",
                        1 => "simple",
                        2 => "null",
                        _ => "unknown",
                    }
                    .to_string(),
                ),
            );
            object.insert("dimensions".to_string(), Value::Array(dims));
            if !max_dims.is_empty() {
                object.insert("max_dimensions".to_string(), Value::Array(max_dims));
            }
        }
        other => return Err(format!("HDF5: unsupported dataspace version {other}")),
    }
    Ok(Value::Object(object))
}

fn datatype_class_name(class: u8) -> &'static str {
    match class {
        0 => "fixed_point",
        1 => "floating_point",
        2 => "time",
        3 => "string",
        4 => "bitfield",
        5 => "opaque",
        6 => "compound",
        7 => "reference",
        8 => "enumerated",
        9 => "variable_length",
        10 => "array",
        11 => "complex",
        _ => "unknown",
    }
}

#[derive(Clone)]
struct CompoundMember {
    name: String,
    offset: u32,
    datatype: Hdf5Type,
}

#[derive(Clone)]
struct Hdf5Type {
    class: u8,
    size: u32,
    little_endian: bool,
    signed: bool,
    bit_offset: u16,
    bit_precision: u16,
    padding: u8,
    charset: u8,
    enum_members: Vec<(String, Vec<u8>)>,
    compound_members: Vec<CompoundMember>,
    base: Option<Box<Hdf5Type>>,
}

impl Hdf5Type {
    fn new(class: u8, size: u32) -> Self {
        Self {
            class,
            size,
            little_endian: true,
            signed: false,
            bit_offset: 0,
            bit_precision: 0,
            padding: 0,
            charset: 0,
            enum_members: Vec::new(),
            compound_members: Vec::new(),
            base: None,
        }
    }

    fn is_enum_bool(&self) -> bool {
        if self.class != 8 || self.enum_members.len() != 2 {
            return false;
        }
        let has_false = self
            .enum_members
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("false"));
        let has_true = self
            .enum_members
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("true"));
        has_false && has_true
    }
}

fn round_up8(value: usize) -> usize {
    value.saturating_add(7) & !7usize
}

fn read_cstring_region(
    data: &[u8],
    cursor: usize,
    padded: bool,
) -> Result<(String, usize), String> {
    let slice = data
        .get(cursor..)
        .ok_or_else(|| "HDF5: truncated member name".to_string())?;
    let end = slice
        .iter()
        .position(|byte| *byte == 0)
        .ok_or_else(|| "HDF5: unterminated datatype member name".to_string())?;
    let name = String::from_utf8_lossy(&slice[..end]).into_owned();
    let raw_len = end + 1;
    let consumed = if padded { round_up8(raw_len) } else { raw_len };
    if cursor
        .checked_add(consumed)
        .is_none_or(|next| next > data.len())
    {
        return Err("HDF5: truncated datatype member name padding".to_string());
    }
    Ok((name, consumed))
}

fn parse_datatype_full(data: &[u8], depth: usize) -> Result<(Value, Hdf5Type, usize), String> {
    if depth > MAX_TYPE_DEPTH {
        return Err(format!(
            "HDF5: datatype nesting exceeds limit {MAX_TYPE_DEPTH}"
        ));
    }
    if data.len() < 8 {
        return Err("HDF5: truncated datatype message".to_string());
    }
    let class_and_version = data[0];
    let version = class_and_version >> 4;
    let class = class_and_version & 0x0f;
    let bitfield = [data[1], data[2], data[3]];
    let size = read_u32_le(data, 4)?;
    let bit_field =
        u32::from(bitfield[0]) | (u32::from(bitfield[1]) << 8) | (u32::from(bitfield[2]) << 16);
    let mut ty = Hdf5Type::new(class, size);
    let mut object = Map::new();
    object.insert(
        "class".to_string(),
        Value::String(datatype_class_name(class).to_string()),
    );
    object.insert("class_id".to_string(), Value::from(class));
    object.insert("version".to_string(), Value::from(version));
    object.insert("size".to_string(), Value::from(size));
    object.insert("bit_field".to_string(), Value::from(bit_field));
    let mut consumed = 8usize;
    match class {
        0 | 4 => {
            ty.little_endian = bitfield[0] & 1 == 0;
            ty.signed = class == 0 && bitfield[0] & 0x08 != 0;
            if class == 0 {
                object.insert(
                    "byte_order".to_string(),
                    Value::from(if ty.little_endian { "little" } else { "big" }),
                );
                object.insert("signed".to_string(), Value::Bool(ty.signed));
            }
            if data.len() >= 12 {
                ty.bit_offset = read_u16_le(data, 8)?;
                ty.bit_precision = read_u16_le(data, 10)?;
                if class == 0 {
                    object.insert("bit_offset".to_string(), Value::from(ty.bit_offset));
                    object.insert("bit_precision".to_string(), Value::from(ty.bit_precision));
                }
                consumed = 12;
            }
        }
        1 => {
            ty.little_endian = bitfield[0] & 1 == 0;
            object.insert(
                "byte_order".to_string(),
                Value::from(if ty.little_endian { "little" } else { "big" }),
            );
            if data.len() >= 20 {
                ty.bit_offset = read_u16_le(data, 8)?;
                ty.bit_precision = read_u16_le(data, 10)?;
                object.insert("bit_offset".to_string(), Value::from(ty.bit_offset));
                object.insert("bit_precision".to_string(), Value::from(ty.bit_precision));
                object.insert("exponent_location".to_string(), Value::from(data[12]));
                object.insert("exponent_size".to_string(), Value::from(data[13]));
                object.insert("mantissa_location".to_string(), Value::from(data[14]));
                object.insert("mantissa_size".to_string(), Value::from(data[15]));
                object.insert(
                    "exponent_bias".to_string(),
                    Value::from(read_u32_le(data, 16)?),
                );
                consumed = 20;
            } else if data.len() >= 12 {
                consumed = 12;
            }
        }
        3 => {
            ty.padding = bitfield[0] & 0x0f;
            ty.charset = (bitfield[0] >> 4) & 0x0f;
            object.insert(
                "padding".to_string(),
                Value::String(
                    match ty.padding {
                        0 => "null_terminate",
                        1 => "null_pad",
                        2 => "space_pad",
                        _ => "unknown",
                    }
                    .to_string(),
                ),
            );
            object.insert(
                "charset".to_string(),
                Value::String(if ty.charset == 1 { "utf8" } else { "ascii" }.to_string()),
            );
        }
        5 => {
            let tag_len = bitfield[0] as usize;
            if let Some(tag) = data.get(8..8usize.saturating_add(tag_len.min(64))) {
                object.insert(
                    "tag".to_string(),
                    Value::String(
                        String::from_utf8_lossy(tag)
                            .trim_end_matches('\0')
                            .to_string(),
                    ),
                );
            }
            let tag_region = round_up8(tag_len.min(data.len().saturating_sub(8)));
            consumed = 8usize.saturating_add(tag_region).min(data.len());
        }
        6 => {
            let member_count = usize::from(bitfield[0]) | (usize::from(bitfield[1]) << 8);
            if member_count > MAX_TYPE_MEMBERS {
                return Err(format!(
                    "HDF5: compound member count {member_count} exceeds limit {MAX_TYPE_MEMBERS}"
                ));
            }
            let mut cursor = 8usize;
            let mut members = Vec::with_capacity(member_count);
            let mut members_json = Vec::with_capacity(member_count);
            let mut member_names = BTreeSet::new();
            for _ in 0..member_count {
                let padded_name = version < 3;
                let (name, name_consumed) = read_cstring_region(data, cursor, padded_name)?;
                if !member_names.insert(name.clone()) {
                    return Err(format!("HDF5: duplicate compound member name {name:?}"));
                }
                cursor = cursor
                    .checked_add(name_consumed)
                    .ok_or_else(|| "HDF5: compound cursor overflow".to_string())?;
                let member_offset = read_u32_le(data, cursor)?;
                cursor = cursor
                    .checked_add(4)
                    .ok_or_else(|| "HDF5: compound cursor overflow".to_string())?;
                if version == 1 {
                    // Dimensionality (1), reserved (3), permutation (4),
                    // reserved (4), dimension sizes (4 * 4 bytes).
                    let skip = 1 + 3 + 4 + 4 + 16;
                    cursor = cursor
                        .checked_add(skip)
                        .filter(|next| *next <= data.len())
                        .ok_or_else(|| "HDF5: truncated compound v1 member".to_string())?;
                }
                let member_slice = data
                    .get(cursor..)
                    .ok_or_else(|| "HDF5: truncated compound member datatype".to_string())?;
                let (member_json, member_type, member_consumed) =
                    parse_datatype_full(member_slice, depth + 1)?;
                cursor = cursor
                    .checked_add(member_consumed)
                    .ok_or_else(|| "HDF5: compound cursor overflow".to_string())?;
                members_json.push(json!({
                    "name": name,
                    "byte_offset": member_offset,
                    "datatype": member_json,
                }));
                members.push(CompoundMember {
                    name,
                    offset: member_offset,
                    datatype: member_type,
                });
            }
            consumed = cursor;
            object.insert("member_count".to_string(), Value::from(member_count as u64));
            object.insert("members".to_string(), Value::Array(members_json));
            ty.compound_members = members;
        }
        8 => {
            let member_count = usize::from(bitfield[0]) | (usize::from(bitfield[1]) << 8);
            if member_count > MAX_TYPE_MEMBERS {
                return Err(format!(
                    "HDF5: enum member count {member_count} exceeds limit {MAX_TYPE_MEMBERS}"
                ));
            }
            let base_slice = data
                .get(8..)
                .ok_or_else(|| "HDF5: truncated enum base datatype".to_string())?;
            let (base_json, base_type, base_consumed) = parse_datatype_full(base_slice, depth + 1)?;
            let mut cursor = 8usize
                .checked_add(base_consumed)
                .ok_or_else(|| "HDF5: enum cursor overflow".to_string())?;
            let mut enum_members = Vec::with_capacity(member_count);
            let mut members_json = Vec::with_capacity(member_count);
            let mut enum_names = BTreeSet::new();
            for _ in 0..member_count {
                let padded = version < 3;
                let (name, name_consumed) = read_cstring_region(data, cursor, padded)?;
                if !enum_names.insert(name.clone()) {
                    return Err(format!("HDF5: duplicate enum member name {name:?}"));
                }
                cursor = cursor
                    .checked_add(name_consumed)
                    .ok_or_else(|| "HDF5: enum cursor overflow".to_string())?;
                let value_len = usize::try_from(base_type.size)
                    .map_err(|_| "HDF5: enum base size exceeds address space".to_string())?;
                if value_len == 0 || value_len > 1024 {
                    return Err(format!("HDF5: unsupported enum base size {value_len}"));
                }
                let value_bytes = data
                    .get(cursor..cursor.saturating_add(value_len))
                    .ok_or_else(|| "HDF5: truncated enum member value".to_string())?;
                let value_region = if version < 3 {
                    round_up8(value_len)
                } else {
                    value_len
                };
                cursor = cursor
                    .checked_add(value_region)
                    .filter(|next| *next <= data.len())
                    .ok_or_else(|| "HDF5: truncated enum member value padding".to_string())?;
                let value_json = decode_hdf5_value(&base_type, value_bytes, depth + 1)
                    .unwrap_or_else(|error| {
                        json!({
                            "error": error,
                            "hex": hex_lower(&value_bytes[..value_bytes.len().min(32)]),
                        })
                    });
                members_json.push(json!({
                    "name": name,
                    "value": value_json,
                }));
                enum_members.push((name, value_bytes.to_vec()));
            }
            consumed = cursor;
            let mut updated = ty.clone();
            updated.base = Some(Box::new(base_type));
            updated.enum_members = enum_members;
            ty = updated;
            object.insert("base".to_string(), base_json);
            object.insert("member_count".to_string(), Value::from(member_count as u64));
            object.insert("members".to_string(), Value::Array(members_json));
            if ty.is_enum_bool() {
                object.insert("logical".to_string(), Value::String("bool".to_string()));
            }
        }
        _ => {}
    }
    Ok((Value::Object(object), ty, consumed.max(8).min(data.len())))
}

fn parse_datatype(data: &[u8]) -> Result<Value, String> {
    parse_datatype_full(data, 0).map(|(value, _, _)| value)
}

fn hdf5_float_value(value: f64) -> Value {
    if value.is_nan() {
        json!({"$float": "nan"})
    } else if value.is_infinite() {
        if value.is_sign_negative() {
            json!({"$float": "-inf"})
        } else {
            json!({"$float": "inf"})
        }
    } else {
        serde_json::Number::from_f64(value)
            .map(Value::Number)
            .unwrap_or(Value::Null)
    }
}

fn half_to_f64(bits: u16) -> f64 {
    let sign = if bits & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exponent = (bits >> 10) & 0x1f;
    let mantissa = bits & 0x03ff;
    match exponent {
        0 => {
            if mantissa == 0 {
                sign * 0.0
            } else {
                sign * f64::from(mantissa) * 2f64.powi(-24)
            }
        }
        0x1f => {
            if mantissa == 0 {
                sign * f64::INFINITY
            } else {
                f64::NAN
            }
        }
        _ => sign * (1.0 + f64::from(mantissa) / 1024.0) * 2f64.powi(i32::from(exponent) - 15),
    }
}

fn decode_fixed_value(ty: &Hdf5Type, raw: &[u8]) -> Option<Value> {
    let size = usize::try_from(ty.size).ok()?;
    if size == 0 || size > 8 || raw.len() < size {
        return None;
    }
    let precision = if ty.bit_precision == 0 {
        u16::try_from(size * 8).ok()?
    } else {
        ty.bit_precision
    };
    if ty.bit_offset != 0 || usize::from(precision) != size * 8 {
        return None;
    }
    let mut value = 0u64;
    if ty.little_endian {
        for (index, byte) in raw[..size].iter().enumerate() {
            value |= u64::from(*byte) << (index * 8);
        }
    } else {
        for byte in &raw[..size] {
            value = (value << 8) | u64::from(*byte);
        }
    }
    if ty.signed {
        let shift = 64usize.saturating_sub(size * 8);
        let signed = ((value << shift) as i64) >> shift;
        Some(Value::from(signed))
    } else {
        Some(Value::from(value))
    }
}

fn decode_float_value(ty: &Hdf5Type, raw: &[u8]) -> Option<Value> {
    let size = usize::try_from(ty.size).ok()?;
    if raw.len() < size {
        return None;
    }
    let bytes = &raw[..size];
    let value = match size {
        2 => {
            let bits = if ty.little_endian {
                u16::from_le_bytes([bytes[0], bytes[1]])
            } else {
                u16::from_be_bytes([bytes[0], bytes[1]])
            };
            half_to_f64(bits)
        }
        4 => {
            let bits = if ty.little_endian {
                u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
            } else {
                u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
            };
            f64::from(f32::from_bits(bits))
        }
        8 => {
            let bits = if ty.little_endian {
                u64::from_le_bytes([
                    bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
                ])
            } else {
                u64::from_be_bytes([
                    bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
                ])
            };
            f64::from_bits(bits)
        }
        _ => return None,
    };
    Some(hdf5_float_value(value))
}

fn decode_hdf5_value(ty: &Hdf5Type, raw: &[u8], depth: usize) -> Result<Value, String> {
    if depth > MAX_TYPE_DEPTH {
        return Err("HDF5: value decoding nesting exceeds limit".to_string());
    }
    let size = usize::try_from(ty.size).unwrap_or(usize::MAX);
    let available = raw.len().min(size);
    let bytes = &raw[..available];
    match ty.class {
        0 => decode_fixed_value(ty, raw)
            .ok_or_else(|| "HDF5: unsupported fixed-point layout".to_string()),
        1 => decode_float_value(ty, raw)
            .ok_or_else(|| "HDF5: unsupported floating-point layout".to_string()),
        3 => {
            let limited = &bytes[..bytes.len().min(MAX_STRING_BYTES)];
            let truncated = match ty.padding {
                0 | 1 => match limited.iter().position(|byte| *byte == 0) {
                    Some(index) => &limited[..index],
                    None => limited,
                },
                2 => {
                    let mut end = limited.len();
                    while end > 0 && (limited[end - 1] == 0 || limited[end - 1] == b' ') {
                        end -= 1;
                    }
                    match limited[..end].iter().position(|byte| *byte == 0) {
                        Some(index) => &limited[..index],
                        None => &limited[..end],
                    }
                }
                _ => limited,
            };
            Ok(Value::String(
                String::from_utf8_lossy(truncated).into_owned(),
            ))
        }
        4 => decode_fixed_value(ty, raw).ok_or_else(|| "HDF5: unsupported bitfield".to_string()),
        6 => {
            let mut object = Map::new();
            for member in &ty.compound_members {
                let offset = member.offset as usize;
                let member_size = usize::try_from(member.datatype.size).unwrap_or(usize::MAX);
                let value = match offset.checked_add(member_size) {
                    Some(end) if end <= raw.len() && member_size > 0 => {
                        decode_hdf5_value(&member.datatype, &raw[offset..end], depth + 1)
                            .unwrap_or_else(|error| json!({"error": error}))
                    }
                    _ => Value::Null,
                };
                object.insert(member.name.clone(), value);
            }
            Ok(Value::Object(object))
        }
        8 => {
            if let Some(base) = &ty.base {
                for (name, stored) in &ty.enum_members {
                    if stored.as_slice() == bytes {
                        if ty.is_enum_bool() {
                            return Ok(Value::Bool(name.eq_ignore_ascii_case("true")));
                        }
                        return Ok(Value::String(name.clone()));
                    }
                }
                return decode_hdf5_value(base, raw, depth + 1);
            }
            Err("HDF5: enum datatype has no base type".to_string())
        }
        _ => Ok(json!({
            "hex": hex_lower(&bytes[..bytes.len().min(32)]),
            "byte_length": available,
            "unsupported_class": datatype_class_name(ty.class),
        })),
    }
}

fn parse_link_message(h5: &Hdf5<'_>, data: &[u8]) -> Result<Value, String> {
    if data.len() < 2 {
        return Err("HDF5: truncated link message".to_string());
    }
    let version = data[0];
    let flags = data[1];
    let mut cursor = 2usize;
    let link_type = if flags & 0x08 != 0 {
        let value = *data
            .get(cursor)
            .ok_or_else(|| "HDF5: truncated link type".to_string())?;
        cursor += 1;
        value
    } else {
        0u8
    };
    let creation_order = if flags & 0x04 != 0 {
        let value = read_u64_le(data, cursor)?;
        cursor = cursor
            .checked_add(8)
            .ok_or_else(|| "HDF5: link cursor overflow".to_string())?;
        Some(value)
    } else {
        None
    };
    let charset = if flags & 0x10 != 0 {
        let value = *data
            .get(cursor)
            .ok_or_else(|| "HDF5: truncated link charset".to_string())?;
        cursor += 1;
        Some(value)
    } else {
        None
    };
    let name_width = 1usize << (flags & 0x03);
    let name_len = read_uint_le(data, cursor, name_width)?;
    cursor = cursor
        .checked_add(name_width)
        .ok_or_else(|| "HDF5: link cursor overflow".to_string())?;
    let name_len_usize = usize::try_from(name_len)
        .map_err(|_| "HDF5: link name length exceeds address space".to_string())?;
    let name_end = cursor
        .checked_add(name_len_usize)
        .ok_or_else(|| "HDF5: link name overflow".to_string())?;
    let name_bytes = data
        .get(cursor..name_end)
        .ok_or_else(|| "HDF5: truncated link name".to_string())?;
    let name = string_from_bytes(name_bytes);
    cursor = name_end;
    let mut object = Map::new();
    object.insert("version".to_string(), Value::from(version));
    object.insert("flags".to_string(), Value::from(flags));
    object.insert("name".to_string(), Value::String(name));
    if let Some(order) = creation_order {
        object.insert("creation_order".to_string(), Value::from(order));
    }
    if let Some(charset) = charset {
        object.insert(
            "charset".to_string(),
            Value::String(if charset == 1 { "utf8" } else { "ascii" }.to_string()),
        );
    }
    match link_type {
        0 => {
            let address = h5.offset_at(data, cursor)?;
            object.insert("type".to_string(), Value::String("hard".to_string()));
            object.insert(
                "object_header_address".to_string(),
                h5.address_json(address),
            );
        }
        1 => {
            let len = read_u16_le(data, cursor)? as usize;
            let start = cursor + 2;
            let bytes = data
                .get(
                    start
                        ..start
                            .checked_add(len)
                            .ok_or_else(|| "HDF5: soft link overflow".to_string())?,
                )
                .ok_or_else(|| "HDF5: truncated soft link".to_string())?;
            object.insert("type".to_string(), Value::String("soft".to_string()));
            object.insert(
                "target".to_string(),
                Value::String(string_from_bytes(bytes)),
            );
        }
        64 => {
            let len = read_u16_le(data, cursor)? as usize;
            let start = cursor + 2;
            let bytes = data
                .get(
                    start
                        ..start
                            .checked_add(len)
                            .ok_or_else(|| "HDF5: external link overflow".to_string())?,
                )
                .ok_or_else(|| "HDF5: truncated external link".to_string())?;
            object.insert("type".to_string(), Value::String("external".to_string()));
            object.insert(
                "target".to_string(),
                Value::String(string_from_bytes(bytes)),
            );
        }
        other => {
            let len = read_u16_le(data, cursor)? as usize;
            let start = cursor + 2;
            let bytes = data
                .get(
                    start
                        ..start
                            .checked_add(len)
                            .ok_or_else(|| "HDF5: user link overflow".to_string())?,
                )
                .ok_or_else(|| "HDF5: truncated user link".to_string())?;
            object.insert("type".to_string(), Value::String(format!("user_{other}")));
            object.insert(
                "target".to_string(),
                Value::String(string_from_bytes(bytes)),
            );
        }
    }
    Ok(Value::Object(object))
}

fn parse_link_info(h5: &Hdf5<'_>, data: &[u8]) -> Result<Value, String> {
    if data.len() < 2 {
        return Err("HDF5: truncated link info message".to_string());
    }
    let version = data[0];
    let flags = data[1];
    let mut cursor = 2usize;
    let max_creation_index = if flags & 1 != 0 {
        let value = read_u64_le(data, cursor)?;
        cursor = cursor
            .checked_add(8)
            .ok_or_else(|| "HDF5: link info overflow".to_string())?;
        Some(value)
    } else {
        None
    };
    let fractal_heap_address = h5.offset_at(data, cursor)?;
    cursor = cursor
        .checked_add(h5.offset_size)
        .ok_or_else(|| "HDF5: link info overflow".to_string())?;
    let name_btree_address = h5.offset_at(data, cursor)?;
    cursor = cursor
        .checked_add(h5.offset_size)
        .ok_or_else(|| "HDF5: link info overflow".to_string())?;
    let creation_order_btree_address = if flags & 2 != 0 {
        Some(h5.offset_at(data, cursor)?)
    } else {
        None
    };
    let mut object = Map::new();
    object.insert("version".to_string(), Value::from(version));
    object.insert("flags".to_string(), Value::from(flags));
    if let Some(value) = max_creation_index {
        object.insert("max_creation_index".to_string(), Value::from(value));
    }
    object.insert(
        "fractal_heap_address".to_string(),
        h5.address_json(fractal_heap_address),
    );
    object.insert(
        "name_btree_address".to_string(),
        h5.address_json(name_btree_address),
    );
    if let Some(address) = creation_order_btree_address {
        object.insert(
            "creation_order_btree_address".to_string(),
            h5.address_json(address),
        );
    }
    object.insert(
        "links_are_dense".to_string(),
        Value::Bool(!h5.is_undefined(fractal_heap_address)),
    );
    Ok(Value::Object(object))
}

fn parse_attribute(h5: &Hdf5<'_>, data: &[u8]) -> Result<Value, String> {
    let version = *data
        .first()
        .ok_or_else(|| "HDF5: empty attribute message".to_string())?;
    let (flags, name_size, datatype_size, dataspace_size, header_len) = match version {
        1 => {
            if data.len() < 8 {
                return Err("HDF5: truncated attribute v1 message".to_string());
            }
            (
                0u8,
                read_u16_le(data, 2)? as usize,
                read_u16_le(data, 4)? as usize,
                read_u16_le(data, 6)? as usize,
                8usize,
            )
        }
        2 => {
            if data.len() < 8 {
                return Err("HDF5: truncated attribute v2 message".to_string());
            }
            (
                data[1],
                read_u16_le(data, 2)? as usize,
                read_u16_le(data, 4)? as usize,
                read_u16_le(data, 6)? as usize,
                8usize,
            )
        }
        3 => {
            if data.len() < 9 {
                return Err("HDF5: truncated attribute v3 message".to_string());
            }
            (
                data[1],
                read_u16_le(data, 2)? as usize,
                read_u16_le(data, 4)? as usize,
                read_u16_le(data, 6)? as usize,
                9usize,
            )
        }
        other => return Err(format!("HDF5: unsupported attribute version {other}")),
    };
    let pad8 = |value: usize| value.saturating_add(7) & !7usize;
    let name_region = if version == 1 {
        pad8(name_size)
    } else {
        name_size
    };
    let dtype_region = if version == 1 {
        pad8(datatype_size)
    } else {
        datatype_size
    };
    let dspace_region = if version == 1 {
        pad8(dataspace_size)
    } else {
        dataspace_size
    };
    let mut cursor = header_len;
    let name_bytes = data
        .get(
            cursor
                ..cursor
                    .checked_add(name_region)
                    .ok_or_else(|| "HDF5: attribute overflow".to_string())?,
        )
        .ok_or_else(|| "HDF5: truncated attribute name".to_string())?;
    let name = string_from_bytes(name_bytes.get(..name_size).unwrap_or(name_bytes));
    cursor = cursor
        .checked_add(name_region)
        .ok_or_else(|| "HDF5: attribute cursor overflow".to_string())?;
    let datatype_bytes = data
        .get(
            cursor
                ..cursor
                    .checked_add(datatype_size)
                    .ok_or_else(|| "HDF5: attribute overflow".to_string())?,
        )
        .ok_or_else(|| "HDF5: truncated attribute datatype".to_string())?;
    let datatype_shared = flags & 1 != 0;
    let datatype = if datatype_shared {
        json!({"shared": true, "bytes": datatype_size})
    } else {
        parse_datatype(datatype_bytes).unwrap_or_else(|error| json!({"error": error}))
    };
    cursor = cursor
        .checked_add(dtype_region)
        .ok_or_else(|| "HDF5: attribute cursor overflow".to_string())?;
    let dataspace_bytes = data
        .get(
            cursor
                ..cursor
                    .checked_add(dataspace_size)
                    .ok_or_else(|| "HDF5: attribute overflow".to_string())?,
        )
        .ok_or_else(|| "HDF5: truncated attribute dataspace".to_string())?;
    let dataspace_shared = flags & 2 != 0;
    let dataspace = if dataspace_shared {
        json!({"shared": true, "bytes": dataspace_size})
    } else {
        parse_dataspace(h5, dataspace_bytes).unwrap_or_else(|error| json!({"error": error}))
    };
    cursor = cursor
        .checked_add(dspace_region)
        .ok_or_else(|| "HDF5: attribute cursor overflow".to_string())?;
    let raw_data = data.get(cursor..).unwrap_or(&[]);
    let mut object = Map::new();
    object.insert("version".to_string(), Value::from(version));
    object.insert("name".to_string(), Value::String(name));
    object.insert("datatype_shared".to_string(), Value::Bool(datatype_shared));
    object.insert(
        "dataspace_shared".to_string(),
        Value::Bool(dataspace_shared),
    );
    object.insert("datatype".to_string(), datatype);
    object.insert("dataspace".to_string(), dataspace);
    object.insert("data_bytes".to_string(), Value::from(raw_data.len() as u64));
    object.insert(
        "data_sha256".to_string(),
        Value::String(sha256_hex(raw_data)),
    );
    let _ = h5;
    Ok(Value::Object(object))
}

fn parse_continuation_target(h5: &Hdf5<'_>, data: &[u8]) -> Result<(u64, u64), String> {
    let address = h5.offset_at(data, 0)?;
    let length = h5.length_at(data, h5.offset_size)?;
    Ok((address, length))
}

fn layout_class_name(class: u8) -> &'static str {
    match class {
        0 => "compact",
        1 => "contiguous",
        2 => "chunked",
        _ => "unknown",
    }
}

fn chunk_index_name(kind: u8) -> &'static str {
    match kind {
        0 => "btree_v1",
        1 => "single_chunk",
        2 => "implicit",
        3 => "fixed_array",
        4 => "extensible_array",
        5 => "btree_v2",
        _ => "unknown",
    }
}

fn parse_data_layout(h5: &Hdf5<'_>, data: &[u8]) -> Result<LayoutInfo, String> {
    let version = *data
        .first()
        .ok_or_else(|| "HDF5: empty data layout message".to_string())?;
    let mut object = Map::new();
    object.insert("version".to_string(), Value::from(version));
    if version < 3 {
        // Legacy v1/v2 layouts are intentionally reported as metadata only.
        let dimensionality = data.get(1).copied();
        let class = data.get(2).copied();
        object.insert(
            "class".to_string(),
            Value::String(
                class
                    .map(layout_class_name)
                    .unwrap_or("unknown")
                    .to_string(),
            ),
        );
        if let Some(class) = class {
            object.insert("class_id".to_string(), Value::from(class));
        }
        if let Some(dimensionality) = dimensionality {
            object.insert("dimensionality".to_string(), Value::from(dimensionality));
        }
        object.insert(
            "note".to_string(),
            Value::String("legacy v1/v2 data layout reported as metadata only".to_string()),
        );
        return Ok(LayoutInfo {
            json: Value::Object(object),
            storage: LayoutStorage::None,
        });
    }
    if version > 4 {
        object.insert(
            "note".to_string(),
            Value::String(format!("unsupported data layout version {version}")),
        );
        return Ok(LayoutInfo {
            json: Value::Object(object),
            storage: LayoutStorage::None,
        });
    }
    let class = *data
        .get(1)
        .ok_or_else(|| "HDF5: truncated data layout message".to_string())?;
    object.insert("class_id".to_string(), Value::from(class));
    object.insert(
        "class".to_string(),
        Value::String(layout_class_name(class).to_string()),
    );
    match class {
        0 => {
            let size = read_u16_le(data, 2)? as usize;
            let bytes = data
                .get(4..4usize.saturating_add(size))
                .ok_or_else(|| "HDF5: truncated compact dataset data".to_string())?;
            object.insert("data_size".to_string(), Value::from(size as u64));
            object.insert("data_decoded".to_string(), Value::Bool(true));
            Ok(LayoutInfo {
                json: Value::Object(object),
                storage: LayoutStorage::Compact(bytes.to_vec()),
            })
        }
        1 => {
            let address = h5.offset_at(data, 2)?;
            let size = h5.length_at(
                data,
                2usize
                    .checked_add(h5.offset_size)
                    .ok_or_else(|| "HDF5: layout offset overflow".to_string())?,
            )?;
            object.insert("address".to_string(), h5.address_json(address));
            object.insert("size".to_string(), Value::from(size));
            object.insert("data_decoded".to_string(), Value::Bool(true));
            Ok(LayoutInfo {
                json: Value::Object(object),
                storage: LayoutStorage::Contiguous { address, size },
            })
        }
        2 => {
            object.insert("data_decoded".to_string(), Value::Bool(false));
            object.insert(
                "note".to_string(),
                Value::String("chunked dataset storage is reported as metadata only".to_string()),
            );
            if version == 3 {
                let dimensionality = *data
                    .get(2)
                    .ok_or_else(|| "HDF5: truncated chunked layout".to_string())?
                    as usize;
                if dimensionality > MAX_RANK {
                    return Err(format!(
                        "HDF5: chunk dimensionality {dimensionality} exceeds limit {MAX_RANK}"
                    ));
                }
                let address = h5.offset_at(data, 3)?;
                let mut cursor = 3usize
                    .checked_add(h5.offset_size)
                    .ok_or_else(|| "HDF5: chunk layout cursor overflow".to_string())?;
                let mut chunk_dims = Vec::with_capacity(dimensionality);
                for _ in 0..dimensionality {
                    let dim = read_u32_le(data, cursor)?;
                    cursor = cursor
                        .checked_add(4)
                        .ok_or_else(|| "HDF5: chunk layout cursor overflow".to_string())?;
                    chunk_dims.push(Value::from(dim));
                }
                let element_size = read_u32_le(data, cursor)?;
                cursor = cursor
                    .checked_add(4)
                    .ok_or_else(|| "HDF5: chunk layout cursor overflow".to_string())?;
                let indexing_type = *data
                    .get(cursor)
                    .ok_or_else(|| "HDF5: truncated chunk index type".to_string())?;
                cursor += 1;
                object.insert(
                    "dimensionality".to_string(),
                    Value::from(dimensionality as u64),
                );
                object.insert("address".to_string(), h5.address_json(address));
                object.insert("chunk_dimensions".to_string(), Value::Array(chunk_dims));
                object.insert("element_size".to_string(), Value::from(element_size));
                object.insert("indexing_type".to_string(), Value::from(indexing_type));
                object.insert(
                    "indexing_type_name".to_string(),
                    Value::String(chunk_index_name(indexing_type).to_string()),
                );
                if let Some(rest) = data.get(cursor..) {
                    object.insert(
                        "index_metadata_bytes".to_string(),
                        Value::from(rest.len() as u64),
                    );
                    let prefix = &rest[..rest.len().min(32)];
                    if !prefix.is_empty() {
                        object.insert(
                            "index_metadata_hex".to_string(),
                            Value::String(hex_lower(prefix)),
                        );
                    }
                }
            } else if data.len() >= 5 {
                object.insert("flags".to_string(), Value::from(data[2]));
                object.insert("dimensionality".to_string(), Value::from(data[3]));
                let encoded_len = data[4] as usize;
                object.insert(
                    "encoded_dimension_bytes".to_string(),
                    Value::from(encoded_len as u64),
                );
                let prefix = &data[5..data.len().min(5usize.saturating_add(32))];
                if !prefix.is_empty() {
                    object.insert("metadata_hex".to_string(), Value::String(hex_lower(prefix)));
                }
            }
            Ok(LayoutInfo {
                json: Value::Object(object),
                storage: LayoutStorage::None,
            })
        }
        other => {
            object.insert(
                "note".to_string(),
                Value::String(format!("unknown data layout class {other}")),
            );
            Ok(LayoutInfo {
                json: Value::Object(object),
                storage: LayoutStorage::None,
            })
        }
    }
}

fn parse_filter_pipeline(data: &[u8]) -> Result<Value, String> {
    if data.len() < 2 {
        return Err("HDF5: truncated filter pipeline message".to_string());
    }
    let version = data[0];
    let declared_count = data[1] as usize;
    let mut object = Map::new();
    object.insert("version".to_string(), Value::from(version));
    object.insert("count".to_string(), Value::from(declared_count as u64));
    if !matches!(version, 1 | 2) {
        object.insert(
            "note".to_string(),
            Value::String(format!(
                "unsupported filter pipeline version {version}; metadata only"
            )),
        );
        object.insert("raw_bytes".to_string(), Value::from(data.len() as u64));
        return Ok(Value::Object(object));
    }
    let mut cursor = if version == 1 {
        if data.len() < 8 {
            return Err("HDF5: truncated filter pipeline v1 header".to_string());
        }
        8usize
    } else {
        2usize
    };
    let parsed_count = declared_count.min(MAX_FILTERS);
    if declared_count > parsed_count {
        object.insert("filters_truncated".to_string(), Value::Bool(true));
    }
    let mut filters = Vec::with_capacity(parsed_count);
    for _ in 0..parsed_count {
        let header_end = cursor
            .checked_add(8)
            .filter(|end| *end <= data.len())
            .ok_or_else(|| "HDF5: truncated filter header".to_string())?;
        let filter_id = read_u16_le(data, cursor)?;
        let name_len = read_u16_le(data, cursor + 2)? as usize;
        let flags = read_u16_le(data, cursor + 4)?;
        let client_count = read_u16_le(data, cursor + 6)? as usize;
        cursor = header_end;
        if name_len > MAX_STRING_BYTES {
            return Err(format!(
                "HDF5: filter name length {name_len} exceeds limit {MAX_STRING_BYTES}"
            ));
        }
        let name_end = cursor
            .checked_add(name_len)
            .filter(|end| *end <= data.len())
            .ok_or_else(|| "HDF5: truncated filter name".to_string())?;
        let name = string_from_bytes(&data[cursor..name_end]);
        let name_region = if version == 1 {
            round_up8(name_len)
        } else {
            name_len
        };
        cursor = cursor
            .checked_add(name_region)
            .filter(|end| *end <= data.len())
            .ok_or_else(|| "HDF5: truncated filter name padding".to_string())?;
        let client_bytes = client_count
            .checked_mul(4)
            .ok_or_else(|| "HDF5: filter client data overflow".to_string())?;
        let client_region = if version == 1 {
            round_up8(client_bytes)
        } else {
            client_bytes
        };
        cursor = cursor
            .checked_add(client_region)
            .filter(|end| *end <= data.len())
            .ok_or_else(|| "HDF5: truncated filter client data".to_string())?;
        let client_start = cursor
            .checked_sub(client_region)
            .ok_or_else(|| "HDF5: filter cursor overflow".to_string())?;
        let mut client_data = Vec::new();
        for index in 0..client_count.min(MAX_FILTER_CLIENT_VALUES) {
            let value_pos = client_start
                .checked_add(index.saturating_mul(4))
                .ok_or_else(|| "HDF5: filter client offset overflow".to_string())?;
            client_data.push(Value::from(read_u32_le(data, value_pos)?));
        }
        if client_count > MAX_FILTER_CLIENT_VALUES {
            object.insert("filters_truncated".to_string(), Value::Bool(true));
        }
        filters.push(json!({
            "id": filter_id,
            "name": name,
            "flags": flags,
            "client_data_count": client_count,
            "client_data": client_data,
        }));
    }
    object.insert("filters".to_string(), Value::Array(filters));
    Ok(Value::Object(object))
}

fn sample_statistics(values: &[Value]) -> Value {
    let mut numeric_count = 0usize;
    let mut numeric_sum = 0.0f64;
    let mut numeric_min: Option<(f64, Value)> = None;
    let mut numeric_max: Option<(f64, Value)> = None;
    let mut true_count = 0usize;
    let mut false_count = 0usize;
    let mut string_count = 0usize;
    let mut null_count = 0usize;
    let mut non_finite_count = 0usize;
    for value in values {
        match value {
            Value::Null => null_count += 1,
            Value::Bool(true) => true_count += 1,
            Value::Bool(false) => false_count += 1,
            Value::String(_) => string_count += 1,
            Value::Number(number) => {
                if let Some(as_f64) = number.as_f64() {
                    numeric_count += 1;
                    numeric_sum += as_f64;
                    if numeric_min.as_ref().is_none_or(|(min, _)| as_f64 < *min) {
                        numeric_min = Some((as_f64, value.clone()));
                    }
                    if numeric_max.as_ref().is_none_or(|(max, _)| as_f64 > *max) {
                        numeric_max = Some((as_f64, value.clone()));
                    }
                }
            }
            Value::Object(object) if object.contains_key("$float") => non_finite_count += 1,
            _ => {}
        }
    }
    let mut stats = Map::new();
    stats.insert("sample_size".to_string(), Value::from(values.len() as u64));
    if numeric_count > 0 {
        stats.insert(
            "numeric_count".to_string(),
            Value::from(numeric_count as u64),
        );
        if let Some((_, value)) = numeric_min {
            stats.insert("min".to_string(), value);
        }
        if let Some((_, value)) = numeric_max {
            stats.insert("max".to_string(), value);
        }
        let mean = numeric_sum / numeric_count as f64;
        if mean.is_finite() {
            stats.insert(
                "mean".to_string(),
                serde_json::Number::from_f64(mean)
                    .map(Value::Number)
                    .unwrap_or(Value::Null),
            );
        }
    }
    if true_count + false_count > 0 {
        stats.insert("true_count".to_string(), Value::from(true_count as u64));
        stats.insert("false_count".to_string(), Value::from(false_count as u64));
    }
    if string_count > 0 {
        stats.insert("string_count".to_string(), Value::from(string_count as u64));
    }
    if null_count > 0 {
        stats.insert("null_count".to_string(), Value::from(null_count as u64));
    }
    if non_finite_count > 0 {
        stats.insert(
            "non_finite_count".to_string(),
            Value::from(non_finite_count as u64),
        );
    }
    Value::Object(stats)
}

fn build_dataset_data(h5: &Hdf5<'_>, accumulator: &ObjectAccumulator) -> Value {
    let Some(dataspace) = accumulator.dataspace_info.as_ref() else {
        return json!({"error": "missing dataspace"});
    };
    let Some(datatype) = accumulator.datatype_info.as_ref() else {
        return json!({"error": "missing datatype"});
    };
    let Some(layout) = accumulator.layout_storage.as_ref() else {
        return json!({"error": "missing data layout"});
    };
    let layout_name = match layout {
        LayoutStorage::Compact(_) => "compact",
        LayoutStorage::Contiguous { .. } => "contiguous",
        LayoutStorage::None => return json!({"error": "dataset storage is not decoded"}),
    };
    let mut object = Map::new();
    object.insert("layout".to_string(), Value::String(layout_name.to_string()));
    object.insert(
        "datatype".to_string(),
        Value::String(datatype_class_name(datatype.class).to_string()),
    );
    let element_size = datatype.size as usize;
    object.insert("element_size".to_string(), Value::from(datatype.size));
    object.insert("rank".to_string(), Value::from(dataspace.rank as u64));
    object.insert(
        "dimensions".to_string(),
        Value::Array(
            dataspace
                .dimensions
                .iter()
                .map(|dim| Value::from(*dim))
                .collect(),
        ),
    );
    if element_size == 0 || element_size > MAX_DATASET_ELEMENT_BYTES {
        object.insert(
            "error".to_string(),
            Value::String(format!(
                "unsupported dataset element size {element_size} for value decoding"
            )),
        );
        return Value::Object(object);
    }
    let element_count = if dataspace.null_space {
        Some(0u64)
    } else if dataspace.rank == 0 {
        Some(1u64)
    } else {
        let mut total = 1u64;
        let mut overflow = false;
        for dim in &dataspace.dimensions {
            match total.checked_mul(*dim) {
                Some(value) => total = value,
                None => {
                    overflow = true;
                    break;
                }
            }
        }
        if overflow { None } else { Some(total) }
    };
    let Some(element_count) = element_count else {
        object.insert(
            "error".to_string(),
            Value::String("dataset element count overflow".to_string()),
        );
        return Value::Object(object);
    };
    object.insert("element_count".to_string(), Value::from(element_count));
    let expected_bytes = element_count.checked_mul(element_size as u64);
    let Some(expected_bytes) = expected_bytes else {
        object.insert(
            "error".to_string(),
            Value::String("dataset byte size overflow".to_string()),
        );
        return Value::Object(object);
    };
    if expected_bytes > usize::MAX as u64 {
        object.insert(
            "error".to_string(),
            Value::String("dataset byte size exceeds address space".to_string()),
        );
        return Value::Object(object);
    }
    let raw: &[u8] = match layout {
        LayoutStorage::Compact(bytes) => bytes.as_slice(),
        LayoutStorage::Contiguous { address, size } => {
            if h5.is_undefined(*address) {
                if *size == 0 {
                    &[]
                } else {
                    object.insert("allocated".to_string(), Value::Bool(false));
                    object.insert(
                        "error".to_string(),
                        Value::String("contiguous dataset has undefined address".to_string()),
                    );
                    return Value::Object(object);
                }
            } else {
                match h5.to_position_allow_end(*address, *size) {
                    Ok((position, length)) => match h5.data.get(position..position + length) {
                        Some(slice) => slice,
                        None => {
                            object.insert(
                                "error".to_string(),
                                Value::String("dataset data range is out of bounds".to_string()),
                            );
                            return Value::Object(object);
                        }
                    },
                    Err(error) => {
                        object.insert("error".to_string(), Value::String(error));
                        return Value::Object(object);
                    }
                }
            }
        }
        LayoutStorage::None => {
            object.insert(
                "error".to_string(),
                Value::String("dataset storage is not decoded".to_string()),
            );
            return Value::Object(object);
        }
    };
    object.insert("data_sha256".to_string(), Value::String(sha256_hex(raw)));
    object.insert("byte_length".to_string(), Value::from(raw.len() as u64));
    object.insert(
        "expected_byte_length".to_string(),
        Value::from(expected_bytes),
    );
    let mut truncated = false;
    if (raw.len() as u64) < expected_bytes {
        truncated = true;
        object.insert(
            "error".to_string(),
            Value::String(format!(
                "dataset data is truncated: {} bytes available, {expected_bytes} expected",
                raw.len()
            )),
        );
    }
    let complete_elements = (raw.len() / element_size) as u64;
    let available_elements = element_count.min(complete_elements);
    let sampled = element_count > MAX_DECODED_ELEMENTS || expected_bytes > MAX_DECODED_BYTES as u64;
    let target_elements = if sampled {
        let by_bytes = (MAX_DECODED_BYTES / element_size) as u64;
        available_elements
            .min(MAX_SAMPLE_ELEMENTS as u64)
            .min(by_bytes)
    } else {
        available_elements
    };
    let mut values = Vec::with_capacity(target_elements as usize);
    for index in 0..target_elements {
        let offset = (index as usize).saturating_mul(element_size);
        let end = offset.saturating_add(element_size);
        let Some(slice) = raw.get(offset..end) else {
            truncated = true;
            break;
        };
        match decode_hdf5_value(datatype, slice, 0) {
            Ok(value) => values.push(value),
            Err(error) => values.push(json!({"error": error})),
        }
    }
    if target_elements < element_count {
        truncated = true;
    }
    object.insert(
        "decoded_count".to_string(),
        Value::from(values.len() as u64),
    );
    object.insert("values".to_string(), Value::Array(values.clone()));
    if truncated {
        object.insert("truncated".to_string(), Value::Bool(true));
    }
    if sampled {
        object.insert("sampled".to_string(), Value::Bool(true));
        object.insert("sample_statistics".to_string(), sample_statistics(&values));
    }
    Value::Object(object)
}

struct Continuation {
    address: u64,
    length: u64,
}

fn process_message(
    h5: &Hdf5<'_>,
    msg_type: u16,
    flags: u8,
    data: &[u8],
    accumulator: &mut ObjectAccumulator,
    continuations: &mut VecDeque<Continuation>,
) -> Result<(), String> {
    if data.len() > MAX_MESSAGE_DATA {
        return Err(format!(
            "HDF5: object header message size {} exceeds limit {MAX_MESSAGE_DATA}",
            data.len()
        ));
    }
    let type_name = message_type_name(msg_type);
    *accumulator
        .message_types
        .entry(type_name.to_string())
        .or_default() += 1;
    if accumulator.messages.len() >= MAX_MESSAGES_PER_OBJECT {
        accumulator.messages_truncated = true;
    } else {
        let mut entry = Map::new();
        entry.insert("type".to_string(), Value::from(msg_type));
        entry.insert(
            "type_name".to_string(),
            Value::String(type_name.to_string()),
        );
        entry.insert("flags".to_string(), Value::from(flags));
        entry.insert("size".to_string(), Value::from(data.len() as u64));
        accumulator.messages.push(Value::Object(entry));
    }
    match msg_type {
        0 => {}
        1 => {
            if accumulator.dataspace.is_some() {
                return Err("HDF5: duplicate dataspace message".to_string());
            }
            let dataspace = parse_dataspace(h5, data)?;
            accumulator.dataspace_info = Some(DataspaceInfo::from_json(&dataspace));
            accumulator.dataspace = Some(dataspace);
        }
        2 => {
            if accumulator.link_info.is_some() {
                return Err("HDF5: duplicate link info message".to_string());
            }
            accumulator.link_info = Some(parse_link_info(h5, data)?);
        }
        3 => {
            if accumulator.datatype.is_some() {
                return Err("HDF5: duplicate datatype message".to_string());
            }
            let (datatype, datatype_info, _) = parse_datatype_full(data, 0)?;
            accumulator.datatype = Some(datatype);
            accumulator.datatype_info = Some(datatype_info);
        }
        6 => {
            if accumulator.links.len() < MAX_LINKS {
                let link = parse_link_message(h5, data)?;
                accumulator.links.push(link);
            } else {
                accumulator.links_truncated = true;
            }
        }
        8 => {
            if accumulator.data_layout.is_some() {
                return Err("HDF5: duplicate data layout message".to_string());
            }
            let layout = parse_data_layout(h5, data)?;
            accumulator.data_layout = Some(layout.json);
            accumulator.layout_storage = Some(layout.storage);
        }
        10 => {
            accumulator.has_group_info = true;
        }
        11 => {
            if accumulator.filter_pipeline.is_some() {
                return Err("HDF5: duplicate filter pipeline message".to_string());
            }
            accumulator.filter_pipeline = Some(parse_filter_pipeline(data)?);
        }
        12 => {
            if accumulator.attributes.len() < MAX_ATTRIBUTES {
                let attribute = parse_attribute(h5, data)?;
                accumulator.attributes.push(attribute);
            } else {
                accumulator.attributes_truncated = true;
            }
        }
        13 => {
            let comment = string_from_bytes(&data[..data.len().min(MAX_COMMENT_BYTES)]);
            if !comment.is_empty() {
                accumulator.comment = Some(comment);
            }
        }
        16 => {
            if continuations.len() >= MAX_CONTINUATIONS {
                return Err(format!(
                    "HDF5: object header continuation count exceeds limit {MAX_CONTINUATIONS}"
                ));
            }
            let (address, length) = parse_continuation_target(h5, data)?;
            continuations.push_back(Continuation { address, length });
        }
        17 => {
            let btree = h5.offset_at(data, 0)?;
            let heap = h5.offset_at(data, h5.offset_size)?;
            let mut object = Map::new();
            object.insert("btree_address".to_string(), h5.address_json(btree));
            object.insert("local_heap_address".to_string(), h5.address_json(heap));
            accumulator.symbol_table = Some(Value::Object(object));
        }
        _ => {}
    }
    Ok(())
}

fn parse_message_chunk(
    h5: &mut Hdf5<'_>,
    version: u8,
    chunk_start: usize,
    chunk_end: usize,
    creation_order_tracked: bool,
    accumulator: &mut ObjectAccumulator,
    continuations: &mut VecDeque<Continuation>,
) -> Result<(), String> {
    let mut cursor = chunk_start;
    let header_len = if version == 1 {
        8usize
    } else if creation_order_tracked {
        6usize
    } else {
        4usize
    };
    while cursor < chunk_end {
        let all_zero_tail = || {
            h5.data
                .get(cursor..chunk_end)
                .is_some_and(|tail| tail.iter().all(|&byte| byte == 0))
        };
        if cursor
            .checked_add(header_len)
            .is_none_or(|end| end > chunk_end)
        {
            let remaining = chunk_end.saturating_sub(cursor);
            if version == 2 && remaining < 8 && all_zero_tail() {
                break;
            }
            return Err("HDF5: truncated object header message header".to_string());
        }
        let (msg_type, flags, size, data_start) = if version == 1 {
            let msg_type = read_u16_le(h5.data, cursor)?;
            let size = read_u16_le(h5.data, cursor + 2)? as usize;
            let flags = h5.data[cursor + 4];
            (msg_type, flags, size, cursor + 8)
        } else {
            let msg_type = u16::from(h5.data[cursor]);
            let size = read_u16_le(h5.data, cursor + 1)? as usize;
            let flags = h5.data[cursor + 3];
            (msg_type, flags, size, cursor + header_len)
        };
        let data_end = data_start
            .checked_add(size)
            .ok_or_else(|| "HDF5: object header message overflow".to_string())?;
        if data_end > chunk_end {
            if version == 2 && all_zero_tail() {
                // Zero padding before the chunk checksum, not a declared
                // message that extends past the chunk.
                break;
            }
            return Err("HDF5: object header message extends past chunk".to_string());
        }
        if accumulator.messages.len() >= MAX_MESSAGES_PER_OBJECT {
            accumulator.messages_truncated = true;
        }
        if msg_type != 0 {
            if h5.total_messages >= MAX_TOTAL_MESSAGES {
                return Err(format!(
                    "HDF5: total object header message count exceeds limit {MAX_TOTAL_MESSAGES}"
                ));
            }
            h5.total_messages += 1;
        }
        let data = &h5.data[data_start..data_end];
        process_message(&*h5, msg_type, flags, data, accumulator, continuations)?;
        cursor = data_end;
    }
    Ok(())
}

fn parse_object_header_inner(
    h5: &mut Hdf5<'_>,
    address: u64,
) -> Result<(Value, ObjectAccumulator), String> {
    let pos = h5.to_position(address)?;
    let first = *h5
        .data
        .get(pos)
        .ok_or_else(|| "HDF5: object header out of bounds".to_string())?;
    let version = if first == 1 {
        1u8
    } else if h5
        .data
        .get(pos..pos.saturating_add(4))
        .is_some_and(|bytes| bytes == b"OHDR")
    {
        *h5.data
            .get(pos + 4)
            .ok_or_else(|| "HDF5: truncated OHDR signature".to_string())?
    } else {
        return Err(format!(
            "HDF5: unrecognized object header at address {address}"
        ));
    };
    if !matches!(version, 1 | 2) {
        return Err(format!("HDF5: unsupported object header version {version}"));
    }
    let mut accumulator = ObjectAccumulator {
        messages: Vec::new(),
        messages_truncated: false,
        message_types: BTreeMap::new(),
        links: Vec::new(),
        links_truncated: false,
        attributes: Vec::new(),
        attributes_truncated: false,
        dataspace: None,
        dataspace_info: None,
        datatype: None,
        datatype_info: None,
        data_layout: None,
        layout_storage: None,
        filter_pipeline: None,
        link_info: None,
        symbol_table: None,
        comment: None,
        has_group_info: false,
    };
    let mut continuations: VecDeque<Continuation> = VecDeque::new();
    let mut header_object = Map::new();
    let mut visited_chunks: BTreeSet<(usize, usize)> = BTreeSet::new();
    let mut creation_order_tracked = false;
    match version {
        1 => {
            if pos.checked_add(16).is_none_or(|end| end > h5.data.len()) {
                return Err("HDF5: truncated object header v1 prefix".to_string());
            }
            let total_messages = read_u16_le(h5.data, pos + 2)?;
            let reference_count = read_u32_le(h5.data, pos + 4)?;
            let header_size = read_u32_le(h5.data, pos + 8)? as usize;
            if header_size > MAX_CONTINUATION_BYTES {
                return Err("HDF5: object header chunk exceeds limit".to_string());
            }
            let chunk_start = pos + 16;
            let chunk_end = chunk_start
                .checked_add(header_size)
                .ok_or_else(|| "HDF5: object header chunk overflow".to_string())?;
            if chunk_end > h5.data.len() {
                return Err("HDF5: object header chunk extends past file".to_string());
            }
            header_object.insert("version".to_string(), Value::from(1));
            header_object.insert("total_messages".to_string(), Value::from(total_messages));
            header_object.insert("reference_count".to_string(), Value::from(reference_count));
            header_object.insert("chunk0_size".to_string(), Value::from(header_size as u64));
            parse_message_chunk(
                h5,
                version,
                chunk_start,
                chunk_end,
                false,
                &mut accumulator,
                &mut continuations,
            )?;
        }
        2 => {
            if pos.checked_add(6).is_none_or(|end| end > h5.data.len()) {
                return Err("HDF5: truncated object header v2 prefix".to_string());
            }
            let flags = h5.data[pos + 5];
            creation_order_tracked = flags & 0x04 != 0;
            let mut cursor = pos + 6;
            if flags & 0x20 != 0 {
                cursor = cursor
                    .checked_add(16)
                    .filter(|end| *end <= h5.data.len())
                    .ok_or_else(|| "HDF5: truncated object header timestamps".to_string())?;
            }
            if flags & 0x10 != 0 {
                cursor = cursor
                    .checked_add(4)
                    .filter(|end| *end <= h5.data.len())
                    .ok_or_else(|| "HDF5: truncated attribute phase values".to_string())?;
            }
            let size_width = 1usize << (flags & 0x03);
            let chunk0_size = read_uint_le(h5.data, cursor, size_width)? as usize;
            cursor = cursor
                .checked_add(size_width)
                .ok_or_else(|| "HDF5: object header cursor overflow".to_string())?;
            if !(4..=MAX_CONTINUATION_BYTES).contains(&chunk0_size) {
                return Err(format!(
                    "HDF5: invalid object header chunk size {chunk0_size}"
                ));
            }
            let messages_end = cursor
                .checked_add(chunk0_size)
                .ok_or_else(|| "HDF5: object header chunk overflow".to_string())?;
            let checksum_end = messages_end
                .checked_add(4)
                .ok_or_else(|| "HDF5: object header checksum overflow".to_string())?;
            if checksum_end > h5.data.len() {
                return Err("HDF5: object header chunk extends past file".to_string());
            }
            let stored_checksum = read_u32_le(h5.data, messages_end)?;
            let computed_checksum = checksum_lookup3(&h5.data[pos..messages_end], 0);
            if stored_checksum != computed_checksum {
                return Err(format!(
                    "HDF5: object header checksum mismatch (stored {stored_checksum:#x}, computed {computed_checksum:#x})"
                ));
            }
            header_object.insert("version".to_string(), Value::from(2));
            header_object.insert("flags".to_string(), Value::from(flags));
            header_object.insert("chunk0_size".to_string(), Value::from(chunk0_size as u64));
            header_object.insert("checksum_valid".to_string(), Value::Bool(true));
            visited_chunks.insert((pos, messages_end + 4));
            parse_message_chunk(
                h5,
                version,
                cursor,
                messages_end,
                creation_order_tracked,
                &mut accumulator,
                &mut continuations,
            )?;
        }
        _ => return Err("HDF5: unsupported object header version".to_string()),
    }
    let mut continuation_count = 0usize;
    while let Some(continuation) = continuations.pop_front() {
        if continuation_count >= MAX_CONTINUATIONS {
            return Err("HDF5: object header continuation count exceeds limit".to_string());
        }
        continuation_count += 1;
        let length = usize::try_from(continuation.length)
            .map_err(|_| "HDF5: continuation length exceeds address space".to_string())?;
        if length == 0 || length > MAX_CONTINUATION_BYTES {
            return Err(format!("HDF5: invalid continuation length {length}"));
        }
        let (start, len) = h5.to_position_allow_end(continuation.address, continuation.length)?;
        let end = start
            .checked_add(len)
            .ok_or_else(|| "HDF5: continuation range overflow".to_string())?;
        if !visited_chunks.insert((start, end)) {
            return Err("HDF5: object header continuation cycle detected".to_string());
        }
        if version == 2 {
            if len < 8 || h5.data.get(start..start + 4) != Some(b"OCHK".as_slice()) {
                return Err("HDF5: invalid object header continuation signature".to_string());
            }
            let stored_checksum = read_u32_le(h5.data, end - 4)?;
            let computed_checksum = checksum_lookup3(&h5.data[start..end - 4], 0);
            if stored_checksum != computed_checksum {
                return Err("HDF5: continuation chunk checksum mismatch".to_string());
            }
            parse_message_chunk(
                h5,
                version,
                start + 4,
                end - 4,
                creation_order_tracked,
                &mut accumulator,
                &mut continuations,
            )?;
        } else {
            parse_message_chunk(
                h5,
                version,
                start,
                end,
                false,
                &mut accumulator,
                &mut continuations,
            )?;
        }
    }
    header_object.insert(
        "message_count".to_string(),
        Value::from(accumulator.messages.len() as u64),
    );
    header_object.insert(
        "message_types".to_string(),
        Value::Object(
            accumulator
                .message_types
                .iter()
                .map(|(key, value)| (key.clone(), Value::from(*value as u64)))
                .collect(),
        ),
    );
    if accumulator.messages_truncated {
        header_object.insert("messages_truncated".to_string(), Value::Bool(true));
    }
    header_object.insert(
        "messages".to_string(),
        Value::Array(accumulator.messages.clone()),
    );
    if let Some(dataspace) = &accumulator.dataspace {
        header_object.insert("dataspace".to_string(), dataspace.clone());
    }
    if let Some(datatype) = &accumulator.datatype {
        header_object.insert("datatype".to_string(), datatype.clone());
    }
    if let Some(data_layout) = &accumulator.data_layout {
        header_object.insert("data_layout".to_string(), data_layout.clone());
    }
    if let Some(filter_pipeline) = &accumulator.filter_pipeline {
        header_object.insert("filter_pipeline".to_string(), filter_pipeline.clone());
    }
    if accumulator.dataspace_info.is_some()
        && accumulator.datatype_info.is_some()
        && matches!(
            accumulator.layout_storage,
            Some(LayoutStorage::Compact(_)) | Some(LayoutStorage::Contiguous { .. })
        )
    {
        let dataset_data = build_dataset_data(h5, &accumulator);
        header_object.insert("dataset_data".to_string(), dataset_data);
    }
    if let Some(link_info) = &accumulator.link_info {
        header_object.insert("link_info".to_string(), link_info.clone());
    }
    if let Some(symbol_table) = &accumulator.symbol_table {
        header_object.insert("symbol_table".to_string(), symbol_table.clone());
    }
    if let Some(comment) = &accumulator.comment {
        header_object.insert("comment".to_string(), Value::String(comment.clone()));
    }
    if !accumulator.links.is_empty() {
        header_object.insert("links".to_string(), Value::Array(accumulator.links.clone()));
    }
    if accumulator.links_truncated {
        header_object.insert("links_truncated".to_string(), Value::Bool(true));
    }
    if !accumulator.attributes.is_empty() {
        header_object.insert(
            "attributes".to_string(),
            Value::Array(accumulator.attributes.clone()),
        );
    }
    if accumulator.attributes_truncated {
        header_object.insert("attributes_truncated".to_string(), Value::Bool(true));
    }
    header_object.insert(
        "object_type".to_string(),
        Value::String(
            if accumulator.symbol_table.is_some()
                || accumulator.link_info.is_some()
                || !accumulator.links.is_empty()
                || accumulator.has_group_info
            {
                "group"
            } else if accumulator.dataspace.is_some() && accumulator.datatype.is_some() {
                "dataset"
            } else if accumulator.datatype.is_some() {
                "datatype"
            } else {
                "unknown"
            }
            .to_string(),
        ),
    );
    header_object.insert(
        "has_attributes".to_string(),
        Value::Bool(!accumulator.attributes.is_empty()),
    );
    Ok((Value::Object(header_object), accumulator))
}

fn parse_object_header(
    h5: &mut Hdf5<'_>,
    address: u64,
) -> Result<(Value, ObjectAccumulator), String> {
    if h5.objects_read >= MAX_OBJECTS {
        return Err(format!("HDF5: object count exceeds limit {MAX_OBJECTS}"));
    }
    h5.objects_read += 1;
    parse_object_header_inner(h5, address)
}

fn collect_children(
    h5: &mut Hdf5<'_>,
    links: &[Value],
    depth: usize,
    visited: &mut BTreeSet<u64>,
    output: &mut Vec<Value>,
) -> Result<(), String> {
    if depth > MAX_LINK_DEPTH {
        return Ok(());
    }
    for link in links {
        if output.len() >= MAX_OBJECTS {
            break;
        }
        if link.get("type").and_then(Value::as_str) != Some("hard") {
            continue;
        }
        let Some(target) = link.get("object_header_address").and_then(Value::as_u64) else {
            continue;
        };
        let name = link
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        if visited.contains(&target) {
            output.push(json!({
                "link_name": name,
                "address": target,
                "object_header": null,
                "note": "address already visited",
            }));
            continue;
        }
        if h5.objects_read >= MAX_OBJECTS {
            output.push(json!({
                "link_name": name,
                "address": target,
                "object_header": null,
                "note": "object limit reached",
            }));
            break;
        }
        visited.insert(target);
        let (child_header, child_accumulator) = parse_object_header(h5, target)?;
        h5.links_total = h5.links_total.saturating_add(child_accumulator.links.len());
        h5.attributes_total = h5
            .attributes_total
            .saturating_add(child_accumulator.attributes.len());
        let mut entry = Map::new();
        entry.insert("link_name".to_string(), Value::String(name));
        entry.insert("address".to_string(), Value::from(target));
        entry.insert("object_header".to_string(), child_header);
        if !child_accumulator.links.is_empty() {
            let mut nested = Vec::new();
            collect_children(
                h5,
                &child_accumulator.links,
                depth + 1,
                visited,
                &mut nested,
            )?;
            if !nested.is_empty() {
                entry.insert("children".to_string(), Value::Array(nested));
            }
        }
        output.push(Value::Object(entry));
    }
    Ok(())
}

/// Parse an HDF5 file into deterministic JSON metadata.
pub fn parse_hdf5(bytes: &[u8]) -> Result<Value, String> {
    let sb_offset =
        signature_offset(bytes).ok_or_else(|| "HDF5: file signature not found".to_string())?;
    let sb = &bytes[sb_offset..];
    if sb.len() < 9 {
        return Err("HDF5: truncated superblock".to_string());
    }
    let version = sb[8];
    let mut superblock = Map::new();
    superblock.insert("version".to_string(), Value::from(version));
    superblock.insert(
        "signature_offset".to_string(),
        Value::from(sb_offset as u64),
    );
    let (base_addr, offset_size, length_size, root_address, root_symbol_entry, extra) =
        match version {
            0 | 1 => {
                if sb.len() < 24 {
                    return Err("HDF5: truncated superblock v0/v1".to_string());
                }
                let free_space_version = sb[9];
                let root_group_symbol_version = sb[10];
                let shared_header_message_version = sb[12];
                let offset_size = sb[13] as usize;
                let length_size = sb[14] as usize;
                if !(1..=8).contains(&offset_size) || !(1..=8).contains(&length_size) {
                    return Err(format!(
                        "HDF5: unsupported offset/length size {offset_size}/{length_size}"
                    ));
                }
                let group_leaf_k = read_u16_le(sb, 16)?;
                let group_internal_k = read_u16_le(sb, 18)?;
                let consistency_flags = read_u32_le(sb, 20)?;
                let mut cursor = 24usize;
                let indexed_storage_k = if version == 1 {
                    let value = read_u16_le(sb, 24)?;
                    let _reserved = read_u16_le(sb, 26)?;
                    cursor = 28;
                    Some(value)
                } else {
                    None
                };
                let read_addr =
                    |pos: usize| -> Result<u64, String> { read_uint_le(sb, pos, offset_size) };
                let base = read_addr(cursor)?;
                let free_space = read_addr(cursor + offset_size)?;
                let eof = read_addr(cursor + offset_size * 2)?;
                let driver_info = read_addr(cursor + offset_size * 3)?;
                cursor += offset_size * 4;
                let link_name_offset = read_addr(cursor)?;
                let object_header_address = read_addr(cursor + offset_size)?;
                let cache_type = read_u32_le(sb, cursor + offset_size * 2)?;
                let entry_total = offset_size * 2 + 24;
                if cursor
                    .checked_add(entry_total)
                    .is_none_or(|end| end > sb.len())
                {
                    return Err("HDF5: truncated root group symbol table entry".to_string());
                }
                let mut extra = Map::new();
                extra.insert(
                    "free_space_storage_version".to_string(),
                    Value::from(free_space_version),
                );
                extra.insert(
                    "root_group_symbol_table_entry_version".to_string(),
                    Value::from(root_group_symbol_version),
                );
                extra.insert(
                    "shared_header_message_format_version".to_string(),
                    Value::from(shared_header_message_version),
                );
                extra.insert("group_leaf_node_k".to_string(), Value::from(group_leaf_k));
                extra.insert(
                    "group_internal_node_k".to_string(),
                    Value::from(group_internal_k),
                );
                extra.insert(
                    "file_consistency_flags".to_string(),
                    Value::from(consistency_flags),
                );
                if let Some(k) = indexed_storage_k {
                    extra.insert(
                        "indexed_storage_internal_node_k".to_string(),
                        Value::from(k),
                    );
                }
                extra.insert("base_address".to_string(), Value::from(base));
                extra.insert(
                    "free_space_address".to_string(),
                    if offset_size >= 8 {
                        if free_space == u64::MAX {
                            Value::Null
                        } else {
                            Value::from(free_space)
                        }
                    } else if free_space == (1u64 << (offset_size * 8)) - 1 {
                        Value::Null
                    } else {
                        Value::from(free_space)
                    },
                );
                extra.insert("end_of_file_address".to_string(), Value::from(eof));
                extra.insert(
                    "driver_info_address".to_string(),
                    if offset_size >= 8 {
                        if driver_info == u64::MAX {
                            Value::Null
                        } else {
                            Value::from(driver_info)
                        }
                    } else if driver_info == (1u64 << (offset_size * 8)) - 1 {
                        Value::Null
                    } else {
                        Value::from(driver_info)
                    },
                );
                let symbol_entry = json!({
                    "link_name_offset": link_name_offset,
                    "object_header_address": object_header_address,
                    "cache_type": cache_type,
                    "cache_type_name": match cache_type {
                        0 => "none",
                        1 => "group",
                        2 => "soft_link",
                        _ => "unknown",
                    },
                });
                (
                    base,
                    offset_size,
                    length_size,
                    object_header_address,
                    Some(symbol_entry),
                    extra,
                )
            }
            2 | 3 => {
                if sb.len() < 12 {
                    return Err("HDF5: truncated superblock v2/v3".to_string());
                }
                let offset_size = sb[9] as usize;
                let length_size = sb[10] as usize;
                if !(1..=8).contains(&offset_size) || !(1..=8).contains(&length_size) {
                    return Err(format!(
                        "HDF5: unsupported offset/length size {offset_size}/{length_size}"
                    ));
                }
                let consistency_flags = sb[11];
                let mut cursor = 12usize;
                let base = read_uint_le(sb, cursor, offset_size)?;
                cursor += offset_size;
                let superblock_extension = read_uint_le(sb, cursor, offset_size)?;
                cursor += offset_size;
                let eof = read_uint_le(sb, cursor, offset_size)?;
                cursor += offset_size;
                let root_address = read_uint_le(sb, cursor, offset_size)?;
                cursor += offset_size;
                let stored_checksum = read_u32_le(sb, cursor)?;
                let checksum_end = cursor;
                let computed_checksum = checksum_lookup3(&sb[..checksum_end], 0);
                if stored_checksum != computed_checksum {
                    return Err(format!(
                        "HDF5: superblock checksum mismatch (stored {stored_checksum:#x}, computed {computed_checksum:#x})"
                    ));
                }
                let mut extra = Map::new();
                extra.insert(
                    "size_of_offsets".to_string(),
                    Value::from(offset_size as u64),
                );
                extra.insert(
                    "size_of_lengths".to_string(),
                    Value::from(length_size as u64),
                );
                extra.insert(
                    "file_consistency_flags".to_string(),
                    Value::from(consistency_flags),
                );
                extra.insert("base_address".to_string(), Value::from(base));
                let extension_undefined = if offset_size >= 8 {
                    superblock_extension == u64::MAX
                } else {
                    superblock_extension == (1u64 << (offset_size * 8)) - 1
                };
                extra.insert(
                    "superblock_extension_address".to_string(),
                    if extension_undefined {
                        Value::Null
                    } else {
                        Value::from(superblock_extension)
                    },
                );
                extra.insert("end_of_file_address".to_string(), Value::from(eof));
                extra.insert(
                    "root_group_object_header_address".to_string(),
                    Value::from(root_address),
                );
                extra.insert("checksum".to_string(), Value::from(stored_checksum));
                extra.insert(
                    "checksum_computed".to_string(),
                    Value::from(computed_checksum),
                );
                extra.insert("checksum_valid".to_string(), Value::Bool(true));
                (base, offset_size, length_size, root_address, None, extra)
            }
            other => {
                return Err(format!("HDF5: unsupported superblock version {other}"));
            }
        };
    superblock.insert(
        "size_of_offsets".to_string(),
        Value::from(offset_size as u64),
    );
    superblock.insert(
        "size_of_lengths".to_string(),
        Value::from(length_size as u64),
    );
    for (key, value) in extra {
        superblock.insert(key, value);
    }
    let mut h5 = Hdf5 {
        data: bytes,
        base_addr,
        offset_size,
        length_size,
        total_messages: 0,
        objects_read: 0,
        visited_objects: BTreeSet::new(),
        attributes_total: 0,
        links_total: 0,
    };
    if h5.is_undefined(root_address) {
        return Err("HDF5: root object header address is undefined".to_string());
    }
    let (root_header, root_accumulator) = parse_object_header(&mut h5, root_address)?;
    h5.visited_objects.insert(root_address);
    h5.links_total = h5.links_total.saturating_add(root_accumulator.links.len());
    h5.attributes_total = h5
        .attributes_total
        .saturating_add(root_accumulator.attributes.len());
    let mut children = Vec::new();
    let mut visited = BTreeSet::new();
    visited.insert(root_address);
    collect_children(
        &mut h5,
        &root_accumulator.links,
        0,
        &mut visited,
        &mut children,
    )?;
    let mut root_group = Map::new();
    root_group.insert(
        "object_header_address".to_string(),
        Value::from(root_address),
    );
    if let Some(symbol_entry) = root_symbol_entry {
        root_group.insert("symbol_table_entry".to_string(), symbol_entry);
    }
    root_group.insert("object_header".to_string(), root_header);
    if !children.is_empty() {
        root_group.insert("objects".to_string(), Value::Array(children));
    }
    let mut output = Map::new();
    output.insert("format".to_string(), Value::String("hdf5".to_string()));
    output.insert("superblock".to_string(), Value::Object(superblock));
    output.insert("root_group".to_string(), Value::Object(root_group));
    output.insert(
        "summary".to_string(),
        json!({
            "objects_read": h5.objects_read,
            "links": h5.links_total,
            "attributes": h5.attributes_total,
            "messages": h5.total_messages,
            "dense_links_decoded": false,
            "old_style_group_entries_decoded": false,
        }),
    );
    Ok(Value::Object(output))
}

const MAX_MESSAGE_DATA: usize = 1024 * 1024;

#[cfg(test)]
#[path = "../../tests/unit/diff/hdf5.rs"]
mod tests;
