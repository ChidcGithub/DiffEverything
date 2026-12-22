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

struct ObjectAccumulator {
    messages: Vec<Value>,
    messages_truncated: bool,
    message_types: BTreeMap<String, usize>,
    links: Vec<Value>,
    links_truncated: bool,
    attributes: Vec<Value>,
    attributes_truncated: bool,
    dataspace: Option<Value>,
    datatype: Option<Value>,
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

fn parse_datatype(data: &[u8]) -> Result<Value, String> {
    if data.len() < 8 {
        return Err("HDF5: truncated datatype message".to_string());
    }
    let class_and_version = data[0];
    let version = class_and_version >> 4;
    let class = class_and_version & 0x0f;
    let bitfield = [data[1], data[2], data[3]];
    let size = read_u32_le(data, 4)?;
    let mut object = Map::new();
    object.insert(
        "class".to_string(),
        Value::String(datatype_class_name(class).to_string()),
    );
    object.insert("class_id".to_string(), Value::from(class));
    object.insert("version".to_string(), Value::from(version));
    object.insert("size".to_string(), Value::from(size));
    object.insert(
        "bit_field".to_string(),
        Value::from(
            u32::from(bitfield[0]) | (u32::from(bitfield[1]) << 8) | (u32::from(bitfield[2]) << 16),
        ),
    );
    match class {
        0 => {
            object.insert(
                "byte_order".to_string(),
                Value::from(if bitfield[0] & 1 == 0 {
                    "little"
                } else {
                    "big"
                }),
            );
            object.insert("signed".to_string(), Value::Bool(bitfield[0] & 0x08 != 0));
            if data.len() >= 12 {
                object.insert("bit_offset".to_string(), Value::from(read_u16_le(data, 8)?));
                object.insert(
                    "bit_precision".to_string(),
                    Value::from(read_u16_le(data, 10)?),
                );
            }
        }
        1 => {
            object.insert(
                "byte_order".to_string(),
                Value::from(if bitfield[0] & 1 == 0 {
                    "little"
                } else {
                    "big"
                }),
            );
            if data.len() >= 20 {
                object.insert("bit_offset".to_string(), Value::from(read_u16_le(data, 8)?));
                object.insert(
                    "bit_precision".to_string(),
                    Value::from(read_u16_le(data, 10)?),
                );
                object.insert("exponent_location".to_string(), Value::from(data[12]));
                object.insert("exponent_size".to_string(), Value::from(data[13]));
                object.insert("mantissa_location".to_string(), Value::from(data[14]));
                object.insert("mantissa_size".to_string(), Value::from(data[15]));
                object.insert(
                    "exponent_bias".to_string(),
                    Value::from(read_u32_le(data, 16)?),
                );
            }
        }
        3 => {
            object.insert(
                "padding".to_string(),
                Value::String(
                    match bitfield[0] & 0x0f {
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
                Value::String(
                    if (bitfield[0] >> 4) & 0x0f == 1 {
                        "utf8"
                    } else {
                        "ascii"
                    }
                    .to_string(),
                ),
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
        }
        _ => {}
    }
    Ok(Value::Object(object))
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
            accumulator.dataspace = Some(parse_dataspace(h5, data)?);
        }
        2 => {
            accumulator.link_info = Some(parse_link_info(h5, data)?);
        }
        3 => {
            accumulator.datatype = Some(parse_datatype(data)?);
        }
        6 => {
            if accumulator.links.len() < MAX_LINKS {
                let link = parse_link_message(h5, data)?;
                accumulator.links.push(link);
            } else {
                accumulator.links_truncated = true;
            }
        }
        10 => {
            accumulator.has_group_info = true;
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
        if cursor
            .checked_add(header_len)
            .is_none_or(|end| end > chunk_end)
        {
            let remaining = chunk_end.saturating_sub(cursor);
            if version == 2 && remaining < 8 {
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
            if version == 2 {
                // Optional gap before the chunk checksum.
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
        datatype: None,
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
